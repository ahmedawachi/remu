//! Watching through an event tap.
//!
//! The tap sits at the session, where hardware and posted events both pass and
//! no other user's do. It needs a permission, and which one depends on the
//! kind: one that only listens needs Input Monitoring or Accessibility, one
//! that could also change what it sees needs Accessibility. Injecting needs
//! Accessibility anyway, so it is all that is ever relied on here, and nothing
//! is created without it: creating a tap that is not allowed is what makes
//! macOS put up a prompt.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::Duration;

use core_foundation::runloop::CFRunLoop;
use core_graphics::event::{
    CGEvent, CGEventField, CGEventTap, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement,
    CGEventType, CallbackResult, EventField,
};

use super::{by_hand, Sink, WatchError};
use crate::permissions::{self, PermissionState};
use crate::priority::Activity;

/// `kCGScrollWheelEventMomentumPhase`, which the bindings have no name for.
/// Not zero while a page glides on after the fingers have left the trackpad.
const MOMENTUM_PHASE: CGEventField = 123;

const WATCHED: [CGEventType; 14] = [
    CGEventType::MouseMoved,
    CGEventType::LeftMouseDragged,
    CGEventType::RightMouseDragged,
    CGEventType::OtherMouseDragged,
    CGEventType::LeftMouseDown,
    CGEventType::LeftMouseUp,
    CGEventType::RightMouseDown,
    CGEventType::RightMouseUp,
    CGEventType::OtherMouseDown,
    CGEventType::OtherMouseUp,
    CGEventType::ScrollWheel,
    CGEventType::KeyDown,
    CGEventType::KeyUp,
    // What a modifier sends instead of the two above.
    CGEventType::FlagsChanged,
];

/// How long a tap the system switched off is left alone before another is made
/// in its place.
const AGAIN: Duration = Duration::from_millis(100);

#[derive(Debug)]
pub(super) struct Watch {
    run_loop: CFRunLoop,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Watch {
    pub(super) fn start(sink: Sink) -> Result<Self, WatchError> {
        if permissions::accessibility() != PermissionState::Granted {
            return Err(WatchError::NotAllowed);
        }
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = Arc::clone(&stop);
        let (ready, started) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("remu-watch".into())
            .spawn(move || watch(sink, &stopping, ready))
            .map_err(|error| WatchError::Refused(error.to_string()))?;
        match started.recv() {
            Ok(run_loop) => Ok(Self {
                run_loop,
                stop,
                thread: Some(thread),
            }),
            // The thread is gone, and the tap was why.
            Err(_) => Err(WatchError::Refused("no event tap".into())),
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let Some(thread) = self.thread.take() else {
            return;
        };
        // Told again until it hears: a run loop that is asked to stop in the
        // moment before it starts never knows it was.
        while !thread.is_finished() {
            self.run_loop.stop();
            std::thread::sleep(Duration::from_millis(2));
        }
        let _ = thread.join();
    }
}

fn watch(sink: Sink, stop: &AtomicBool, ready: mpsc::Sender<CFRunLoop>) {
    let sink = RefCell::new(sink);
    let mut ready = Some(ready);
    // Only listening leaves the person's own input out of this thread's hands.
    // The other kind works on Accessibility alone, whatever this answers.
    let options = if objc2_core_graphics::CGPreflightListenEventAccess() {
        CGEventTapOptions::ListenOnly
    } else {
        CGEventTapOptions::Default
    };
    while !stop.load(Ordering::Acquire) {
        let watched = CGEventTap::with_enabled(
            CGEventTapLocation::Session,
            CGEventTapPlacement::HeadInsertEventTap,
            options,
            WATCHED.to_vec(),
            |_, kind, event| {
                match kind {
                    // The system switches a tap off that was once slow to
                    // answer, for good. Leaving the run loop makes a new one.
                    CGEventType::TapDisabledByTimeout | CGEventType::TapDisabledByUserInput => {
                        CFRunLoop::get_current().stop();
                    }
                    _ => {
                        if let (Some(activity), Ok(mut sink)) =
                            (activity(kind, event), sink.try_borrow_mut())
                        {
                            sink(activity);
                        }
                    }
                }
                CallbackResult::Keep
            },
            || {
                if let Some(ready) = ready.take() {
                    let _ = ready.send(CFRunLoop::get_current());
                }
                CFRunLoop::run_current();
            },
        );
        if watched.is_err() {
            tracing::debug!("macOS would not make an event tap");
            return;
        }
        if !stop.load(Ordering::Acquire) {
            std::thread::sleep(AGAIN);
        }
    }
}

/// What the hardware did, or `None` for anything a program did.
fn activity(kind: CGEventType, event: &CGEvent) -> Option<Activity> {
    let field = |field| event.get_integer_value_field(field);
    if !by_hand::on_macos(
        field(EventField::EVENT_SOURCE_UNIX_PROCESS_ID),
        field(EventField::EVENT_SOURCE_USER_DATA),
    ) {
        return None;
    }
    match kind {
        CGEventType::MouseMoved
        | CGEventType::LeftMouseDragged
        | CGEventType::RightMouseDragged
        | CGEventType::OtherMouseDragged => Some(Activity::Moved {
            dx: field(EventField::MOUSE_EVENT_DELTA_X) as f64,
            dy: field(EventField::MOUSE_EVENT_DELTA_Y) as f64,
        }),
        CGEventType::LeftMouseDown | CGEventType::RightMouseDown | CGEventType::OtherMouseDown => {
            Some(Activity::Button { down: true })
        }
        CGEventType::LeftMouseUp | CGEventType::RightMouseUp | CGEventType::OtherMouseUp => {
            Some(Activity::Button { down: false })
        }
        CGEventType::ScrollWheel => (field(MOMENTUM_PHASE) == 0).then_some(Activity::Wheel),
        CGEventType::KeyDown | CGEventType::KeyUp | CGEventType::FlagsChanged => {
            Some(Activity::Key)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_graphics::display::CGPoint;
    use core_graphics::event::CGMouseButton;
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};

    /// An event as this process would post it. Nothing here posts one.
    fn event(kind: CGEventType) -> CGEvent {
        let source = CGEventSource::new(CGEventSourceStateID::Private).expect("an event source");
        CGEvent::new_mouse_event(source, kind, CGPoint::new(5.0, 5.0), CGMouseButton::Left)
            .expect("an event")
    }

    /// The same, as it would come from the hardware.
    fn by_hand(kind: CGEventType) -> CGEvent {
        let event = event(kind);
        event.set_integer_value_field(EventField::EVENT_SOURCE_UNIX_PROCESS_ID, 0);
        event
    }

    #[test]
    fn an_event_made_in_this_process_says_so_before_it_is_ever_posted() {
        let made = event(CGEventType::MouseMoved);
        assert_eq!(
            made.get_integer_value_field(EventField::EVENT_SOURCE_UNIX_PROCESS_ID),
            i64::from(std::process::id())
        );
        assert_eq!(activity(CGEventType::MouseMoved, &made), None);
    }

    #[test]
    fn a_hardware_event_is_read_for_what_it_did() {
        let moved = by_hand(CGEventType::MouseMoved);
        moved.set_integer_value_field(EventField::MOUSE_EVENT_DELTA_X, -7);
        moved.set_integer_value_field(EventField::MOUSE_EVENT_DELTA_Y, 2);
        assert_eq!(
            activity(CGEventType::MouseMoved, &moved),
            Some(Activity::Moved { dx: -7.0, dy: 2.0 })
        );
        let down = by_hand(CGEventType::RightMouseDown);
        assert_eq!(
            activity(CGEventType::RightMouseDown, &down),
            Some(Activity::Button { down: true })
        );
    }

    #[test]
    fn a_page_gliding_after_the_fingers_left_is_nobody_scrolling() {
        // The fields are all that is read, so the carrier does not matter.
        let scroll = by_hand(CGEventType::MouseMoved);
        assert_eq!(
            activity(CGEventType::ScrollWheel, &scroll),
            Some(Activity::Wheel)
        );
        scroll.set_type(CGEventType::ScrollWheel);
        scroll.set_integer_value_field(MOMENTUM_PHASE, 2);
        assert_eq!(activity(CGEventType::ScrollWheel, &scroll), None);
    }
}
