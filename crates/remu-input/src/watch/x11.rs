//! Watching through the raw events of XInput 2.
//!
//! The server names the device behind every one of them, and what XTest
//! injects comes from devices of its own, which is how enigo's input is told
//! apart. Raw events are delivered whatever window has the keyboard, and even
//! while another program has grabbed it.

use std::sync::Arc;
use std::thread::JoinHandle;

use x11rb::connection::Connection;
use x11rb::protocol::xinput::{self, ConnectionExt as _, XIEventMask};
use x11rb::protocol::xproto::{
    AtomEnum, ClientMessageEvent, ConnectionExt as _, CreateWindowAux, EventMask, WindowClass,
};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;

use super::{valuators, Sink, WatchError};
use crate::priority::Activity;

pub(super) const WAYLAND: &str =
    "Wayland does not tell an application when the mouse and keyboard are being used.";

#[derive(Debug)]
pub(super) struct Watch {
    connection: Arc<RustConnection>,
    /// A window of the watch's own that is never shown, to be woken through.
    window: u32,
    thread: Option<JoinHandle<()>>,
}

impl Watch {
    pub(super) fn start(sink: Sink) -> Result<Self, WatchError> {
        if crate::x11::on_wayland() {
            return Err(WatchError::Unsupported(WAYLAND));
        }
        let (connection, window, programs) =
            open().map_err(|error| WatchError::Refused(error.to_string()))?;
        let connection = Arc::new(connection);
        let listening = Arc::clone(&connection);
        let thread = std::thread::Builder::new()
            .name("remu-watch".into())
            .spawn(move || watch(sink, &listening, window, &programs))
            .map_err(|error| WatchError::Refused(error.to_string()))?;
        Ok(Self {
            connection,
            window,
            thread: Some(thread),
        })
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        let wake = ClientMessageEvent::new(32, self.window, AtomEnum::NONE, [0; 5]);
        // To no mask at all, which delivers it to whoever made the window.
        let sent = self
            .connection
            .send_event(false, self.window, EventMask::NO_EVENT, wake)
            .is_ok()
            && self.connection.flush().is_ok();
        if let Some(thread) = self.thread.take() {
            // With the connection broken the thread has its own error to end on.
            if sent || thread.is_finished() {
                let _ = thread.join();
            }
        }
    }
}

type Opened = (RustConnection, u32, Vec<xinput::DeviceId>);

/// Connects, and asks for the raw events. Also returns the devices that are
/// programs.
fn open() -> Result<Opened, Box<dyn std::error::Error>> {
    let (connection, screen) = x11rb::connect(None)?;
    let root = connection
        .setup()
        .roots
        .get(screen)
        .ok_or("the X server has no such screen")?
        .root;
    // 2.1 is where raw events began to name the device they came from.
    let version = connection.xinput_xi_query_version(2, 2)?.reply()?;
    if (version.major_version, version.minor_version) < (2, 1) {
        return Err("the X server's XInput is older than 2.1".into());
    }
    let devices = connection
        .xinput_xi_query_device(xinput::Device::ALL)?
        .reply()?;
    let programs = devices
        .infos
        .iter()
        .filter(|device| made_of_software(&device.name))
        .map(|device| device.deviceid)
        .collect::<Vec<_>>();
    if programs.is_empty() {
        // Then what is injected could not be told from a hand, and the
        // controller would be locked out by its own input.
        return Err("the X server does not name its XTEST devices".into());
    }
    let mask = xinput::EventMask {
        deviceid: xinput::Device::ALL_MASTER.into(),
        mask: vec![
            XIEventMask::RAW_MOTION
                | XIEventMask::RAW_BUTTON_PRESS
                | XIEventMask::RAW_BUTTON_RELEASE
                | XIEventMask::RAW_KEY_PRESS
                | XIEventMask::RAW_KEY_RELEASE,
        ],
    };
    connection.xinput_xi_select_events(root, &[mask])?.check()?;
    let window = connection.generate_id()?;
    connection
        .create_window(
            0,
            window,
            root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            x11rb::COPY_FROM_PARENT,
            &CreateWindowAux::new(),
        )?
        .check()?;
    Ok((connection, window, programs))
}

/// XTest's devices are called "Virtual core XTEST pointer" and "Virtual core
/// XTEST keyboard", and any further ones after the seat they belong to.
fn made_of_software(name: &[u8]) -> bool {
    String::from_utf8_lossy(name).contains("XTEST")
}

fn watch(mut sink: Sink, connection: &RustConnection, window: u32, programs: &[xinput::DeviceId]) {
    loop {
        match connection.wait_for_event() {
            Ok(Event::ClientMessage(message)) if message.window == window => return,
            Ok(event) => {
                if let Some(activity) = activity(&event, programs) {
                    sink(activity);
                }
            }
            Err(error) => {
                tracing::debug!(%error, "lost the X server; no longer watching");
                return;
            }
        }
    }
}

/// What the hardware did, or `None` for anything a program did.
fn activity(event: &Event, programs: &[xinput::DeviceId]) -> Option<Activity> {
    let by_hand = |source| !programs.contains(&source);
    match event {
        Event::XinputRawMotion(event) if by_hand(event.sourceid) => {
            let values: Vec<_> = event
                .axisvalues
                .iter()
                .map(|value| (value.integral, value.frac))
                .collect();
            valuators::movement(&event.valuator_mask, &values)
                .map(|(dx, dy)| Activity::Moved { dx, dy })
        }
        Event::XinputRawButtonPress(event) if by_hand(event.sourceid) => {
            Some(button(event.detail, true))
        }
        // The wheel is a button here, and its release comes with its press.
        Event::XinputRawButtonRelease(event)
            if by_hand(event.sourceid) && !is_wheel(event.detail) =>
        {
            Some(button(event.detail, false))
        }
        Event::XinputRawKeyPress(event) | Event::XinputRawKeyRelease(event)
            if by_hand(event.sourceid) =>
        {
            Some(Activity::Key)
        }
        _ => None,
    }
}

fn is_wheel(button: u32) -> bool {
    (4..=7).contains(&button)
}

fn button(number: u32, down: bool) -> Activity {
    if is_wheel(number) {
        Activity::Wheel
    } else {
        Activity::Button { down }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const XTEST: xinput::DeviceId = 4;
    const MOUSE: xinput::DeviceId = 9;

    fn press(sourceid: xinput::DeviceId, detail: u32) -> Event {
        Event::XinputRawButtonPress(xinput::RawButtonPressEvent {
            sourceid,
            detail,
            ..Default::default()
        })
    }

    #[test]
    fn what_xtest_injects_is_not_a_hand_on_the_mouse() {
        assert_eq!(activity(&press(XTEST, 1), &[XTEST]), None);
        assert_eq!(
            activity(&press(MOUSE, 1), &[XTEST]),
            Some(Activity::Button { down: true })
        );
        assert_eq!(activity(&press(MOUSE, 5), &[XTEST]), Some(Activity::Wheel));
        assert!(made_of_software(b"Virtual core XTEST pointer"));
        assert!(!made_of_software(b"Logitech MX Master 3"));
    }

    #[test]
    fn a_wheel_never_looks_like_a_button_let_go() {
        let release = Event::XinputRawButtonRelease(xinput::RawButtonReleaseEvent {
            sourceid: MOUSE,
            detail: 4,
            ..Default::default()
        });
        assert_eq!(activity(&release, &[XTEST]), None);
    }
}
