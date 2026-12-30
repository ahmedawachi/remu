//! The macOS notification center.
//!
//! Every call here returns at once; answers come back in blocks, on a queue of
//! the system's own.

use std::ptr::NonNull;

use block2::{DynBlock, RcBlock};
use objc2::rc::Retained;
use objc2::runtime::{Bool, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{define_class, msg_send, AllocAnyThread, DefinedClass};
use objc2_foundation::{NSArray, NSBundle, NSError, NSString};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNAuthorizationStatus, UNMutableNotificationContent, UNNotification,
    UNNotificationPresentationOptions, UNNotificationRequest, UNNotificationResponse,
    UNNotificationSettings, UNNotificationSound, UNUserNotificationCenter,
    UNUserNotificationCenterDelegate,
};

use super::{Access, App, Event, Note, Notifier, Shared};

pub fn new(_app: App, shared: Shared) -> Box<dyn Notifier> {
    // Asking for the center from outside a bundle is not an error the system
    // returns but an exception it throws, which would take Remu down.
    if !in_a_bundle() {
        tracing::debug!("not running from an app bundle; macOS takes no notifications from it");
        shared.found(Access::Unavailable);
        return Box::new(Outside(shared));
    }
    let center = UNUserNotificationCenter::currentNotificationCenter();
    let delegate = Delegate::new(shared.clone());
    center.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    let notifier = Center {
        center,
        _delegate: delegate,
        shared,
    };
    notifier.look_again();
    Box::new(notifier)
}

fn in_a_bundle() -> bool {
    let bundle = NSBundle::mainBundle();
    bundle.bundleIdentifier().is_some() && bundle.bundlePath().to_string().ends_with(".app")
}

/// A bare binary, which macOS has no name or icon to show a notification under.
struct Outside(Shared);

impl Notifier for Outside {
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

struct Center {
    center: Retained<UNUserNotificationCenter>,
    /// The center does not hold on to it.
    _delegate: Retained<Delegate>,
    shared: Shared,
}

impl Notifier for Center {
    fn access(&self) -> Access {
        self.shared.access()
    }

    fn look_again(&self) {
        let shared = self.shared.clone();
        let block = RcBlock::new(move |settings: NonNull<UNNotificationSettings>| {
            // SAFETY: the center passes a valid object that lives for as long
            // as the block runs, and it is not kept.
            let status = unsafe { settings.as_ref() }.authorizationStatus();
            let access = match status {
                UNAuthorizationStatus::NotDetermined => Access::NotAsked,
                UNAuthorizationStatus::Denied => Access::Refused,
                _ => Access::Allowed,
            };
            // A signature macOS will not take is refused when it asks, and
            // still reads as never having asked.
            if !(access == Access::NotAsked && shared.access() == Access::Refused) {
                shared.found(access);
            }
        });
        self.center
            .getNotificationSettingsWithCompletionHandler(&block);
    }

    fn ask(&self) {
        let shared = self.shared.clone();
        let block = RcBlock::new(move |granted: Bool, error: *mut NSError| {
            // SAFETY: null, or a valid error for as long as the block runs.
            if let Some(error) = unsafe { error.as_ref() } {
                tracing::info!(error = %error.localizedDescription(), "macOS refused notifications");
            }
            shared.found(if granted.as_bool() {
                Access::Allowed
            } else {
                Access::Refused
            });
        });
        self.center
            .requestAuthorizationWithOptions_completionHandler(
                UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
                &block,
            );
    }

    fn show(&self, note: Note) {
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(&note.title));
        content.setBody(&NSString::from_str(&note.body));
        // One stack per kind in Notification Center.
        content.setThreadIdentifier(&NSString::from_str(note.tag));
        if note.sound {
            content.setSound(Some(&UNNotificationSound::defaultSound()));
        }
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
            &NSString::from_str(note.tag),
            &content,
            None,
        );
        let shared = self.shared.clone();
        let block = RcBlock::new(move |error: *mut NSError| {
            // SAFETY: null, or a valid error for as long as the block runs.
            if let Some(error) = unsafe { error.as_ref() } {
                tracing::info!(error = %error.localizedDescription(), "macOS took no notification");
                shared.tell(Event::Failed(note.clone()));
            }
        });
        self.center
            .addNotificationRequest_withCompletionHandler(&request, Some(&block));
    }

    fn withdraw(&self, tag: &'static str) {
        let tags = NSArray::from_retained_slice(&[NSString::from_str(tag)]);
        self.center
            .removeDeliveredNotificationsWithIdentifiers(&tags);
    }
}

define_class!(
    // SAFETY: NSObject asks nothing of its subclasses, and this one has no
    // `Drop` of its own.
    #[unsafe(super(NSObject))]
    #[name = "RemuNotificationDelegate"]
    #[ivars = Shared]
    struct Delegate;

    // SAFETY: nothing beyond what NSObject already does.
    unsafe impl NSObjectProtocol for Delegate {}

    // SAFETY: both methods have the signatures the protocol declares, and each
    // calls its completion handler exactly once.
    unsafe impl UNUserNotificationCenterDelegate for Delegate {
        /// Asked while Remu is the active application. It can be that with its
        /// window in the Dock, and whether anyone is looking was settled before
        /// this was sent, so it is always shown.
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present(
            &self,
            _center: &UNUserNotificationCenter,
            _notification: &UNNotification,
            done: &DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            done.call((UNNotificationPresentationOptions::Banner
                | UNNotificationPresentationOptions::List
                | UNNotificationPresentationOptions::Sound,));
        }

        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn did_receive(
            &self,
            _center: &UNUserNotificationCenter,
            response: &UNNotificationResponse,
            done: &DynBlock<dyn Fn()>,
        ) {
            let tag = response.notification().request().identifier().to_string();
            self.ivars().tell(Event::Clicked(tag));
            done.call(());
        }
    }
);

impl Delegate {
    fn new(shared: Shared) -> Retained<Self> {
        let this = Self::alloc().set_ivars(shared);
        // SAFETY: `init` of NSObject takes nothing and cannot fail.
        unsafe { msg_send![super(this), init] }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    #[test]
    fn outside_a_bundle_a_note_comes_back_instead_of_an_exception() {
        assert!(!in_a_bundle(), "a test binary is never in one");
        let (tx, rx) = mpsc::channel();
        let app = App {
            id: "dev.remu.desk",
            name: "Remu",
            icon: None,
        };
        let notifier = new(app, Shared::new(move |event| tx.send(event).unwrap()));
        assert_eq!(notifier.access(), Access::Unavailable);
        let note = Note {
            tag: "chat",
            title: "Reception PC".into(),
            body: "hello".into(),
            sound: false,
        };
        notifier.ask();
        notifier.show(note.clone());
        let told: Vec<Event> = rx.try_iter().collect();
        assert_eq!(
            told,
            [Event::Access(Access::Unavailable), Event::Failed(note)]
        );
    }
}
