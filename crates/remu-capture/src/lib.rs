//! Screen capture for the Remu host.
//!
//! One display in, a stream of BGRA8 frames out. Everything platform-specific
//! — ScreenCaptureKit on macOS, Windows.Graphics.Capture on Windows, the
//! PipeWire desktop portal on Linux — is hidden behind [`open`], which hands
//! back a [`ScreenCapturer`] the session loop can poll with a deadline.
//!
//! ```no_run
//! use std::time::Duration;
//! use remu_capture::{open, list_displays, CaptureOptions};
//!
//! let displays = list_displays()?;
//! let primary = displays.iter().find(|d| d.primary).unwrap_or(&displays[0]);
//! let mut capturer = open(&primary.id, CaptureOptions::default())?;
//! // `None` simply means the screen did not change within the deadline.
//! if let Some(frame) = capturer.next_frame(Duration::from_millis(100))? {
//!     assert_eq!(frame.stride, frame.width as usize * 4);
//! }
//! capturer.stop();
//! # Ok::<(), remu_capture::CaptureError>(())
//! ```
//!
//! The permission model is the reason [`CaptureError::PermissionDenied`] is
//! its own variant: on macOS the user has to grant Screen Recording in System
//! Settings and then restart the app, and the UI needs to say so precisely
//! rather than showing a generic failure.

#![forbid(unsafe_code)]
#![warn(missing_debug_implementations)]

use std::fmt;
use std::time::Duration;

mod backend;
mod convert;
mod ids;

/// The id of the one display a Linux host has: whatever its user picks in the
/// desktop portal's dialog when capture starts.
pub const PORTAL_DISPLAY_ID: &str = "portal";

/// A display that can be captured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayTarget {
    /// Stable, human-readable, and safe to send to the peer: `display:<n>`,
    /// where `n` is the platform's display number. Travels as `source_id` in
    /// [`remu_proto::ControlMessage::SwitchDisplay`].
    ///
    /// Stable across a session on every platform, and across reboots on macOS
    /// (`CGDirectDisplayID`). On Windows it wraps an `HMONITOR`, which the OS
    /// may reassign when monitors are plugged or unplugged — treat a stored id
    /// as a hint and re-list if it no longer resolves.
    pub id: String,
    /// What the OS calls this monitor, for the display picker. Empty where it
    /// has no name for it, or only one that means nothing to a person.
    pub name: String,
    /// What finds the display again once its number has changed: on Windows the
    /// device name of the output it hangs from, like `\\.\DISPLAY1`. `None`
    /// where a number is for good. For [`locate`], and never for the screen.
    pub output: Option<String>,
    /// Captured width in pixels, which on a scaled display is larger than the
    /// logical desktop width. `0` when the size is not knowable until capture
    /// starts (the Linux portal); it is corrected after the first frame.
    pub width: u32,
    pub height: u32,
    /// The OS's main display: `CGDisplayIsMain` on macOS, the monitor holding
    /// the desktop origin on Windows, and the single placeholder on Linux.
    /// Where the OS will not say, the first listed display.
    pub primary: bool,
    /// Where the display sat on the desktop when it was listed, in the units
    /// the OS places synthesized pointer events in: physical pixels on
    /// Windows, points on macOS. There the frames are backing pixels, so
    /// `width` and `height` must never stand in for it. `None` where nothing
    /// reports it: the Linux portal, and a query that returned nonsense.
    ///
    /// Displays get moved while they are shared; [`locate`] says where one is
    /// now.
    pub desktop_rect: Option<DesktopRect>,
}

/// A display's rectangle on the desktop. See [`DisplayTarget::desktop_rect`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DesktopRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// Where a display is at the moment it is asked about. See [`locate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Located {
    At(DesktopRect),
    /// There is no such display now.
    Gone,
    /// This platform does not say.
    Unknown,
}

/// The largest frame a caller can use, by its long and short edge, so it
/// holds whichever way round a display is turned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FitWithin {
    pub long_edge: u32,
    pub short_edge: u32,
}

impl FitWithin {
    pub fn admits(self, width: u32, height: u32) -> bool {
        width.max(height) <= self.long_edge && width.min(height) <= self.short_edge
    }
}

/// One captured screen image, BGRA8, top row first.
///
/// `stride` is the distance in bytes between the starts of two rows. This
/// crate always produces tightly packed frames, so it equals `width * 4` —
/// but it is part of the type because the sources are not packed, and code
/// that indexes with `width * 4` instead of `stride` is the classic way to
/// shear a captured image diagonally.
#[derive(Clone, PartialEq, Eq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    pub data: Vec<u8>,
}

impl fmt::Debug for Frame {
    // A derived Debug would dump several megabytes of pixels into a log line.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Frame")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("stride", &self.stride)
            .field("bytes", &self.data.len())
            .finish()
    }
}

/// How to capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureOptions {
    /// Upper bound on delivered frames per second, clamped to 1..=240. It is
    /// enforced by this crate as well as by the OS backend, because
    /// Windows.Graphics.Capture has no frame-rate setting of its own.
    pub max_fps: u32,
    /// Whether the pointer is drawn into the frames. The controller draws its
    /// own cursor, so the host usually wants this off for a remote session and
    /// on for a recording.
    pub show_cursor: bool,
    /// The largest frame the caller can use. Where the OS can scale a capture
    /// ([`scales_to_fit`]), a larger display is delivered scaled down to fit,
    /// keeping its shape; elsewhere frames always come at the display's own
    /// size, and the caller has to refuse a display that is too large before
    /// opening it — [`streamed_size`] says which it will be.
    pub fit_within: Option<FitWithin>,
}

impl Default for CaptureOptions {
    fn default() -> Self {
        Self {
            max_fps: 30,
            show_cursor: true,
            fit_within: None,
        }
    }
}

/// A live capture of one display.
///
/// Dropping it stops the capture; [`stop`](ScreenCapturer::stop) does the same
/// thing explicitly and waits for the OS stream to be torn down.
pub trait ScreenCapturer: Send + fmt::Debug {
    /// The display being captured. Its size may be filled in after the first
    /// frame on backends that cannot report it up front.
    fn target(&self) -> &DisplayTarget;

    /// Waits up to `timeout` for the next frame.
    ///
    /// `Ok(None)` means nothing new arrived in time — an idle screen produces
    /// no frames, and that is not an error. Only the most recent frame is
    /// kept, so a slow caller skips stale screens instead of falling behind.
    fn next_frame(&mut self, timeout: Duration) -> Result<Option<Frame>, CaptureError>;

    /// Stops the capture and releases the OS stream. Idempotent; after it,
    /// `next_frame` returns an error rather than blocking forever.
    fn stop(&mut self);
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CaptureError {
    /// The OS refuses screen access. On macOS this is the Screen Recording
    /// permission; the UI should send the user to System Settings and nowhere
    /// else, which is why this is not folded into `Backend`.
    #[error("screen recording permission has not been granted")]
    PermissionDenied,
    #[error("no capturable display was found")]
    NoDisplays,
    #[error("no display with id {0}")]
    NoSuchDisplay(String),
    #[error("screen capture is unsupported here: {0}")]
    Unsupported(String),
    #[error("screen capture backend error: {0}")]
    Backend(String),
}

/// Lists the displays that can be captured, primary first where the platform
/// says so.
///
/// On Linux this returns a single placeholder: the desktop portal picks the
/// screen in its own dialog when capture starts, so there is nothing to
/// enumerate beforehand.
pub fn list_displays() -> Result<Vec<DisplayTarget>, CaptureError> {
    backend::list_displays()
}

/// Where `display_id` is on the desktop now.
///
/// Displays are rearranged, turned and rescaled while they are being shared,
/// and a click placed by where one used to be lands on another. This asks for
/// the one display and nothing else, so it is cheap enough to ask again while
/// input is flowing, which [`list_displays`] is not.
///
/// `output` is the [`DisplayTarget::output`] it was listed with. Windows may
/// give a monitor a new handle when the desktop is rearranged, and the output
/// then finds it again.
pub fn locate(display_id: &str, output: Option<&str>) -> Located {
    backend::locate(display_id, output)
}

/// Starts capturing `display_id`, as taken from [`list_displays`] or from a
/// peer's `SwitchDisplay`.
///
/// Returns only once the OS stream is actually running, so a permission or
/// setup failure surfaces here rather than as an endless absence of frames.
pub fn open(
    display_id: &str,
    opts: CaptureOptions,
) -> Result<Box<dyn ScreenCapturer>, CaptureError> {
    backend::open(display_id, opts)
}

/// Whether this OS build has a usable capture API at all (macOS 13.1+,
/// Windows 10 2004+, a PipeWire portal on Linux).
pub fn is_supported() -> bool {
    backend::supported()
}

/// Whether screen capture is permitted right now. Always true off macOS,
/// where no such permission exists.
pub fn has_permission() -> bool {
    scap::has_permission()
}

/// Asks the OS to prompt for screen-capture permission.
///
/// Returns whether permission is granted *now*. macOS only hands the
/// permission to a process on its next launch, so a `false` here means "ask
/// the user to restart Remu", not "the user refused".
pub fn request_permission() -> bool {
    scap::request_permission()
}

/// Whether this platform's capture can scale a display down to fit
/// [`CaptureOptions::fit_within`]. Only ScreenCaptureKit can: scap crops
/// rather than scales on Windows, and the Linux portal stream comes as it is.
pub fn scales_to_fit() -> bool {
    cfg!(target_os = "macos")
}

/// The size frames of `target` arrive at when captured with `fit`.
///
/// The display's own size where it already fits, where nothing is asked
/// of it, or where it cannot be scaled — in which last case the result does
/// not fit either, and the caller should not open it.
pub fn streamed_size(target: &DisplayTarget, fit: Option<FitWithin>) -> (u32, u32) {
    let native = (target.width, target.height);
    match fit {
        Some(fit) if scales_to_fit() && target.width > 0 && target.height > 0 => {
            backend::scaled_to_fit(native, fit)
        }
        _ => native,
    }
}

/// Projects a capture target into the protocol type sent to the controller,
/// at the size it will be streamed at.
///
/// `blocked` is the caller's to decide, with the reason input cannot reach the
/// display if it cannot: that belongs to the injector, not to capture.
pub fn to_display_info(
    target: &DisplayTarget,
    fit: Option<FitWithin>,
    blocked: Option<remu_proto::WatchOnly>,
) -> remu_proto::DisplayInfo {
    let (width, height) = streamed_size(target, fit);
    remu_proto::DisplayInfo {
        id: target.id.clone(),
        name: target.name.clone(),
        width,
        height,
        primary: target.primary,
        accepts_input: blocked.is_none(),
        input_block: blocked,
        bounds: target.desktop_rect.map(|rect| remu_proto::DisplayBounds {
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target() -> DisplayTarget {
        DisplayTarget {
            id: "display:3".to_string(),
            name: "Studio Display".to_string(),
            output: None,
            width: 5120,
            height: 2880,
            primary: true,
            desktop_rect: None,
        }
    }

    const ENCODER: FitWithin = FitWithin {
        long_edge: 3840,
        short_edge: 2160,
    };

    #[test]
    fn a_display_target_crosses_into_the_protocol_unchanged() {
        let info = to_display_info(&target(), None, None);
        assert_eq!(info.id, "display:3");
        assert_eq!(info.name, "Studio Display");
        assert_eq!((info.width, info.height), (5120, 2880));
        assert!(info.primary);
        assert!(info.accepts_input);
    }

    #[test]
    fn a_display_the_host_cannot_drive_is_announced_as_view_only() {
        let info = to_display_info(&target(), None, Some(remu_proto::WatchOnly::PlaceUnknown));
        assert!(!info.accepts_input);
        assert_eq!(info.input_block, Some(remu_proto::WatchOnly::PlaceUnknown));
        assert_eq!(info.id, "display:3");
    }

    #[test]
    fn a_display_is_announced_at_the_size_it_will_be_streamed_at() {
        let info = to_display_info(&target(), Some(ENCODER), None);
        if scales_to_fit() {
            assert!(
                ENCODER.admits(info.width, info.height),
                "{}x{}",
                info.width,
                info.height
            );
        } else {
            assert_eq!(
                (info.width, info.height),
                (5120, 2880),
                "only an OS that scales shrinks it"
            );
        }
    }

    #[test]
    fn a_display_that_fits_is_never_scaled() {
        let fits = DisplayTarget {
            width: 3024,
            height: 1964,
            ..target()
        };
        assert_eq!(streamed_size(&fits, Some(ENCODER)), (3024, 1964));
        let unknown = DisplayTarget {
            width: 0,
            height: 0,
            ..target()
        };
        assert_eq!(streamed_size(&unknown, Some(ENCODER)), (0, 0));
    }

    #[test]
    fn a_portrait_display_fits_by_its_edges_not_its_orientation() {
        assert!(ENCODER.admits(2160, 3840));
        assert!(!ENCODER.admits(2234, 3456));
    }

    #[test]
    fn the_id_that_reaches_the_peer_round_trips_back_to_the_same_display() {
        // The controller echoes DisplayInfo.id in SwitchDisplay, so the two
        // sides must agree byte for byte.
        let target = target();
        let info = to_display_info(&target, None, None);
        let echoed = remu_proto::ControlMessage::SwitchDisplay {
            source_id: info.id.clone(),
        };
        let json = serde_json::to_string(&echoed).unwrap();
        let back: remu_proto::ControlMessage = serde_json::from_str(&json).unwrap();
        match back {
            remu_proto::ControlMessage::SwitchDisplay { source_id } => {
                assert_eq!(source_id, target.id);
            }
            other => panic!("expected SwitchDisplay, got {other:?}"),
        }
    }

    #[test]
    fn a_frame_debug_line_reports_its_size_not_its_pixels() {
        let frame = Frame {
            width: 2,
            height: 2,
            stride: 8,
            data: vec![0xAB; 32],
        };
        let rendered = format!("{frame:?}");
        assert!(rendered.contains("bytes: 32"), "{rendered}");
        assert!(!rendered.contains("171"), "pixels must not be printed");
    }

    #[test]
    fn the_default_options_are_a_sane_remote_session() {
        let opts = CaptureOptions::default();
        assert_eq!(opts.max_fps, 30);
        assert!(opts.show_cursor);
    }

    #[test]
    fn permission_denied_is_distinguishable_from_every_other_failure() {
        // The UI routes to System Settings on exactly this variant.
        assert_ne!(
            CaptureError::PermissionDenied,
            CaptureError::Backend("permission".to_string())
        );
        assert_eq!(
            CaptureError::PermissionDenied.to_string(),
            "screen recording permission has not been granted"
        );
        assert!(CaptureError::NoSuchDisplay("display:9".to_string())
            .to_string()
            .contains("display:9"));
    }

    #[test]
    fn opening_an_unknown_display_never_returns_a_capturer() {
        let err = open("display:4294967295", CaptureOptions::default())
            .expect_err("id 4294967295 is not a real display");
        assert!(
            !matches!(err, CaptureError::Backend(_)) || !is_supported(),
            "expected a typed failure, got {err:?}"
        );
    }
}
