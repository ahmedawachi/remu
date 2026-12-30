//! Toasts from a program nobody installed.
//!
//! Windows shows a toast only for an application it knows by an identity. An
//! installer would put one on a Start menu shortcut. The registry holds the
//! same thing for the current user without one, which is what is written here:
//! the name and the picture a toast is shown under. A click while Remu runs
//! comes back to the toast itself, so no COM server has to be registered.

use std::collections::HashMap;
use std::sync::mpsc::Receiver;

use windows::core::{Error, HSTRING};
use windows::Data::Xml::Dom::XmlDocument;
use windows::Foundation::TypedEventHandler;
use windows::UI::Notifications::{
    NotificationSetting, ToastNotification, ToastNotificationManager, ToastNotifier,
};
use winreg::enums::HKEY_CURRENT_USER;
use winreg::RegKey;

use super::toast_xml::{file_address, toast};
use super::worker::{Order, Worker};
use super::{Access, App, Event, Note, Notifier, Shared};

const GROUP: &str = "remu";

pub fn new(app: App, shared: Shared) -> Box<dyn Notifier> {
    Worker::start(shared, move |orders, shared| run(&app, &orders, &shared))
}

fn run(app: &App, orders: &Receiver<Order>, shared: &Shared) {
    if let Err(err) = register(app) {
        tracing::warn!(%err, "could not register Remu for notifications");
    }
    let icon = app
        .icon
        .as_deref()
        .map(|path| file_address(&path.display().to_string()));
    let mut toasts = match Toasts::new(app.id, shared.clone()) {
        Ok(toasts) => toasts,
        Err(err) => {
            tracing::warn!(%err, "Windows has no notifications for this program");
            shared.found(Access::Unavailable);
            for order in orders {
                if let Order::Show(note) = order {
                    shared.tell(Event::Failed(note));
                }
            }
            return;
        }
    };
    shared.found(toasts.access());
    for order in orders {
        match order {
            Order::Look => shared.found(toasts.access()),
            Order::Show(note) => {
                if let Err(err) = toasts.show(&note, icon.as_deref()) {
                    tracing::warn!(%err, "Windows took no notification");
                    shared.tell(Event::Failed(note));
                }
            }
            Order::Withdraw(tag) => toasts.withdraw(tag),
        }
    }
}

/// Gives Remu an identity of its own in the user's registry.
fn register(app: &App) -> std::io::Result<()> {
    let path = format!(r"Software\Classes\AppUserModelId\{}", app.id);
    let (key, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(path)?;
    key.set_value("DisplayName", &app.name)?;
    if let Some(icon) = &app.icon {
        key.set_value("IconUri", &icon.as_os_str())?;
    }
    Ok(())
}

struct Toasts {
    app_id: HSTRING,
    notifier: ToastNotifier,
    shared: Shared,
    /// Held, because letting go of one lets go of what hears its click.
    up: HashMap<&'static str, ToastNotification>,
}

impl Toasts {
    fn new(app_id: &str, shared: Shared) -> Result<Self, Error> {
        let app_id = HSTRING::from(app_id);
        Ok(Self {
            notifier: ToastNotificationManager::CreateToastNotifierWithId(&app_id)?,
            app_id,
            shared,
            up: HashMap::new(),
        })
    }

    fn access(&self) -> Access {
        match self.notifier.Setting() {
            Ok(NotificationSetting::Enabled) => Access::Allowed,
            Ok(_) => Access::Refused,
            // It has no setting for a program that never showed one. The first
            // toast makes it, and says so if it is not shown.
            Err(_) => Access::Allowed,
        }
    }

    fn show(&mut self, note: &Note, icon: Option<&str>) -> Result<(), Error> {
        let document = XmlDocument::new()?;
        document.LoadXml(&HSTRING::from(toast(note, icon)))?;
        let up = ToastNotification::CreateToastNotification(&document)?;
        up.SetTag(&HSTRING::from(note.tag))?;
        up.SetGroup(&HSTRING::from(GROUP))?;
        let (shared, tag) = (self.shared.clone(), note.tag);
        up.Activated(&TypedEventHandler::new(move |_, _| {
            shared.tell(Event::Clicked(tag.to_owned()));
            Ok(())
        }))?;
        let (shared, failed) = (self.shared.clone(), note.clone());
        up.Failed(&TypedEventHandler::new(move |_, _| {
            shared.tell(Event::Failed(failed.clone()));
            Ok(())
        }))?;
        self.notifier.Show(&up)?;
        self.up.insert(note.tag, up);
        Ok(())
    }

    fn withdraw(&mut self, tag: &'static str) {
        if self.up.remove(tag).is_none() {
            return;
        }
        // From the screen and from the list both.
        let gone = ToastNotificationManager::History().and_then(|history| {
            history.RemoveGroupedTagWithId(&HSTRING::from(tag), &HSTRING::from(GROUP), &self.app_id)
        });
        if let Err(err) = gone {
            tracing::debug!(%err, "could not take a notification back");
        }
    }
}
