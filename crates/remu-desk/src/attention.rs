//! What to do about something that has just happened, so that whoever is at
//! this desk knows, once, and in the place they are looking at.
//!
//! Three rules, all of them here and none of them in the views:
//!
//! - Nothing is announced that is already on the screen in front of somebody.
//! - With Remu in front, it is said in the window. Behind other windows, or in
//!   the Dock, the system says it, because nobody would see the window.
//! - The other desk writes the words and decides how often they come, so what
//!   comes in quick succession is one notice with a count, and the longer it
//!   goes on the further apart the notices are.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use remu_notify::Note;
use remu_proto::name::one_line;
use remu_proto::{PeerId, Settings};
use uuid::Uuid;

use crate::state::{SidePanel, TransferPhase, TransferRow};
use crate::widgets::format_bytes;

/// Characters of a message that are shown in a notice.
const PREVIEW: usize = 160;
/// The least time between two notices of one kind.
const GAP: Duration = Duration::from_secs(4);
/// What that grows to while they keep coming.
const LONGEST_GAP: Duration = Duration::from_secs(64);
/// The least time between two sounds.
const QUIET: Duration = Duration::from_secs(3);
/// The least time between two bounces in the Dock, or flashes in the taskbar.
const STILL: Duration = Duration::from_secs(10);

/// How long a notice stays over the picture.
pub const BANNER: Duration = Duration::from_secs(7);
/// The same for a file, which waits for an answer.
pub const OFFER_BANNER: Duration = Duration::from_secs(30);

/// What a notice is about. One of each is up at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Topic {
    Chat,
    Files,
    /// Somebody asks to connect.
    Request,
    /// A session began or ended.
    Session,
}

impl Topic {
    pub const ALL: [Topic; 4] = [Topic::Chat, Topic::Files, Topic::Request, Topic::Session];

    /// What the system knows a notification by.
    pub fn tag(self) -> &'static str {
        match self {
            Topic::Chat => "chat",
            Topic::Files => "files",
            Topic::Request => "request",
            Topic::Session => "session",
        }
    }

    pub fn of_tag(tag: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|topic| topic.tag() == tag)
    }

    /// What the time between two notices grows to while they keep coming.
    /// Somebody asking to connect waits a minute for an answer, and must not
    /// spend it held back because others asked before.
    fn longest_gap(self) -> Duration {
        match self {
            Topic::Chat | Topic::Files => LONGEST_GAP,
            Topic::Request | Topic::Session => GAP,
        }
    }

    /// Where in a session it can be looked at.
    pub fn panel(self) -> Option<SidePanel> {
        match self {
            Topic::Chat => Some(SidePanel::Chat),
            Topic::Files => Some(SidePanel::Files),
            Topic::Request | Topic::Session => None,
        }
    }
}

/// The desk that news is from. The number is who it is: a name of its own is
/// only what it says, and a caller picks one to be believed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Who {
    pub id: PeerId,
    /// What this user saved it as.
    pub saved: Option<String>,
    /// What it calls itself.
    pub claims: Option<String>,
}

impl Who {
    /// What to call it in a sentence that says nothing more about it.
    pub fn name(&self) -> String {
        self.saved.clone().unwrap_or_else(|| self.id.grouped())
    }

    /// The name it gives itself, where that is the only one there is.
    fn only_claims(&self) -> Option<&str> {
        self.claims.as_deref().filter(|_| self.saved.is_none())
    }
}

/// Something that happened by itself.
#[derive(Debug, Clone, PartialEq)]
pub enum News {
    Message {
        text: String,
    },
    Offered {
        id: Uuid,
        name: String,
        size: u64,
    },
    /// Saved here, at this path.
    Arrived {
        path: PathBuf,
    },
    /// Files this user copied on the other desk are on the clipboard here.
    Copied {
        name: String,
    },
    FileFailed {
        name: String,
        why: String,
        outgoing: bool,
    },
    /// It wants to connect.
    Asked,
    /// A session is up that nobody here had just agreed to.
    Connected {
        controlling: bool,
    },
    Ended {
        why: String,
    },
    /// A call came to nothing.
    NoAnswer {
        why: String,
    },
}

impl News {
    pub fn topic(&self) -> Topic {
        match self {
            News::Message { .. } => Topic::Chat,
            News::Offered { .. }
            | News::Arrived { .. }
            | News::Copied { .. }
            | News::FileFailed { .. } => Topic::Files,
            News::Asked => Topic::Request,
            News::Connected { .. } | News::Ended { .. } | News::NoAnswer { .. } => Topic::Session,
        }
    }

    /// The news in a transfer's change of phase, if it is any. The rest of its
    /// life is this user's own doing.
    pub fn of_transfer(row: &TransferRow, who: &Who) -> Option<Self> {
        let name = row.name.clone();
        match &row.phase {
            TransferPhase::Offered if !row.outgoing => Some(News::Offered {
                id: row.transfer_id,
                name,
                size: row.size,
            }),
            TransferPhase::Saved(path) => Some(News::Arrived { path: path.clone() }),
            TransferPhase::OnClipboard if !row.outgoing => Some(News::Copied { name }),
            TransferPhase::Failed(_) => Some(News::FileFailed {
                name,
                why: row.status_text(&who.name()),
                outgoing: row.outgoing,
            }),
            _ => None,
        }
    }

    /// In a few words, for a window that may show anything: a heading, and
    /// what stands under it.
    fn words(&self, who: &Who) -> (String, String) {
        self.with_claim(who, self.plainly(who))
    }

    /// The same for a screen others may be looking at, for a user who does not
    /// want messages and the names of files on it.
    fn discreetly(&self, who: &Who) -> (String, String) {
        let (title, body) = self.plainly(who);
        let body = match self {
            News::Message { .. } => "Sent you a message.".to_owned(),
            News::Offered { .. } => "Open Remu to accept or decline.".to_owned(),
            News::Arrived { .. } | News::FileFailed { .. } => "Open Remu to see which.".to_owned(),
            News::Copied { .. } => "It is on your clipboard, ready to paste.".to_owned(),
            _ => body,
        };
        self.with_claim(who, (title, body))
    }

    /// Adds what the other desk calls itself, as its own word for it. A
    /// notice under a name this user knows must be from the desk they gave it
    /// to.
    fn with_claim(&self, who: &Who, (title, body): (String, String)) -> (String, String) {
        let Some(claim) = who.only_claims() else {
            return (title, body);
        };
        let calls_itself = format!("calls itself \u{201c}{claim}\u{201d}");
        match self {
            // What stands under it is their message, and nothing of ours.
            News::Message { .. } => (format!("{title} {calls_itself}"), body),
            // Not about who it was.
            News::FileFailed { .. } => (title, body),
            _ => (title, format!("It {calls_itself}. {body}")),
        }
    }

    fn plainly(&self, from: &Who) -> (String, String) {
        let who = from.name();
        match self {
            News::Message { text } => (who, one_line(text, PREVIEW)),
            News::Offered { name, size, .. } => (
                format!("{who} wants to send you a file"),
                format!("{name}, {}", format_bytes(*size)),
            ),
            News::Arrived { path } => {
                let named = |part: Option<&std::ffi::OsStr>| {
                    part.map_or_else(String::new, |n| n.to_string_lossy().into_owned())
                };
                let name = named(path.file_name());
                let folder = named(path.parent().and_then(|folder| folder.file_name()));
                (
                    format!("A file from {who} arrived"),
                    if folder.is_empty() {
                        name
                    } else {
                        format!("{name}, saved in {folder}")
                    },
                )
            }
            News::Copied { name } => (
                format!("What you copied on {who} is here"),
                format!("{name}, on your clipboard and ready to paste."),
            ),
            News::FileFailed {
                name,
                why,
                outgoing,
            } => (
                if *outgoing {
                    "A file was not sent".to_owned()
                } else {
                    "A file did not arrive".to_owned()
                },
                format!("{name}: {why}"),
            ),
            News::Asked => {
                let answer = "Open Remu to accept or decline.";
                (
                    format!("{who} wants to connect"),
                    if from.saved.is_some() {
                        format!("{}. {answer}", from.id.grouped())
                    } else {
                        answer.to_owned()
                    },
                )
            }
            News::Connected { controlling: true } => (
                format!("Connected to {who}"),
                "The session is open in Remu.".to_owned(),
            ),
            News::Connected { controlling: false } => (
                format!("{who} is connected to this computer"),
                "Open Remu to see what they can do, or to end it.".to_owned(),
            ),
            News::Ended { why } => (format!("The session with {who} ended"), why.clone()),
            News::NoAnswer { why } => (format!("Could not connect to {who}"), why.clone()),
        }
    }
}

/// Where whoever is at this desk is looking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scene {
    /// Remu's window has the keyboard.
    pub in_front: bool,
    /// What is open beside the session.
    pub panel: SidePanel,
}

impl Scene {
    /// Whether it can be seen without being told.
    fn shows(self, topic: Topic) -> bool {
        self.in_front && topic.panel().is_none_or(|panel| panel == self.panel)
    }
}

/// What this user wants of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wishes {
    pub in_background: bool,
    pub previews: bool,
    pub sound: bool,
}

impl From<&Settings> for Wishes {
    fn from(settings: &Settings) -> Self {
        Self {
            in_background: settings.notify_in_background,
            previews: settings.notify_previews,
            sound: settings.notify_sound,
        }
    }
}

/// A notice over the session, about one of its panels.
#[derive(Debug, Clone, PartialEq)]
pub struct Banner {
    pub panel: SidePanel,
    pub title: String,
    pub body: String,
    /// How many came before this one and were not looked at.
    pub more: usize,
    /// The file it asks about, while that is the only one.
    pub offer: Option<Uuid>,
    /// The file that has just been saved, to be shown where it is.
    pub saved: Option<PathBuf>,
    /// Something went wrong.
    pub failed: bool,
    pub until: Instant,
}

/// One thing to do about it.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    /// Say it in the window.
    Banner(Banner),
    /// Have the system say it.
    Tell(Note),
    /// Bounce in the Dock, or flash in the taskbar: until somebody comes if
    /// `urgent`, otherwise once.
    Wave {
        urgent: bool,
    },
    Chime,
}

/// The pace at which one topic may come up.
#[derive(Debug, Clone)]
struct Pace {
    last: Option<Instant>,
    gap: Duration,
    /// The newest one held back, and how many are with it.
    held: Option<(Note, usize)>,
}

impl Default for Pace {
    fn default() -> Self {
        Self {
            last: None,
            gap: GAP,
            held: None,
        }
    }
}

impl Pace {
    fn free_at(&self) -> Option<Instant> {
        self.last.map(|last| last + self.gap)
    }

    /// The note to show now: this one, with what was held back before it, or
    /// none yet.
    fn admit(&mut self, note: Note, longest: Duration, now: Instant) -> Option<Note> {
        let with = self.held.take().map_or(0, |(_, count)| count);
        if self.free_at().is_some_and(|free| now < free) {
            self.held = Some((note, with + 1));
            return None;
        }
        self.showed(longest, now);
        Some(counted(note, with))
    }

    /// The one held back, once it may be shown.
    fn due(&mut self, longest: Duration, now: Instant) -> Option<Note> {
        if self.free_at().is_some_and(|free| now < free) {
            return None;
        }
        let (note, count) = self.held.take()?;
        self.showed(longest, now);
        Some(counted(note, count - 1))
    }

    fn showed(&mut self, longest: Duration, now: Instant) {
        // A conversation gets a notice every few seconds; a flood gets one a
        // minute. After a quiet while it starts over.
        self.gap = match self.last {
            Some(last) if now.saturating_duration_since(last) < self.gap * 2 => {
                (self.gap * 2).min(longest)
            }
            _ => GAP,
        };
        self.last = Some(now);
    }
}

fn counted(mut note: Note, more: usize) -> Note {
    if more > 0 {
        note.body.push_str(&format!("\nand {more} more"));
    }
    note
}

/// The judgement, and what it has to remember for it.
#[derive(Debug, Default)]
pub struct Attention {
    paces: [Pace; 4],
    chimed: Option<Instant>,
    waved: Option<Instant>,
}

impl Attention {
    fn pace(&mut self, topic: Topic) -> &mut Pace {
        &mut self.paces[topic as usize]
    }

    /// What to do about `news` from `who`. `up` is the notice about the same
    /// thing that is already over the picture.
    pub fn consider(
        &mut self,
        news: &News,
        who: &Who,
        scene: Scene,
        wishes: Wishes,
        up: Option<&Banner>,
        now: Instant,
    ) -> Vec<Effect> {
        let topic = news.topic();
        if scene.shows(topic) {
            return Vec::new();
        }
        // Fetched because this user copied it: they need to hear that it is
        // here, not to be called back or to look at anything.
        let theirs_already = matches!(news, News::Copied { .. });
        if theirs_already && scene.in_front {
            // A line in the window says it, as it does whatever they do there.
            return Vec::new();
        }
        let mut effects = Vec::new();
        if let Some(panel) = topic.panel().filter(|_| !theirs_already) {
            effects.push(Effect::Banner(banner(news, who, panel, up, now)));
        }
        let message = topic == Topic::Chat;
        if scene.in_front {
            if message && wishes.sound && self.may_chime(now) {
                effects.push(Effect::Chime);
            }
            return effects;
        }

        let urgent = topic == Topic::Request;
        let still = self
            .waved
            .is_some_and(|at| now.saturating_duration_since(at) < STILL);
        if urgent || !still && !theirs_already {
            self.waved = Some(now);
            effects.push(Effect::Wave { urgent });
        }
        if !wishes.in_background {
            if message && wishes.sound && self.may_chime(now) {
                effects.push(Effect::Chime);
            }
            return effects;
        }
        let (title, body) = if wishes.previews {
            news.words(who)
        } else {
            news.discreetly(who)
        };
        let note = Note {
            tag: topic.tag(),
            title,
            body,
            sound: message && wishes.sound || urgent,
        };
        let told = self.pace(topic).admit(note, topic.longest_gap(), now);
        effects.extend(told.map(Effect::Tell));
        effects
    }

    /// The notices held back until now.
    pub fn due(&mut self, now: Instant) -> Vec<Note> {
        Topic::ALL
            .into_iter()
            .filter_map(|topic| self.pace(topic).due(topic.longest_gap(), now))
            .collect()
    }

    /// When [`due`](Self::due) next has something.
    pub fn next_due(&self) -> Option<Instant> {
        self.paces
            .iter()
            .filter(|pace| pace.held.is_some())
            .filter_map(Pace::free_at)
            .min()
    }

    /// It has been looked at, so nothing held back about it is news any more.
    pub fn seen(&mut self, topic: Topic) {
        self.pace(topic).held = None;
    }

    /// Whether a sound may be made now, counting it if so.
    pub fn may_chime(&mut self, now: Instant) -> bool {
        let quiet = self
            .chimed
            .is_none_or(|at| now.saturating_duration_since(at) >= QUIET);
        if quiet {
            self.chimed = Some(now);
        }
        quiet
    }
}

fn banner(news: &News, who: &Who, panel: SidePanel, up: Option<&Banner>, now: Instant) -> Banner {
    let (title, body) = news.words(who);
    let more = up.map_or(0, |banner| banner.more + 1);
    let offer = match news {
        // With another already waiting, one pair of buttons would be a guess
        // about which of them it answers.
        News::Offered { id, .. } if up.is_none_or(|b| b.offer.is_none()) => Some(*id),
        _ => None,
    };
    let offered = matches!(news, News::Offered { .. });
    Banner {
        panel,
        title,
        body,
        more,
        offer,
        saved: match news {
            News::Arrived { path } => Some(path.clone()),
            _ => None,
        },
        failed: matches!(news, News::FileFailed { .. }),
        until: now + if offered { OFFER_BANNER } else { BANNER },
    }
}

#[cfg(test)]
mod tests {
    use remu_proto::TransferError;

    use super::*;
    use crate::state::TransferFailure;

    const AWAY: Scene = Scene {
        in_front: false,
        panel: SidePanel::None,
    };
    const FRONT: Scene = Scene {
        in_front: true,
        panel: SidePanel::None,
    };
    const ALL: Wishes = Wishes {
        in_background: true,
        previews: true,
        sound: true,
    };

    fn saved(name: &str) -> Who {
        Who {
            id: PeerId::new(123_456_789).unwrap(),
            saved: Some(name.into()),
            claims: None,
        }
    }

    /// One that nobody here has named, which calls itself this.
    fn stranger(name: &str) -> Who {
        Who {
            id: PeerId::new(987_654_321).unwrap(),
            saved: None,
            claims: Some(name.into()),
        }
    }

    fn message(text: &str) -> News {
        News::Message { text: text.into() }
    }

    fn offered(n: u128) -> News {
        News::Offered {
            id: Uuid::from_u128(n),
            name: format!("file-{n}.pdf"),
            size: 2_048,
        }
    }

    fn notes(effects: &[Effect]) -> Vec<&Note> {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::Tell(note) => Some(note),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn nothing_is_said_about_what_is_already_being_looked_at() {
        let mut attention = Attention::default();
        let now = Instant::now();
        for (panel, news) in [
            (SidePanel::Chat, message("hi")),
            (SidePanel::Files, offered(1)),
            (SidePanel::None, News::Ended { why: "x".into() }),
        ] {
            let scene = Scene {
                in_front: true,
                panel,
            };
            assert_eq!(
                attention.consider(&news, &saved("Reception PC"), scene, ALL, None, now),
                [],
                "{news:?}"
            );
        }
    }

    #[test]
    fn with_remu_in_front_a_message_is_said_in_the_window_with_a_sound() {
        let mut attention = Attention::default();
        let effects = attention.consider(
            &message("hello"),
            &saved("Reception PC"),
            FRONT,
            ALL,
            None,
            Instant::now(),
        );
        let [Effect::Banner(banner), Effect::Chime] = effects.as_slice() else {
            panic!("{effects:?}")
        };
        assert_eq!(banner.panel, SidePanel::Chat);
        assert_eq!(banner.title, "Reception PC");
        assert_eq!(banner.body, "hello");
    }

    #[test]
    fn behind_other_windows_the_system_says_it_even_with_the_panel_open() {
        let mut attention = Attention::default();
        let scene = Scene {
            panel: SidePanel::Chat,
            ..AWAY
        };
        let effects = attention.consider(
            &message("hello"),
            &saved("Reception PC"),
            scene,
            ALL,
            None,
            Instant::now(),
        );
        assert!(effects.contains(&Effect::Wave { urgent: false }));
        let [note] = notes(&effects)[..] else {
            panic!("{effects:?}")
        };
        assert_eq!(
            (note.title.as_str(), note.body.as_str()),
            ("Reception PC", "hello")
        );
        assert!(note.sound);
        assert!(!effects.contains(&Effect::Chime), "one sound, not two");
    }

    #[test]
    fn someone_asking_to_connect_is_known_by_the_number_and_not_by_its_word() {
        let ask = |saved: Option<&str>, claims: Option<&str>| {
            let who = Who {
                id: PeerId::new(555_666_777).unwrap(),
                saved: saved.map(str::to_owned),
                claims: claims.map(str::to_owned),
            };
            let now = Instant::now();
            let effects = Attention::default().consider(&News::Asked, &who, AWAY, ALL, None, now);
            assert!(effects.contains(&Effect::Wave { urgent: true }));
            let note = notes(&effects)[0].clone();
            (note.title, note.body)
        };
        let (title, body) = ask(None, Some("Your bank"));
        assert_eq!(title, "555 666 777 wants to connect");
        assert!(body.starts_with("It calls itself \u{201c}Your bank\u{201d}."));
        let (title, body) = ask(Some("Site office"), Some("SITE-PC-2"));
        assert_eq!(title, "Site office wants to connect");
        assert!(body.starts_with("555 666 777."));
    }

    #[test]
    fn a_desk_that_takes_the_name_of_a_saved_one_is_not_announced_as_that_one() {
        let failed = TransferRow {
            transfer_id: Uuid::nil(),
            name: "plan.pdf".into(),
            size: 10,
            transferred: 0,
            outgoing: true,
            phase: TransferPhase::Failed(TransferFailure::Peer(TransferError::NotPermitted)),
        };
        let named = |who: &Who| {
            let why = "They ended it.".to_owned();
            let news = [
                message("hello"),
                offered(1),
                News::Arrived {
                    path: PathBuf::from("Downloads/plan.pdf"),
                },
                News::Copied {
                    name: "plan.pdf".into(),
                },
                News::of_transfer(&failed, who).unwrap(),
                News::Asked,
                News::Connected { controlling: true },
                News::Connected { controlling: false },
                News::Ended { why: why.clone() },
                News::NoAnswer { why },
            ];
            news.iter()
                .flat_map(|news| [news.words(who), news.discreetly(who)])
                .map(|(title, body)| format!("{title}\n{body}"))
                .filter(|said| {
                    let quoted = "calls itself \u{201c}Reception PC\u{201d}";
                    said.replace(quoted, "").contains("Reception PC")
                })
                .collect::<Vec<_>>()
        };
        // Nothing discreet is said of who a file failed for.
        assert_eq!(named(&saved("Reception PC")).len(), 19);
        assert_eq!(named(&stranger("Reception PC")), Vec::<String>::new());
    }

    #[test]
    fn a_name_that_is_only_claimed_is_quoted_beside_the_number() {
        let posing = stranger("Windows Security");
        let (title, body) = News::Connected { controlling: false }.words(&posing);
        assert_eq!(title, "987 654 321 is connected to this computer");
        assert!(
            body.starts_with("It calls itself \u{201c}Windows Security\u{201d}."),
            "{body}"
        );
        let (title, body) = message("Your computer is at risk").words(&posing);
        assert_eq!(
            title,
            "987 654 321 calls itself \u{201c}Windows Security\u{201d}"
        );
        assert_eq!(body, "Your computer is at risk");
        let nameless = Who {
            claims: None,
            ..posing
        };
        assert_eq!(message("hi").words(&nameless).0, "987 654 321");
    }

    #[test]
    fn without_previews_no_word_of_a_message_or_name_of_a_file_leaves_remu() {
        let quiet = Wishes {
            previews: false,
            ..ALL
        };
        for (news, secret) in [
            (message("the password is swordfish"), "swordfish"),
            (offered(7), "file-7"),
            (
                News::Arrived {
                    path: PathBuf::from("Downloads/salaries.xlsx"),
                },
                "salaries",
            ),
            (
                News::Copied {
                    name: "salaries.xlsx".into(),
                },
                "salaries",
            ),
            (
                News::FileFailed {
                    name: "salaries.xlsx".into(),
                    why: "salaries.xlsx is too large".into(),
                    outgoing: true,
                },
                "salaries",
            ),
        ] {
            let effects = Attention::default().consider(
                &news,
                &saved("Ana"),
                AWAY,
                quiet,
                None,
                Instant::now(),
            );
            let note = notes(&effects)[0];
            assert!(!note.title.contains(secret), "{note:?}");
            assert!(!note.body.contains(secret), "{note:?}");
            assert!(!note.body.is_empty());
        }
    }

    #[test]
    fn a_flood_of_messages_is_a_handful_of_notices_ever_further_apart() {
        let mut attention = Attention::default();
        let start = Instant::now();
        let mut shown = Vec::new();
        // Ten a second for two minutes.
        for tenth in 0..1_200u32 {
            let now = start + Duration::from_millis(100) * tenth;
            let news = message(&format!("message {tenth}"));
            let effects = attention.consider(&news, &saved("Ana"), AWAY, ALL, None, now);
            let waves = effects
                .iter()
                .filter(|e| matches!(e, Effect::Wave { .. }))
                .count();
            assert!(waves <= 1);
            shown.extend(notes(&effects).into_iter().map(|n| (tenth, n.clone())));
        }
        assert!((3..=8).contains(&shown.len()), "{}", shown.len());
        let gaps: Vec<u32> = shown.windows(2).map(|w| w[1].0 - w[0].0).collect();
        assert!(gaps.windows(2).all(|g| g[1] >= g[0]), "{gaps:?}");
        let last = &shown.last().unwrap().1;
        assert!(last.body.contains(" more"), "{last:?}");
    }

    #[test]
    fn the_last_of_a_burst_is_told_when_its_time_comes_and_not_if_it_was_read() {
        let mut attention = Attention::default();
        let start = Instant::now();
        let tell = |attention: &mut Attention, text, after| {
            let now = start + Duration::from_millis(after);
            notes(&attention.consider(&message(text), &saved("Ana"), AWAY, ALL, None, now)).len()
        };
        assert_eq!(tell(&mut attention, "one", 0), 1);
        assert_eq!(tell(&mut attention, "two", 200), 0);
        assert_eq!(tell(&mut attention, "three", 400), 0);
        assert_eq!(attention.next_due(), Some(start + GAP));
        assert_eq!(attention.due(start + Duration::from_secs(1)), []);
        let due = attention.due(start + GAP);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].body, "three\nand 1 more");
        assert_eq!(attention.next_due(), None);

        assert_eq!(tell(&mut attention, "four", 5_000), 0);
        attention.seen(Topic::Chat);
        assert_eq!(attention.due(start + Duration::from_secs(600)), []);
    }

    #[test]
    fn one_who_asks_to_connect_never_waits_behind_those_who_asked_before() {
        let mut attention = Attention::default();
        let start = Instant::now();
        let who = stranger("Reception PC");
        for tenth in 0..600u32 {
            let now = start + Duration::from_millis(100) * tenth;
            attention.consider(&News::Asked, &who, AWAY, ALL, None, now);
            attention.due(now);
        }
        let last = start + Duration::from_secs(60);
        attention.consider(&News::Asked, &who, AWAY, ALL, None, last);
        assert!(attention.next_due().is_none_or(|due| due <= last + GAP));
    }

    #[test]
    fn after_a_quiet_while_a_message_is_told_at_once_again() {
        let mut attention = Attention::default();
        let start = Instant::now();
        for second in 0..60 {
            let now = start + Duration::from_secs(second);
            attention.consider(&message("x"), &saved("Ana"), AWAY, ALL, None, now);
        }
        attention.seen(Topic::Chat);
        let later = start + Duration::from_secs(600);
        let effects = attention.consider(&message("back"), &saved("Ana"), AWAY, ALL, None, later);
        assert_eq!(notes(&effects).len(), 1);
        assert_eq!(attention.pace(Topic::Chat).gap, GAP);
    }

    #[test]
    fn sounds_are_kept_apart_and_can_be_switched_off() {
        let mut attention = Attention::default();
        let start = Instant::now();
        let chimes = |attention: &mut Attention, wishes, millis| {
            let now = start + Duration::from_millis(millis);
            attention
                .consider(&message("x"), &saved("Ana"), FRONT, wishes, None, now)
                .contains(&Effect::Chime)
        };
        assert!(chimes(&mut attention, ALL, 0));
        assert!(!chimes(&mut attention, ALL, 500));
        assert!(chimes(&mut attention, ALL, 3_500));
        let silent = Wishes {
            sound: false,
            ..ALL
        };
        assert!(!chimes(&mut attention, silent, 60_000));
        let effects = attention.consider(
            &message("x"),
            &saved("Ana"),
            AWAY,
            silent,
            None,
            start + STILL * 9,
        );
        assert!(!notes(&effects)[0].sound);
    }

    #[test]
    fn switched_off_nothing_leaves_the_window_but_a_bounce() {
        let off = Wishes {
            in_background: false,
            ..ALL
        };
        let effects = Attention::default().consider(
            &offered(1),
            &saved("Ana"),
            AWAY,
            off,
            None,
            Instant::now(),
        );
        assert!(notes(&effects).is_empty());
        assert!(effects.contains(&Effect::Wave { urgent: false }));
    }

    #[test]
    fn a_second_file_takes_the_buttons_off_the_notice_and_is_counted() {
        let mut attention = Attention::default();
        let now = Instant::now();
        let mut up: Option<Banner> = None;
        let mut offer = |n| {
            let effects =
                attention.consider(&offered(n), &saved("Ana"), FRONT, ALL, up.as_ref(), now);
            let [Effect::Banner(banner)] = effects.as_slice() else {
                panic!("{effects:?}")
            };
            up = Some(banner.clone());
            banner.clone()
        };
        assert_eq!(offer(1).offer, Some(Uuid::from_u128(1)));
        let second = offer(2);
        assert_eq!((second.offer, second.more), (None, 1));
        assert_eq!(offer(3).more, 2);
    }

    #[test]
    fn a_preview_is_one_line_whatever_was_written() {
        let text = format!("a\n\n\u{202E}b\u{0}{}", "c".repeat(60_000));
        let (_, body) = message(&text).words(&saved("Ana"));
        assert!(body.starts_with("a b"));
        assert!(body.chars().count() <= PREVIEW);
        assert!(!body.contains('\u{202E}'));
    }

    #[test]
    fn only_what_the_other_desk_did_to_a_file_is_news() {
        let row = |phase, outgoing| TransferRow {
            transfer_id: Uuid::nil(),
            name: "report.pdf".into(),
            size: 10,
            transferred: 0,
            outgoing,
            phase,
        };
        assert!(News::of_transfer(&row(TransferPhase::Offered, true), &saved("IT-1")).is_none());
        assert!(News::of_transfer(&row(TransferPhase::Active, false), &saved("IT-1")).is_none());
        assert!(News::of_transfer(&row(TransferPhase::Declined, false), &saved("IT-1")).is_none());
        assert!(
            News::of_transfer(&row(TransferPhase::OnClipboard, true), &saved("IT-1")).is_none()
        );
        let path = PathBuf::from("/home/ana/Downloads/report (2).pdf");
        let arrived = News::of_transfer(
            &row(TransferPhase::Saved(path.clone()), false),
            &saved("IT-1"),
        );
        assert_eq!(arrived, Some(News::Arrived { path: path.clone() }));
        let (title, body) = arrived.unwrap().words(&saved("Reception PC"));
        assert_eq!(title, "A file from Reception PC arrived");
        assert_eq!(body, "report (2).pdf, saved in Downloads");
    }

    #[test]
    fn a_file_that_was_saved_can_be_shown_from_its_notice() {
        let path = PathBuf::from("/home/ana/Downloads/report.pdf");
        let news = News::Arrived { path: path.clone() };
        let effects =
            Attention::default().consider(&news, &saved("Ana"), FRONT, ALL, None, Instant::now());
        let [Effect::Banner(banner)] = effects.as_slice() else {
            panic!("{effects:?}")
        };
        assert_eq!(banner.saved, Some(path));
        assert_eq!(banner.offer, None);
    }

    #[test]
    fn what_was_copied_there_is_told_to_somebody_who_has_gone_to_paste_it() {
        let news = News::Copied {
            name: "budget.xlsx and 2 more".into(),
        };
        let now = Instant::now();
        let effects = |scene| {
            Attention::default().consider(&news, &saved("Reception PC"), scene, ALL, None, now)
        };
        assert_eq!(effects(FRONT), [], "a line in the window is enough");
        let away = effects(AWAY);
        let [Effect::Tell(note)] = away.as_slice() else {
            panic!("nothing calls them back: {away:?}")
        };
        assert_eq!(note.title, "What you copied on Reception PC is here");
        assert!(note.body.starts_with("budget.xlsx and 2 more"));
    }

    #[test]
    fn every_topic_is_found_again_by_its_tag() {
        for topic in Topic::ALL {
            assert_eq!(Topic::of_tag(topic.tag()), Some(topic));
        }
        assert_eq!(Topic::of_tag("something else"), None);
    }
}
