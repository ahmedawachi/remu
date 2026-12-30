//! The desktop's notification server, over D-Bus.

use std::collections::HashMap;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use zbus::blocking::{connection, Proxy};
use zbus::zvariant::Value;

use super::worker::{Order, Worker};
use super::{Access, App, Event, Note, Notifier, Shared};

const SERVER: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";
/// The one action a server runs for a click on the notification itself.
const CLICK: &str = "default";
/// A server that does not answer is as good as none.
const PATIENCE: Duration = Duration::from_secs(3);

pub fn new(app: App, shared: Shared) -> Box<dyn Notifier> {
    Worker::start(shared, move |orders, shared| run(&app, &orders, &shared))
}

/// The number the server gave each notification that is up, by tag.
type Up = Arc<Mutex<HashMap<&'static str, u32>>>;

fn run(app: &App, orders: &Receiver<Order>, shared: &Shared) {
    let mut server = connect(shared);
    for order in orders {
        match order {
            Order::Look => {
                if server.is_none() {
                    server = connect(shared);
                }
            }
            Order::Show(note) => {
                let shown = server
                    .as_ref()
                    .is_some_and(|server| server.show(app, &note));
                if !shown {
                    // It may have been started since, or gone away.
                    server = connect(shared);
                    let shown = server
                        .as_ref()
                        .is_some_and(|server| server.show(app, &note));
                    if !shown {
                        shared.tell(Event::Failed(note));
                    }
                }
            }
            Order::Withdraw(tag) => {
                if let Some(server) = &server {
                    server.withdraw(tag);
                }
            }
        }
    }
}

fn connect(shared: &Shared) -> Option<Server> {
    match Server::connect(shared) {
        Ok(server) => {
            shared.found(Access::Allowed);
            Some(server)
        }
        Err(err) => {
            tracing::info!(%err, "this desktop has no notifications");
            shared.found(Access::Unavailable);
            None
        }
    }
}

struct Server {
    proxy: Proxy<'static>,
    /// It reads the text as markup.
    markup: bool,
    up: Up,
}

impl Server {
    fn connect(shared: &Shared) -> zbus::Result<Self> {
        let connection = connection::Builder::session()?
            .method_timeout(PATIENCE)
            .build()?;
        let proxy = Proxy::new_owned(connection, SERVER, PATH, SERVER)?;
        let can: Vec<String> = proxy.call("GetCapabilities", &())?;
        let up = Up::default();
        let clicks = proxy.receive_signal("ActionInvoked")?;
        let (shared, theirs) = (shared.clone(), Arc::clone(&up));
        std::thread::Builder::new()
            .name("remu-notify-clicks".into())
            .spawn(move || {
                for click in clicks {
                    let Ok((id, action)) = click.body().deserialize::<(u32, String)>() else {
                        continue;
                    };
                    if action != CLICK {
                        continue;
                    }
                    // Every program on the desktop hears every click.
                    if let Some(tag) = tag_of(&theirs, id) {
                        shared.tell(Event::Clicked(tag.to_owned()));
                    }
                }
            })
            .map_err(|err| zbus::Error::InputOutput(Arc::new(err)))?;
        Ok(Self {
            proxy,
            markup: can.iter().any(|c| c == "body-markup"),
            up,
        })
    }

    fn show(&self, app: &App, note: &Note) -> bool {
        let replaces = lock(&self.up).get(note.tag).copied().unwrap_or(0);
        let icon = app
            .icon
            .as_deref()
            .map_or_else(String::new, |path| path.display().to_string());
        let body = if self.markup {
            without_markup(&note.body)
        } else {
            note.body.clone()
        };
        let mut hints: HashMap<&str, Value<'_>> = HashMap::new();
        hints.insert("desktop-entry", Value::from("remu"));
        if note.sound {
            hints.insert("sound-name", Value::from("message-new-instant"));
        } else {
            hints.insert("suppress-sound", Value::from(true));
        }
        let actions = vec![CLICK, "Open"];
        // -1 leaves how long it stays to the desktop.
        let message = (
            app.name,
            replaces,
            icon.as_str(),
            note.title.as_str(),
            body.as_str(),
            actions,
            hints,
            -1i32,
        );
        match self.proxy.call::<_, _, u32>("Notify", &message) {
            Ok(id) => {
                lock(&self.up).insert(note.tag, id);
                true
            }
            Err(err) => {
                tracing::info!(%err, "the desktop took no notification");
                false
            }
        }
    }

    fn withdraw(&self, tag: &'static str) {
        let Some(id) = lock(&self.up).remove(tag) else {
            return;
        };
        if let Err(err) = self.proxy.call::<_, _, ()>("CloseNotification", &(id,)) {
            tracing::debug!(%err, "could not take a notification back");
        }
    }
}

fn lock(up: &Up) -> std::sync::MutexGuard<'_, HashMap<&'static str, u32>> {
    up.lock().unwrap_or_else(PoisonError::into_inner)
}

fn tag_of(up: &Up, id: u32) -> Option<&'static str> {
    lock(up)
        .iter()
        .find(|(_, n)| **n == id)
        .map(|(tag, _)| *tag)
}

/// Text a server that reads markup shows as it was written.
fn without_markup(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_is_shown_as_text_and_not_as_markup() {
        assert_eq!(
            without_markup("<a href=\"http://192.0.2.1\">a & b</a>"),
            "&lt;a href=\"http://192.0.2.1\"&gt;a &amp; b&lt;/a&gt;"
        );
    }

    #[test]
    fn another_programs_click_is_not_ours() {
        let up = Up::default();
        lock(&up).insert("chat", 7);
        assert_eq!(tag_of(&up, 7), Some("chat"));
        assert_eq!(tag_of(&up, 8), None);
    }
}
