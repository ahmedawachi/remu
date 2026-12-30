//! The clipboard of the system Remu runs on.

use std::borrow::Cow;

use crate::{Clipboard, ClipboardError, Content, Kinds, Picture, Reading, MAX_TEXT_BYTES};

/// This computer's clipboard, opened when it is first used, so that a session
/// that shares none never touches it.
///
/// It is meant to live as long as the program does. On Linux the program that
/// copied something is the one that hands it out, so what was put there goes
/// when this does.
#[derive(Default)]
pub struct System {
    open: Option<arboard::Clipboard>,
    #[cfg(all(unix, not(target_os = "macos")))]
    owners: Option<x11::Owners>,
}

impl std::fmt::Debug for System {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("System")
            .field("open", &self.open.is_some())
            .finish()
    }
}

impl System {
    pub fn new() -> Self {
        Self::default()
    }

    fn open(&mut self) -> Result<&mut arboard::Clipboard, ClipboardError> {
        if self.open.is_none() {
            let clipboard = arboard::Clipboard::new()
                .map_err(|err| ClipboardError::Unavailable(err.to_string()))?;
            self.open = Some(clipboard);
        }
        self.open
            .as_mut()
            .ok_or_else(|| ClipboardError::Unavailable("the clipboard did not open".into()))
    }

    fn picture(&mut self) -> Result<Option<Content>, ClipboardError> {
        #[cfg(target_os = "macos")]
        if let Some(png) = mac::png() {
            return Picture::from_png(png).map(|p| Some(Content::Picture(p)));
        }
        match self.open()?.get_image() {
            Ok(image) => Picture::from_pixels(image.width, image.height, &image.bytes)
                .map(|p| Some(Content::Picture(p))),
            Err(err) => nothing(err),
        }
    }
}

/// Not there, or not in a form anyone can read, is nothing to share and not a
/// failure.
fn nothing(err: arboard::Error) -> Result<Option<Content>, ClipboardError> {
    match err {
        arboard::Error::ContentNotAvailable | arboard::Error::ConversionFailure => Ok(None),
        err => Err(ClipboardError::Refused(err.to_string())),
    }
}

impl Clipboard for System {
    fn change(&mut self) -> Option<u64> {
        #[cfg(target_os = "macos")]
        return Some(mac::change());
        #[cfg(target_os = "windows")]
        return clipboard_win::raw::seq_num().map(|n| u64::from(n.get()));
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        self.owners.get_or_insert_with(x11::Owners::watch).count()
    }

    fn kinds(&mut self) -> Option<Kinds> {
        #[cfg(target_os = "macos")]
        return Some(mac::kinds(&mac::general()));
        #[cfg(target_os = "windows")]
        return Some(win::kinds());
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        None
    }

    fn reading(&mut self) -> Reading {
        #[cfg(target_os = "macos")]
        return mac::reading();
        #[cfg(not(target_os = "macos"))]
        Reading::Free
    }

    fn read(&mut self) -> Result<Option<Content>, ClipboardError> {
        // Where the kinds are not known without reading, all are tried.
        let there = self.kinds().unwrap_or(Kinds {
            text: true,
            picture: true,
            files: true,
        });
        if there.files {
            match self.open()?.get().file_list() {
                Ok(paths) if !paths.is_empty() => return Ok(Some(Content::Files(paths))),
                Ok(_) => {}
                Err(err) => {
                    nothing(err)?;
                }
            }
        }
        if there.text {
            match self.open()?.get_text() {
                Ok(text) if text.len() > MAX_TEXT_BYTES => {
                    return Err(ClipboardError::TextTooLarge);
                }
                Ok(text) if !text.is_empty() => return Ok(Some(Content::Text(text))),
                Ok(_) => {}
                Err(err) => {
                    nothing(err)?;
                }
            }
        }
        if there.picture {
            return self.picture();
        }
        Ok(None)
    }

    fn write(&mut self, content: &Content) -> Result<(), ClipboardError> {
        let refused = |err: arboard::Error| ClipboardError::Refused(err.to_string());
        match content {
            Content::Text(text) => self.open()?.set_text(text.as_str()).map_err(refused),
            Content::Files(paths) => self.open()?.set().file_list(paths).map_err(refused),
            Content::Picture(picture) => {
                let image = arboard::ImageData {
                    width: picture.width() as usize,
                    height: picture.height() as usize,
                    bytes: Cow::Owned(picture.pixels()?),
                };
                self.open()?.set_image(image).map_err(refused)
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use objc2::available;
    use objc2::rc::{autoreleasepool, Retained};
    use objc2_app_kit::{NSPasteboard, NSPasteboardAccessBehavior};
    use objc2_foundation::NSString;

    use crate::{Kinds, Reading};

    pub fn general() -> Retained<NSPasteboard> {
        NSPasteboard::generalPasteboard()
    }

    pub fn change() -> u64 {
        // Counts up from when the user signed in; only whether it is another
        // number matters.
        general().changeCount().unsigned_abs() as u64
    }

    /// Goes by the names of the types. macOS asks about reading contents, not
    /// about this.
    pub fn kinds(pasteboard: &NSPasteboard) -> Kinds {
        autoreleasepool(|_| {
            let mut kinds = Kinds::default();
            for name in pasteboard.types().iter().flat_map(|types| types.iter()) {
                match name.to_string().as_str() {
                    "public.file-url" | "NSFilenamesPboardType" => kinds.files = true,
                    "public.utf8-plain-text" | "NSStringPboardType" => kinds.text = true,
                    "public.png" | "public.tiff" | "NeXT TIFF v4.0 pasteboard type" => {
                        kinds.picture = true;
                    }
                    _ => {}
                }
            }
            kinds
        })
    }

    pub fn reading() -> Reading {
        reading_of(&general())
    }

    pub fn reading_of(pasteboard: &NSPasteboard) -> Reading {
        // Before 15.4 there is neither the question nor this property.
        if !available!(macos = 15.4) {
            return Reading::Free;
        }
        match pasteboard.accessBehavior() {
            NSPasteboardAccessBehavior::Default | NSPasteboardAccessBehavior::AlwaysAllow => {
                Reading::Free
            }
            _ => Reading::Asks,
        }
    }

    /// The picture as the PNG file another program put there, which saves
    /// unpacking a TIFF of the same thing and packing it again.
    pub fn png() -> Option<Vec<u8>> {
        png_on(&general())
    }

    pub fn png_on(pasteboard: &NSPasteboard) -> Option<Vec<u8>> {
        autoreleasepool(|_| {
            pasteboard
                .dataForType(&NSString::from_str("public.png"))
                .map(|data| data.to_vec())
        })
    }
}

/// X11 counts nothing, but its XFixes extension tells whoever asks that the
/// clipboard has a new owner, which is what copying is there. Wayland desktops
/// answer through XWayland, as they do for reading it.
#[cfg(all(unix, not(target_os = "macos")))]
mod x11 {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    use x11rb::connection::Connection;
    use x11rb::protocol::xfixes::{ConnectionExt as _, SelectionEventMask};
    use x11rb::protocol::xproto::ConnectionExt as _;
    use x11rb::protocol::Event;
    use x11rb::rust_connection::RustConnection;

    /// Nobody is counting: there is no X server, or it has gone.
    const LOST: u64 = 0;

    #[derive(Debug)]
    pub struct Owners(Arc<AtomicU64>);

    impl Owners {
        /// Starts counting on a thread of its own, which ends with the
        /// connection, at the latest when the user signs out.
        pub fn watch() -> Self {
            let count = Arc::new(AtomicU64::new(LOST));
            if let Some(connection) = listen() {
                count.store(LOST + 1, Ordering::Release);
                let counted = Arc::clone(&count);
                let started = std::thread::Builder::new()
                    .name("remu-clipboard-owner".into())
                    .spawn(move || {
                        while let Ok(event) = connection.wait_for_event() {
                            if matches!(event, Event::XfixesSelectionNotify(_)) {
                                counted.fetch_add(1, Ordering::AcqRel);
                            }
                        }
                        counted.store(LOST, Ordering::Release);
                    });
                if started.is_err() {
                    count.store(LOST, Ordering::Release);
                }
            }
            Self(count)
        }

        /// How many owners there have been, or `None` when nobody is counting
        /// and the contents have to be compared instead.
        pub fn count(&self) -> Option<u64> {
            Some(self.0.load(Ordering::Acquire)).filter(|count| *count != LOST)
        }
    }

    fn listen() -> Option<RustConnection> {
        let (connection, screen) = x11rb::connect(None).ok()?;
        let root = connection.setup().roots.get(screen)?.root;
        // The extension has to be told which version it is talking to first.
        connection.xfixes_query_version(5, 0).ok()?.reply().ok()?;
        let clipboard = connection.intern_atom(false, b"CLIPBOARD").ok()?;
        let clipboard = clipboard.reply().ok()?.atom;
        connection
            .xfixes_select_selection_input(root, clipboard, SelectionEventMask::SET_SELECTION_OWNER)
            .ok()?
            .check()
            .ok()?;
        Some(connection)
    }
}

#[cfg(target_os = "windows")]
mod win {
    use clipboard_win::raw::{is_format_avail, register_format};

    use crate::Kinds;

    const CF_TEXT: u32 = 1;
    const CF_DIB: u32 = 8;
    const CF_UNICODETEXT: u32 = 13;
    const CF_HDROP: u32 = 15;
    const CF_DIBV5: u32 = 17;

    pub fn kinds() -> Kinds {
        let any = |formats: &[u32]| formats.iter().any(|f| is_format_avail(*f));
        Kinds {
            text: any(&[CF_UNICODETEXT, CF_TEXT]),
            picture: any(&[CF_DIB, CF_DIBV5])
                || register_format("PNG").is_some_and(|f| is_format_avail(f.get())),
            files: any(&[CF_HDROP]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On a pasteboard of its own: the one in use is not touched.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_mac_says_what_kind_of_thing_was_copied_and_that_it_changed() {
        use objc2_app_kit::NSPasteboard;
        use objc2_foundation::{NSData, NSString};

        let own = NSPasteboard::pasteboardWithUniqueName();
        let string = |s: &str| NSString::from_str(s);
        own.clearContents();
        assert_eq!(mac::kinds(&own), Kinds::default());
        // macOS only ever asks about the general one.
        assert_eq!(mac::reading_of(&own), Reading::Free);

        let before = own.changeCount();
        own.clearContents();
        own.setString_forType(&string("hello"), &string("public.utf8-plain-text"));
        assert_ne!(own.changeCount(), before);
        assert_eq!(
            mac::kinds(&own),
            Kinds {
                text: true,
                ..Kinds::default()
            }
        );
        assert_eq!(mac::png_on(&own), None);

        let picture = Picture::from_pixels(2, 1, &[9, 8, 7, 255, 1, 2, 3, 255]).unwrap();
        own.clearContents();
        own.setData_forType(
            Some(&NSData::with_bytes(picture.png())),
            &string("public.png"),
        );
        let kinds = mac::kinds(&own);
        assert!(kinds.picture && !kinds.text && !kinds.files, "{kinds:?}");
        assert_eq!(mac::png_on(&own).as_deref(), Some(picture.png()));

        own.clearContents();
        own.setString_forType(&string("file:///etc/hosts"), &string("public.file-url"));
        assert!(mac::kinds(&own).files);
    }

    /// Everything below writes the clipboard of the machine running it, so it
    /// is ignored by default. None of it reads what somebody else copied: that
    /// is what makes macOS ask.
    mod on_the_real_clipboard {
        use super::*;

        fn round_trip(content: Content) {
            let mut system = System::new();
            let before = system.change();
            system.write(&content).expect("the clipboard takes it");
            if before.is_some() {
                assert_ne!(system.change(), before);
            }
            assert_eq!(system.read().expect("reads back"), Some(content));
        }

        #[test]
        #[ignore = "overwrites the system clipboard; run with --ignored --test-threads=1"]
        fn text_goes_on_the_system_clipboard_and_comes_back() {
            round_trip(Content::Text(format!(
                "remu \u{645}\u{631}\u{62d}\u{628}\u{627} {}",
                std::process::id()
            )));
        }

        #[test]
        #[ignore = "overwrites the system clipboard; run with --ignored --test-threads=1"]
        fn a_picture_goes_on_the_system_clipboard_and_comes_back_the_same_size() {
            let rgba: Vec<u8> = (0..64 * 48).flat_map(|i| [i as u8, 90, 200, 255]).collect();
            let picture = Picture::from_pixels(64, 48, &rgba).unwrap();
            let mut system = System::new();
            system.write(&Content::Picture(picture)).unwrap();
            // Colours are the system's business; the shape is not.
            match system.read().unwrap() {
                Some(Content::Picture(back)) => {
                    assert_eq!((back.width(), back.height()), (64, 48));
                }
                other => panic!("{other:?}"),
            }
        }

        #[test]
        #[ignore = "overwrites the system clipboard; run with --ignored --test-threads=1"]
        fn files_go_on_the_system_clipboard_and_come_back() {
            // Not made canonical: on Windows that adds a \\?\ the clipboard
            // gives back without.
            let file = std::env::current_exe().unwrap();
            round_trip(Content::Files(vec![file]));
        }
    }
}
