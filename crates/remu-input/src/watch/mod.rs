//! Noticing that the person at this computer is using it.
//!
//! Only the hardware counts. Everything this crate injects comes back out of
//! the same event stream it is watched on, so each platform has to say of
//! every event whose it is, and an event that anything at all marks as made by
//! a program is left out — another program's too, since that is not a person
//! either. What is passed on is a distance, a button, a turn of the wheel, or
//! "a key": never which one, which nothing here reads.
//!
//! | | How | What it needs |
//! |---|---|---|
//! | macOS | a session event tap | Accessibility, which injecting needs already |
//! | Windows | a low-level mouse hook, and raw input for the keyboard | nothing |
//! | X11 | raw XInput 2 events | nothing |
//! | Wayland | no way there is | |
//!
//! Nothing is watched until [`Watch::start`], and nothing after it is dropped.

#[cfg(any(target_os = "macos", target_os = "windows", test))]
mod by_hand;
#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod platform;
#[cfg(target_os = "windows")]
#[path = "windows.rs"]
mod platform;
#[cfg(target_os = "linux")]
#[path = "x11.rs"]
mod platform;
#[cfg(any(target_os = "linux", test))]
mod valuators;

use crate::priority::Activity;

/// Told of everything the hardware does, on a thread of the watch's own. It
/// has to be quick: on some systems the person's pointer waits for it.
pub type Sink = Box<dyn FnMut(Activity) + Send>;

#[derive(Debug, thiserror::Error)]
pub enum WatchError {
    /// This system never tells an application. Nothing the user can change.
    #[error("{0}")]
    Unsupported(&'static str),
    /// macOS has not been told to let Remu control this computer. The watch
    /// does not ask for it: injecting needs the same permission, so until it
    /// is there, nobody is controlling anything.
    #[error("macOS does not allow it without Accessibility")]
    NotAllowed,
    #[error("the system refused: {0}")]
    Refused(String),
}

/// Why this computer cannot tell when it is being used, in words for its user,
/// or `None` if it can. It is fixed for as long as they are signed in.
pub fn unsupported() -> Option<&'static str> {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        None
    }
    #[cfg(target_os = "linux")]
    {
        crate::x11::on_wayland().then_some(platform::WAYLAND)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        Some("Remu does not know how to tell on this system.")
    }
}

/// Watching the hardware, until dropped.
#[derive(Debug)]
pub struct Watch {
    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    _platform: platform::Watch,
}

impl Watch {
    /// Starts watching, and returns once it really is.
    ///
    /// Never shows a prompt: what is missing comes back as an error.
    ///
    /// # Errors
    ///
    /// See [`WatchError`]. None of them has to stop a session: without a watch
    /// the controller's input simply works as if nobody were there.
    pub fn start(sink: Sink) -> Result<Self, WatchError> {
        #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
        {
            Ok(Self {
                _platform: platform::Watch::start(sink)?,
            })
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        {
            drop(sink);
            Err(WatchError::Unsupported(
                "Remu does not know how to tell on this system.",
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The one thing to run by hand after touching a platform's watch: use the
    /// mouse and keyboard while it runs, and then let a session control the
    /// computer, which has to print nothing.
    #[test]
    #[ignore = "watches the real mouse and keyboard for ten seconds; run with --ignored"]
    fn prints_what_the_hardware_does_and_nothing_a_program_does() {
        let watch = Watch::start(Box::new(|activity| println!("{activity:?}")))
            .expect("this system can be watched");
        std::thread::sleep(std::time::Duration::from_secs(10));
        let stopping = std::time::Instant::now();
        drop(watch);
        assert!(stopping.elapsed() < std::time::Duration::from_secs(1));
    }
}
