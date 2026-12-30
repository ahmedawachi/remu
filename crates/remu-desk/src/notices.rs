//! Carries out what [`crate::attention`] decides: over the picture, through
//! the system, or in a small window of Remu's own where the system will not.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossbeam_channel::Receiver;
use remu_notify::{Access, App, Event, Note, Notifier};

use crate::attention::{Attention, Effect, News, Scene, Topic, Who, Wishes, BANNER};
use crate::state::{AppState, SidePanel};

/// How long the small window stays.
const POPUP: Duration = Duration::from_secs(10);
/// The same for somebody asking to connect, who waits this long for an answer.
const REQUEST_POPUP: Duration = Duration::from_secs(60);

/// A notice in a small window of its own, for a system that shows none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Popup {
    pub topic: Topic,
    pub title: String,
    pub body: String,
    pub until: Instant,
}

/// The icon in the window's corner or the taskbar should call for somebody.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wave {
    pub urgent: bool,
}

pub struct Notices {
    attention: Attention,
    system: Box<dyn Notifier>,
    events: Receiver<Event>,
    chime: fn(),
    was_in_front: bool,
}

impl std::fmt::Debug for Notices {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Notices")
            .field("access", &self.system.access())
            .finish_non_exhaustive()
    }
}

impl Notices {
    /// `wake` is called when the system has said something back.
    pub fn start(wake: impl Fn() + Send + Sync + 'static) -> Self {
        let app = App {
            id: remu_autostart::ID,
            name: remu_autostart::NAME,
            icon: icon_file(),
        };
        let (tx, events) = crossbeam_channel::unbounded();
        let system = remu_notify::system(app, move |event| {
            let _ = tx.send(event);
            wake();
        });
        Self::with(system, events, remu_notify::chime)
    }

    fn with(system: Box<dyn Notifier>, events: Receiver<Event>, chime: fn()) -> Self {
        Self {
            attention: Attention::default(),
            system,
            events,
            chime,
            was_in_front: true,
        }
    }

    /// Something happened: says it wherever it will be seen.
    #[must_use = "the icon has to be made to call"]
    pub fn happened(
        &mut self,
        state: &mut AppState,
        news: &News,
        who: &Who,
        in_front: bool,
        now: Instant,
    ) -> Option<Wave> {
        let panel = state.session.as_ref().map_or(SidePanel::None, |s| s.panel);
        let scene = Scene { in_front, panel };
        let wishes = Wishes::from(&state.saved);
        let about = news.topic().panel();
        let up = state.banners.iter().find(|b| Some(b.panel) == about);
        let effects = self.attention.consider(news, who, scene, wishes, up, now);
        let mut wave = None;
        for effect in effects {
            match effect {
                Effect::Banner(banner) => {
                    state.banners.retain(|b| b.panel != banner.panel);
                    state.banners.push(banner);
                }
                Effect::Tell(note) => self.tell(state, note, now),
                Effect::Wave { urgent } => wave = Some(Wave { urgent }),
                Effect::Chime => (self.chime)(),
            }
        }
        wave
    }

    /// Through the system, or in a window of our own if that is known to be no
    /// use.
    fn tell(&mut self, state: &mut AppState, note: Note, now: Instant) {
        match self.system.access() {
            Access::Allowed | Access::Unknown => self.system.show(note),
            Access::NotAsked | Access::Refused | Access::Unavailable => {
                self.pop_up(state, note, now);
            }
        }
    }

    fn pop_up(&mut self, state: &mut AppState, note: Note, now: Instant) {
        let Some(topic) = Topic::of_tag(note.tag) else {
            return;
        };
        if note.sound && state.saved.notify_sound && self.attention.may_chime(now) {
            (self.chime)();
        }
        let stays = if topic == Topic::Request {
            REQUEST_POPUP
        } else {
            POPUP
        };
        state.popup = Some(Popup {
            topic,
            title: note.title,
            body: note.body,
            until: now + stays,
        });
    }

    /// Once a frame, and while the window is hidden too. Returns the notice
    /// that was clicked, if one was.
    pub fn poll(&mut self, state: &mut AppState, in_front: bool, now: Instant) -> Option<Topic> {
        let mut clicked = None;
        for event in self.events.try_iter().collect::<Vec<_>>() {
            match event {
                Event::Clicked(tag) => clicked = Topic::of_tag(&tag).or(clicked),
                Event::Access(_) => {}
                // By now somebody may have come to look.
                Event::Failed(note) if !in_front => self.pop_up(state, note, now),
                Event::Failed(_) => {}
            }
        }
        state.notifications = self.system.access();

        if in_front && !self.was_in_front {
            self.system.look_again();
            for topic in Topic::ALL {
                self.system.withdraw(topic.tag());
                self.attention.seen(topic);
            }
            state.popup = None;
        }
        self.was_in_front = in_front;

        for note in self.attention.due(now) {
            if !in_front {
                self.tell(state, note, now);
            }
        }
        if in_front {
            // One about the panel that is open has been read, if not by the
            // time it came.
            let open = state.session.as_ref().map(|s| s.panel);
            state
                .banners
                .retain(|b| b.until > now && Some(b.panel) != open);
        } else {
            // Nobody is there to read them. Their time starts when somebody is.
            for banner in &mut state.banners {
                banner.until = banner.until.max(now + BANNER);
            }
        }
        if state.session.is_none() {
            state.banners.clear();
        }
        let answered = state.incoming.is_none();
        if state
            .popup
            .as_ref()
            .is_some_and(|p| p.until <= now || p.topic == Topic::Request && answered)
        {
            state.popup = None;
        }
        clicked
    }

    /// When [`poll`](Self::poll) next has something to do by itself.
    pub fn next(&self, state: &AppState) -> Option<Instant> {
        let banners = state.banners.iter().map(|b| b.until);
        let popup = state.popup.iter().map(|p| p.until);
        self.attention
            .next_due()
            .into_iter()
            .chain(banners)
            .chain(popup)
            .min()
    }

    /// One of the panels was opened, or what it holds was dealt with.
    pub fn looked_at(&mut self, state: &mut AppState, topic: Topic) {
        state.banners.retain(|b| Some(b.panel) != topic.panel());
        if state.popup.as_ref().is_some_and(|p| p.topic == topic) {
            state.popup = None;
        }
        self.attention.seen(topic);
        self.system.withdraw(topic.tag());
    }

    /// Takes back everything that is up: Remu is closing, and nothing would come
    /// of a click.
    pub fn leave(&self) {
        for topic in Topic::ALL {
            self.system.withdraw(topic.tag());
        }
    }

    /// Has the system put its question to the user, if there is one and it has
    /// not been put. Returns whether it was.
    pub fn ask_once(&self, state: &AppState) -> bool {
        let wanted = state.saved.notify_in_background && !state.saved.notifications_asked;
        let asks = wanted && self.system.access() == Access::NotAsked;
        if asks {
            self.system.ask();
        }
        asks
    }

    /// The button in Settings: the question if it was never answered, and the
    /// system's own page for it if the answer was no.
    pub fn allow(&self) -> bool {
        match self.system.access() {
            Access::NotAsked => {
                self.system.ask();
                true
            }
            _ => remu_notify::open_settings(remu_autostart::ID),
        }
    }
}

/// The icon as a file, for the systems that want one. On a Mac the bundle has
/// it.
fn icon_file() -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        return None;
    }
    let path = crate::store::config_dir().join("remu-icon.png");
    let icon = include_bytes!("../../../docs/media/mark.png");
    let there = std::fs::metadata(&path).is_ok_and(|m| m.len() == icon.len() as u64);
    if !there {
        if let Err(err) = std::fs::write(&path, icon) {
            tracing::debug!(%err, "could not write the icon for notifications");
            return None;
        }
    }
    Some(path)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use remu_proto::{PeerId, SessionId};

    use super::*;
    use crate::state::{IncomingRequest, SessionUi};

    #[derive(Default)]
    struct Log {
        access: Option<Access>,
        shown: Vec<Note>,
        withdrawn: Vec<&'static str>,
        asked: usize,
    }

    struct Fake(Rc<RefCell<Log>>);

    impl Notifier for Fake {
        fn access(&self) -> Access {
            self.0.borrow().access.unwrap_or(Access::Allowed)
        }
        fn look_again(&self) {}
        fn ask(&self) {
            self.0.borrow_mut().asked += 1;
        }
        fn show(&self, note: Note) {
            self.0.borrow_mut().shown.push(note);
        }
        fn withdraw(&self, tag: &'static str) {
            self.0.borrow_mut().withdrawn.push(tag);
        }
    }

    struct Desk {
        notices: Notices,
        state: AppState,
        log: Rc<RefCell<Log>>,
        events: crossbeam_channel::Sender<Event>,
        now: Instant,
    }

    impl Desk {
        fn new(access: Access) -> Self {
            let log = Rc::new(RefCell::new(Log {
                access: Some(access),
                ..Log::default()
            }));
            let (events, rx) = crossbeam_channel::unbounded();
            let mut session = SessionUi::new(PeerId::new(987_654_321).unwrap(), true);
            session.channels_open = true;
            Self {
                notices: Notices::with(Box::new(Fake(Rc::clone(&log))), rx, || {}),
                state: AppState {
                    session: Some(session),
                    ..AppState::default()
                },
                log,
                events,
                now: Instant::now(),
            }
        }

        fn message(&mut self, text: &str, in_front: bool) -> Option<Wave> {
            let news = News::Message { text: text.into() };
            self.notices
                .happened(&mut self.state, &news, &ana(), in_front, self.now)
        }

        fn poll(&mut self, in_front: bool, after: Duration) -> Option<Topic> {
            self.now += after;
            self.notices.poll(&mut self.state, in_front, self.now)
        }
    }

    const NO_TIME: Duration = Duration::ZERO;

    fn ana() -> Who {
        Who {
            id: PeerId::new(987_654_321).unwrap(),
            saved: Some("Ana".into()),
            claims: None,
        }
    }

    #[test]
    fn the_notice_over_the_picture_waits_for_somebody_to_see_it() {
        let mut desk = Desk::new(Access::Allowed);
        assert_eq!(desk.message("hello", false), Some(Wave { urgent: false }));
        assert_eq!(desk.log.borrow().shown.len(), 1);
        desk.poll(false, Duration::from_secs(600));
        assert_eq!(desk.state.banners.len(), 1);
        desk.poll(true, NO_TIME);
        assert_eq!(desk.state.banners.len(), 1, "they have only just come");
        assert!(desk.log.borrow().withdrawn.contains(&"chat"));
        desk.poll(true, BANNER);
        assert!(desk.state.banners.is_empty());
    }

    #[test]
    fn opening_the_chat_takes_every_notice_about_it_away() {
        let mut desk = Desk::new(Access::Allowed);
        let _ = desk.message("one", false);
        let _ = desk.message("two", false);
        let Desk { notices, state, .. } = &mut desk;
        notices.looked_at(state, Topic::Chat);
        assert!(desk.state.banners.is_empty());
        assert!(desk.log.borrow().withdrawn.contains(&"chat"));
        desk.poll(false, Duration::from_secs(60));
        assert_eq!(desk.log.borrow().shown.len(), 1, "the second was read");
    }

    #[test]
    fn a_message_read_on_coming_back_is_not_announced_once_the_chat_is_closed() {
        let mut desk = Desk::new(Access::Allowed);
        desk.state.session.as_mut().unwrap().panel = SidePanel::Chat;
        let _ = desk.message("hello", false);
        assert_eq!(desk.log.borrow().shown.len(), 1);
        desk.poll(true, NO_TIME);
        desk.state.session.as_mut().unwrap().panel = SidePanel::None;
        assert!(desk.state.banners.is_empty());
    }

    #[test]
    fn a_system_that_shows_nothing_gets_a_window_of_our_own() {
        for access in [Access::NotAsked, Access::Refused, Access::Unavailable] {
            let mut desk = Desk::new(access);
            let _ = desk.message("hello", false);
            assert!(desk.log.borrow().shown.is_empty());
            let popup = desk.state.popup.clone().expect("a popup");
            assert_eq!(
                (popup.title.as_str(), popup.body.as_str()),
                ("Ana", "hello")
            );
            desk.poll(false, POPUP);
            assert_eq!(desk.state.popup, None);
        }
    }

    #[test]
    fn a_notification_the_system_dropped_after_all_comes_up_in_our_window() {
        let mut desk = Desk::new(Access::Allowed);
        let _ = desk.message("hello", false);
        let note = desk.log.borrow().shown[0].clone();
        desk.events.send(Event::Failed(note)).unwrap();
        desk.poll(false, NO_TIME);
        assert!(desk.state.popup.is_some());
        desk.poll(true, NO_TIME);
        assert_eq!(desk.state.popup, None, "Remu is in front now");
    }

    #[test]
    fn a_click_says_which_notice_it_was_on_and_nonsense_is_ignored() {
        let mut desk = Desk::new(Access::Allowed);
        desk.events.send(Event::Clicked("files".into())).unwrap();
        desk.events.send(Event::Clicked("???".into())).unwrap();
        assert_eq!(desk.poll(false, NO_TIME), Some(Topic::Files));
        assert_eq!(desk.poll(false, NO_TIME), None);
    }

    #[test]
    fn a_request_stays_up_until_it_is_answered() {
        let mut desk = Desk::new(Access::Refused);
        let by = PeerId::new(555_666_777).unwrap();
        desk.state.incoming = Some(IncomingRequest {
            from: by,
            from_alias: None,
            session_id: SessionId::random(),
            needs_password: false,
            hears_sound: false,
        });
        let now = desk.now;
        let wave = desk
            .notices
            .happened(&mut desk.state, &News::Asked, &ana(), false, now);
        assert_eq!(wave, Some(Wave { urgent: true }));
        desk.poll(false, POPUP * 3);
        assert!(desk.state.popup.is_some());
        desk.state.answer_incoming();
        desk.poll(false, NO_TIME);
        assert_eq!(desk.state.popup, None);
    }

    #[test]
    fn permission_is_asked_for_once_and_only_where_there_is_a_question() {
        let mut desk = Desk::new(Access::NotAsked);
        assert!(desk.notices.ask_once(&desk.state));
        desk.state.saved.notifications_asked = true;
        assert!(!desk.notices.ask_once(&desk.state));
        assert_eq!(desk.log.borrow().asked, 1);

        let desk = Desk::new(Access::Allowed);
        assert!(!desk.notices.ask_once(&desk.state));
        let mut off = Desk::new(Access::NotAsked);
        off.state.saved.notify_in_background = false;
        assert!(!off.notices.ask_once(&off.state));
    }
}
