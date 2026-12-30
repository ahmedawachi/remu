//! Telling somebody who is not looking at Remu that something happened.
//!
//! Each system has one place for this, and each has a condition the ordinary
//! way of installing a program meets and Remu may not:
//!
//! - **macOS** takes notifications only from a signed `.app`, and only once its
//!   user has said yes. An ad-hoc signature is enough; a bare binary started
//!   from a terminal is refused before it is asked about.
//! - **Windows** files a notification under an application identity. Packaged
//!   programs bring one, installed ones hang it on a Start menu shortcut, and an
//!   unzipped `remu.exe` has neither, so [`system`] writes the identity into the
//!   user's own registry, which needs no installer and no administrator.
//! - **Linux** has whatever notification server the desktop runs, over D-Bus,
//!   and sometimes none.
//!
//! So [`Notifier::access`] is asked before anything is shown, and a caller has
//! to have something else to do when the answer is no. Nothing here decides
//! whether a notification is wanted; that is the caller's.

#![deny(unsafe_op_in_unsafe_fn)]

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

mod sound;
#[cfg(any(target_os = "windows", test))]
mod toast_xml;

#[cfg(target_os = "macos")]
#[path = "mac.rs"]
mod platform;
#[cfg(target_os = "windows")]
#[path = "windows.rs"]
mod platform;
#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod platform;
#[cfg(any(target_os = "windows", target_os = "linux"))]
mod worker;

pub use sound::chime;

/// Who is asking to notify.
#[derive(Debug, Clone)]
pub struct App {
    /// The identifier the system files the notifications under, which on macOS
    /// is the bundle's own whatever is said here.
    pub id: &'static str,
    pub name: &'static str,
    /// A picture file for the systems that do not have the application's icon
    /// from somewhere else.
    pub icon: Option<PathBuf>,
}

/// One notification. A later one with the same tag takes its place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub tag: &'static str,
    pub title: String,
    pub body: String,
    /// With the sound the system uses for this, if its user has not turned
    /// that off.
    pub sound: bool,
}

/// Whether the system will show what it is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// Not found out yet.
    Unknown,
    Allowed,
    /// Its user has not been asked. Nothing is shown until they are.
    NotAsked,
    /// Its user, or whoever runs the computer, said no.
    Refused,
    /// There is nothing here to show it.
    Unavailable,
}

/// Something the system says back. May come on any thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The notification with this tag was clicked.
    Clicked(String),
    /// [`Notifier::access`] has a new answer.
    Access(Access),
    /// This one was not shown after all, so whoever sent it can say it another
    /// way.
    Failed(Note),
}

pub trait Notifier {
    /// The last known answer. Never waits.
    fn access(&self) -> Access;
    /// Finds out again: somebody may be coming back from the system's own
    /// settings.
    fn look_again(&self);
    /// Puts the question to the user, where the system has one. It is asked at
    /// most once by the system itself, however often this is called.
    fn ask(&self);
    fn show(&self, note: Note);
    /// Takes one back that has been dealt with elsewhere.
    fn withdraw(&self, tag: &'static str);
}

/// This system's notifications.
pub fn system(app: App, tell: impl Fn(Event) + Send + Sync + 'static) -> Box<dyn Notifier> {
    platform::new(app, Shared::new(tell))
}

/// Opens the page of the system's settings where notifications are switched on.
/// Returns whether there was one to open.
pub fn open_settings(app_id: &str) -> bool {
    let mut command = if cfg!(target_os = "macos") {
        let mut open = std::process::Command::new("/usr/bin/open");
        open.arg(format!(
            "x-apple.systempreferences:com.apple.Notifications-Settings.extension?id={app_id}"
        ));
        open
    } else if cfg!(target_os = "windows") {
        let mut explorer = std::process::Command::new("explorer.exe");
        explorer.arg("ms-settings:notifications");
        explorer
    } else {
        return false;
    };
    match command.spawn() {
        Ok(_) => true,
        Err(err) => {
            tracing::warn!(%err, "could not open the notification settings");
            false
        }
    }
}

/// What every callback of the system needs: the answer it changes and the one
/// to tell.
#[derive(Clone)]
struct Shared(Arc<Inner>);

struct Inner {
    access: Mutex<Access>,
    tell: Box<dyn Fn(Event) + Send + Sync>,
}

impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Shared").field(&self.access()).finish()
    }
}

impl Shared {
    fn new(tell: impl Fn(Event) + Send + Sync + 'static) -> Self {
        Self(Arc::new(Inner {
            access: Mutex::new(Access::Unknown),
            tell: Box::new(tell),
        }))
    }

    fn access(&self) -> Access {
        *self.0.access.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn found(&self, access: Access) {
        let before = std::mem::replace(
            &mut *self.0.access.lock().unwrap_or_else(PoisonError::into_inner),
            access,
        );
        if before != access {
            self.tell(Event::Access(access));
        }
    }

    fn tell(&self, event: Event) {
        (self.0.tell)(event);
    }
}

/// A system with no notifications to speak of.
#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
mod platform {
    use super::{Access, App, Event, Note, Notifier, Shared};

    pub fn new(_app: App, shared: Shared) -> Box<dyn Notifier> {
        shared.found(Access::Unavailable);
        Box::new(Nothing(shared))
    }

    struct Nothing(Shared);

    impl Notifier for Nothing {
        fn access(&self) -> Access {
            Access::Unavailable
        }
        fn look_again(&self) {}
        fn ask(&self) {}
        fn show(&self, note: Note) {
            self.0.tell(Event::Failed(note));
        }
        fn withdraw(&self, _tag: &'static str) {}
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    #[test]
    fn a_new_answer_is_told_once() {
        let (tx, rx) = mpsc::channel();
        let shared = Shared::new(move |event| tx.send(event).unwrap());
        assert_eq!(shared.access(), Access::Unknown);
        shared.found(Access::Allowed);
        shared.found(Access::Allowed);
        shared.found(Access::Refused);
        drop(shared.clone());
        assert_eq!(shared.access(), Access::Refused);
        let told: Vec<Event> = rx.try_iter().collect();
        assert_eq!(
            told,
            [
                Event::Access(Access::Allowed),
                Event::Access(Access::Refused)
            ]
        );
    }

    /// The real thing, on the screen of whoever runs it: a notification comes
    /// up, and clicking it within twenty seconds passes the test.
    #[test]
    #[ignore = "puts a real notification on this computer's screen, and may ask for permission"]
    fn hardware_shows_a_notification_and_hears_the_click() {
        let (tx, rx) = mpsc::channel();
        let app = App {
            id: "dev.remu.desk",
            name: "Remu",
            icon: None,
        };
        let notifier = system(app, move |event| drop(tx.send(event)));
        notifier.ask();
        let note = Note {
            tag: "chat",
            title: "Reception PC".into(),
            body: "Click me within twenty seconds".into(),
            sound: true,
        };
        std::thread::sleep(std::time::Duration::from_secs(1));
        notifier.show(note);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while let Ok(event) =
            rx.recv_timeout(until.saturating_duration_since(std::time::Instant::now()))
        {
            println!("{event:?}, access {:?}", notifier.access());
            if event == Event::Clicked("chat".into()) {
                return;
            }
        }
        panic!("no click arrived");
    }
}
