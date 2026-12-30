//! The application shell: panels, the action loop, and persistence.
//!
//! Views are pure — they read [`AppState`] and push [`Action`]s. This module is
//! the only place that mutates state, writes to disk or talks to the OS, which
//! is what keeps the views testable without a GPU or a network.
//!
//! One frame is: draw the chrome, draw the route, drain the actions, apply
//! them. Actions are applied *after* drawing so a view never observes a
//! half-applied frame.

mod updating;

use std::path::Path;
use std::sync::PoisonError;
use std::time::{Duration, Instant};

use eframe::egui;

use crate::attention::{News, Topic};
use crate::autostart;
use crate::clock;
use crate::device_name;
use crate::instance::Instance;
use crate::mac_setup::{self, AppLocation, ChainStep, Permission};
use crate::notices::Notices;
use crate::runtime::{now_ms, Command, EndedBy, Runtime, SessionEnd, Update, Withdrawn};
use crate::special_keys;
use crate::state::{
    input_blocked_text, transfer_toast, Action, AppState, CallingUi, DeskForm, DeskIdUi, Edit,
    IdStanding, LinkStatus, RefusedField, RefusedUi, Route, SessionUi, SidePanel, ToastKind,
    TransferPhase,
};
use crate::store::Store;
use crate::theme::{self, Palette};
use crate::updates::{Setup, Updater};
use crate::views;
use remu_proto::name::{one_line, MAX_NAME_CHARS};
use remu_proto::{claimed_name, IdStatus, InputEvent, Migration, PeerId, Settings};
use zeroize::Zeroize;

/// The icon the window, the taskbar and the macOS Dock show while Remu runs.
///
/// Giving eframe none is not the same as keeping the platform's own: it
/// substitutes egui's logo, and pushes it over the icon in the `.exe`'s
/// resources and in `Remu.app` for as long as the app is open. This is the
/// same mark the Linux desktop entry ships, at 256 pixels, which is as large as
/// any of those surfaces draws it.
///
/// A decoding failure is logged and answered with `None` — eframe's logo is a
/// worse icon, not a reason to refuse to start.
pub fn window_icon() -> Option<egui::IconData> {
    match eframe::icon_data::from_png_bytes(include_bytes!("../../../docs/media/mark.png")) {
        Ok(icon) => Some(icon),
        Err(err) => {
            tracing::error!(%err, "the embedded window icon did not decode; eframe will use its own");
            None
        }
    }
}

const TOAST: Duration = Duration::from_secs(4);
/// An error is read twice, and often copied down.
const ERROR_TOAST: Duration = Duration::from_secs(8);

/// How often permissions are re-read while one is missing. Both reads are
/// cheap and never prompt, and two seconds is quick enough that Accessibility
/// turns green while the user is still looking at the switch they flipped.
const PERMISSION_RECHECK: Duration = Duration::from_secs(2);

pub struct DeskApp {
    state: AppState,
    store: Store,
    /// Monotonic source for toast ids.
    next_toast: u64,
    /// The palette the context was last styled with, so the (expensive) style
    /// rebuild only happens when the theme actually changes rather than on
    /// every frame.
    styled_with: Palette,
    /// Relay, WebRTC and the media loops.
    engine: Runtime,
    /// Looks for newer versions and fetches them.
    updater: Updater,
    /// Whether the window had focus last frame. Permissions are re-read when
    /// it comes back, because that is when someone returns from granting one
    /// in the system settings.
    focused: bool,
    /// What the engine was last told by [`Self::follow_clipboard_focus`].
    clipboard_focus: bool,
    /// When permissions were last read, for the re-check while one is missing.
    permissions_read_at: Instant,
    /// When the first frame was drawn, which the launch chain waits on so the
    /// card is on screen before System Settings comes up in front of it.
    first_frame_at: Option<Instant>,
    /// Held so that no second copy runs beside this one.
    _instance: Option<Instance>,
    /// The window was made fullscreen from the session toolbar, so it goes
    /// back when the session does. One the user filled the screen with
    /// themselves is left alone.
    fullscreen_for_session: bool,
    /// Says what happens to somebody who is not looking.
    notices: Notices,
    /// The desk this user has just let in, so that they are not told of it.
    let_in: Option<PeerId>,
    /// Where the window was when it was last on a screen.
    window_at: Option<egui::Rect>,
}

impl DeskApp {
    pub fn new(cc: &eframe::CreationContext<'_>, mut instance: Option<Instance>) -> Self {
        crate::fonts::install(&cc.egui_ctx);

        let store = Store::load();
        let system_dark = cc
            .egui_ctx
            .system_theme()
            .is_none_or(|t| t == egui::Theme::Dark);
        let palette = Palette::for_theme(store.settings().theme, system_dark);
        theme::apply(&cc.egui_ctx, palette);

        let identity = store.identity();
        let state = AppState {
            desk_id: DeskIdUi {
                key: identity.status.clone(),
                fingerprint: identity.public().map(|key| key.fingerprint()),
                ..DeskIdUi::default()
            },
            palette,
            settings: store.settings().clone(),
            saved: store.settings().clone(),
            computer_name: device_name::of_this_computer(),
            utc_offset: clock::utc_offset(),
            history: store.history().to_vec(),
            secret_backend_is_keychain: matches!(
                store.secret_backend(),
                crate::store::SecretBackend::Keychain
            ),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            platform: std::env::consts::OS.to_owned(),
            link: LinkStatus::Offline,
            local_input_unseen: remu_input::watch::unsupported(),
            mac_setup: mac_setup::MacSetup {
                location: std::env::current_exe()
                    .map(|exe| mac_setup::locate(&exe))
                    .unwrap_or_default(),
                ..mac_setup::MacSetup::default()
            },
            ..AppState::default()
        };

        // The engine runs off the UI thread and wakes it when something
        // arrives, so the app repaints on events rather than spinning.
        let ctx = cc.egui_ctx.clone();
        let settings = device_name::named(store.settings().clone(), state.computer_name.as_deref());
        let engine = Runtime::start(settings, identity.secret, move || ctx.request_repaint());

        let ctx = cc.egui_ctx.clone();
        let updater = Updater::start(
            Setup::here(&state.mac_setup.location),
            store.settings().check_for_updates,
            move || ctx.request_repaint(),
        );

        if let Some(instance) = instance.as_mut() {
            let ctx = cc.egui_ctx.clone();
            instance.on_quit(move || ctx.send_viewport_cmd(egui::ViewportCommand::Close));
            let ctx = cc.egui_ctx.clone();
            instance.on_second_start(move || {
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            });
        }

        let ctx = cc.egui_ctx.clone();
        let notices = Notices::start(move || ctx.request_repaint());

        let mut app = Self {
            _instance: instance,
            state,
            store,
            next_toast: 1,
            styled_with: palette,
            engine,
            updater,
            focused: true,
            clipboard_focus: false,
            permissions_read_at: Instant::now(),
            first_frame_at: None,
            fullscreen_for_session: false,
            notices,
            let_in: None,
            window_at: None,
        };
        // Read once up front. Neither probe prompts, and without this the
        // setup card could not know whether to show on the first frame.
        app.refresh_permissions();
        app.refresh_autostart();
        app.settle_update();
        for migration in app.store.migrations().to_vec() {
            match migration {
                // Longer than an ordinary toast: it is read once, on a launch
                // where the user was not expecting anything to have changed.
                Migration::RelayDefaultMovedToPublic => app.toast_lasting(
                    std::time::Duration::from_secs(15),
                    ToastKind::Info,
                    "Remu now connects through the public server remu.guardyn.dev. \
                     Your server address was the old built-in ws://localhost:8765; \
                     change it in Settings, under Network, if you run your own.",
                ),
            }
        }
        app
    }

    /// Applies everything the engine has reported since the last frame.
    fn drain_engine(&mut self, ctx: &egui::Context) {
        let updates: Vec<Update> = self.engine.drain().collect();
        for update in updates {
            match update {
                Update::Link(link) => self.state.link = link,
                Update::MyId(id) => {
                    if self.state.my_id.is_some_and(|before| before != id) {
                        self.state.id_seen = false;
                    }
                    self.state.my_id = Some(id);
                }
                Update::IdStanding {
                    relay,
                    id,
                    status,
                    previous,
                    remember,
                } => self.on_id_standing(relay, id, status, previous, remember),
                Update::IdInUseElsewhere => {
                    self.state.desk_id.standing = IdStanding::InUseElsewhere;
                }
                Update::PasswordDesks(desks) => {
                    // The draft too, or the next Save would put the old list
                    // back.
                    self.state.settings.password_desks = desks.clone();
                    if let Err(err) = self.store.remember_password_desks(desks) {
                        tracing::warn!(%err, "could not save which desks have signed in");
                    }
                    self.state.saved = self.store.settings().clone();
                }
                Update::Incoming {
                    from,
                    alias,
                    session_id,
                    authenticated,
                    hears_sound,
                } => {
                    // A question nobody can see goes unanswered.
                    if ctx.input(|i| i.viewport().minimized == Some(true)) {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                    }
                    let claims = alias.as_deref().and_then(claimed_name);
                    let news = News::Asked {
                        by: from,
                        saved: self.state.name_of(from).map(str::to_owned),
                        claims: claims.clone(),
                    };
                    self.happened(ctx, &news);
                    self.state.incoming = Some(crate::state::IncomingRequest {
                        from,
                        from_alias: claims,
                        session_id,
                        // The dialog warns when the caller did not prove the
                        // password, so invert: "needs" means "did not present".
                        needs_password: !authenticated,
                        hears_sound,
                    });
                }
                Update::IncomingWithdrawn(why) => {
                    self.state.incoming = None;
                    self.request_is_over(ctx);
                    let text = match why {
                        Withdrawn::HungUp => "The caller hung up",
                        Withdrawn::NoAnswer => "A connection request was not answered in time",
                        Withdrawn::SignedInOver => {
                            "The request was turned away: another desk signed in with the password"
                        }
                    };
                    self.toast(ToastKind::Info, text);
                }
                Update::SessionStarted {
                    remote,
                    alias,
                    controller,
                } => {
                    let mut session = SessionUi::new(remote, controller);
                    session.claims = alias.as_deref().and_then(claimed_name);
                    // The host's card describes its own settings; a controller
                    // starts from the protocol default until the host says.
                    if !controller {
                        session.permissions = self.state.saved.host_permissions();
                    }
                    self.state.begin_session(session);
                }
                Update::SessionEnded(end) => {
                    self.tell_of_the_end(ctx, &end);
                    self.state.end_session(&end, Instant::now());
                }
                Update::Reconnect(state) => {
                    if let Some(ended) = self.state.ended.as_mut() {
                        ended.reconnect = Some(state);
                    }
                }
                // The pixels are in the frame slot, taken once per frame below,
                // so this only has to exist to wake the UI.
                Update::FrameReady { .. } => {}
                Update::HostOs(os) => {
                    if let Some(session) = self.state.session.as_mut() {
                        session.host_os = Some(os);
                    }
                }
                Update::RemoteName(name) => {
                    if let Some(session) = self.state.session.as_mut() {
                        session.claims = Some(name);
                    }
                    self.remember_remote_name();
                }
                Update::Permissions(permissions) => {
                    if let Some(session) = self.state.session.as_mut() {
                        session.permissions = permissions;
                    }
                }
                Update::InputHeld(person) => {
                    if let Some(session) = self.state.session.as_mut() {
                        session.held_by_person =
                            *person.lock().unwrap_or_else(PoisonError::into_inner);
                    }
                }
                Update::Sound(sound) => {
                    if let Some(session) = self.state.session.as_mut() {
                        session.sound = sound;
                    }
                }
                Update::InputBlocked(why) => {
                    if let Some(session) = self.state.session.as_mut() {
                        session.input_blocked = why;
                        let remote = session.remote_label();
                        if let Some(text) = why.map(|why| input_blocked_text(why, &remote)) {
                            self.toast_lasting(Duration::from_secs(12), ToastKind::Error, text);
                        }
                    }
                }
                Update::Clipboard(note) => {
                    if let Some(session) = self.state.session.as_mut() {
                        let waiting = session.clipboard.apply(note);
                        let remote = session.remote_label();
                        if let Some(waiting) = waiting {
                            let size = crate::widgets::format_bytes(waiting.size);
                            let what = waiting.words();
                            self.toast_lasting(
                                Duration::from_secs(12),
                                ToastKind::Info,
                                format!("You copied {what} ({size}) on {remote}"),
                            );
                            self.offer_on_toast("Bring here", Action::FetchClipboard);
                        }
                    }
                }
                Update::Displays { displays, active } => {
                    if let Some(session) = self.state.session.as_mut() {
                        session.apply_display_list(displays, active);
                    }
                }
                Update::DisplaySwitchFailed { source_id, reason } => {
                    if let Some(session) = self.state.session.as_mut() {
                        session.fail_pending_switch(&source_id);
                    }
                    self.toast(
                        ToastKind::Error,
                        format!("Could not switch displays: {reason}"),
                    );
                }
                Update::Chat { text, .. } => {
                    if let Some(session) = self.state.session.as_mut() {
                        let news = News::Message { text: text.clone() };
                        session.say(crate::state::ChatLine {
                            mine: false,
                            text,
                            at: now_ms(),
                        });
                        if session.panel != SidePanel::Chat {
                            session.unread += 1;
                        }
                        self.happened(ctx, &news);
                    }
                }
                Update::Stats(stats) => {
                    if let Some(session) = self.state.session.as_mut() {
                        session.stats = Some(stats);
                    }
                }
                Update::Transfer(row) => {
                    let Some(session) = self.state.session.as_mut() else {
                        continue;
                    };
                    let Some(new) = session.apply_transfer(row.clone()) else {
                        continue;
                    };
                    // The rows say it all when the panel is open. The desk
                    // being controlled has nothing else to show, so an offer
                    // opens it there; over the other desk's picture a notice
                    // is enough, and leaves the picture its size.
                    let panel_open = session.panel == SidePanel::Files;
                    let offered = row.phase == TransferPhase::Offered;
                    if offered && !session.role_is_controller && session.panel == SidePanel::None {
                        session.panel = SidePanel::Files;
                    }
                    let controlling = session.role_is_controller;
                    let remote = session.remote_label();
                    let text = transfer_toast(&row, new, &remote);
                    match News::of_transfer(&row, &remote) {
                        // Whoever controls copied it there a moment ago, and
                        // may have gone to where they want it. The person at
                        // the other end of a paste asked for nothing.
                        Some(news @ News::Copied { .. }) if controlling => {
                            self.happened(ctx, &news);
                        }
                        Some(News::Copied { .. }) | None => {}
                        Some(news) => {
                            if !offered && !panel_open {
                                session.unseen_files += 1;
                            }
                            self.happened(ctx, &news);
                            continue;
                        }
                    }
                    // Whatever became of an offer, there is nothing left to
                    // answer.
                    let answered = |b: &crate::attention::Banner| b.offer == Some(row.transfer_id);
                    if self.state.banners.iter().any(answered) {
                        self.notices.looked_at(&mut self.state, Topic::Files);
                    }
                    if let Some((kind, text)) = text.filter(|_| !panel_open) {
                        self.toast(kind, text);
                    }
                }
                Update::ChannelsOpen => {
                    if let Some(session) = self.state.session.as_mut() {
                        let remote = session.remote;
                        let controlling = session.role_is_controller;
                        if session.role_is_controller {
                            // They have done their work. The engine keeps its
                            // own copy of the password, for as long as a lost
                            // session may need it.
                            self.state.connect_password.zeroize();
                            self.state.connect_id.clear();
                        }
                        self.state.open_session(Instant::now());
                        // Whoever has just pressed Accept knows.
                        if self.let_in.take() != Some(remote) {
                            self.happened(ctx, &News::Connected { controlling });
                        }
                        // Here and not at the first launch: this is where there
                        // begins to be something to be told of.
                        if self.notices.ask_once(&self.state) {
                            self.keep_now(|s| s.notifications_asked = true);
                        }
                        // Only a connection that actually happened is worth
                        // remembering, which is why this is here and not where
                        // the call was placed.
                        if let Err(err) = self.store.touch_contact(remote, now_ms()) {
                            tracing::warn!(%err, "could not remember this desk");
                        }
                        self.remember_remote_name();
                    }
                }
                Update::DownloadDirPicked(path) => match path.to_str() {
                    // Into the draft, like any other edit on the Settings page.
                    Some(text) => {
                        self.state.settings.download_dir = text.to_owned();
                    }
                    None => self.toast(
                        ToastKind::Error,
                        "That folder's name cannot be stored in the settings file; choose another",
                    ),
                },
                Update::Toast { error, text } => {
                    // The engine knows the other desk by its number only.
                    let text = match self.state.session.as_ref() {
                        Some(s) => text.replace(&s.remote.grouped(), &s.remote_label()),
                        None => text,
                    };
                    let kind = if error {
                        ToastKind::Error
                    } else {
                        ToastKind::Ok
                    };
                    self.toast(kind, text);
                }
                Update::ControlAsked => self.answer_knock(),
                Update::ScreenRecordingRefused => {
                    // Words alone are what left people stuck: bring back the
                    // card with the button, even if "Not now" hid it.
                    self.refresh_permissions();
                    self.state.bring_back_mac_setup();
                    self.toast_lasting(
                        Duration::from_secs(10),
                        ToastKind::Error,
                        "Someone tried to connect, but this Mac can't share its screen yet. \
                         Click Allow screen recording.",
                    );
                }
            }
        }
    }

    /// Keeps what the other desk calls itself with its entry in the lists.
    fn remember_remote_name(&mut self) {
        let named = self.state.session.as_ref().filter(|s| s.channels_open);
        if let Some((remote, name)) = named.and_then(|s| Some((s.remote, s.claims.as_deref()?))) {
            if let Err(err) = self.store.remember_announced_name(remote, name) {
                tracing::warn!(%err, "could not save what a desk calls itself");
            }
        }
        self.state.history = self.store.history().to_vec();
    }

    /// Changes a setting where it stands, in force at once, and leaves whatever
    /// else the Settings page holds unsaved as it is. None of those is a
    /// secret.
    fn keep_now(&mut self, change: impl Fn(&mut Settings)) {
        change(&mut self.state.settings);
        if let Err(err) = self.store.update_plain_settings(&change) {
            self.toast(ToastKind::Error, format!("Could not save: {err}"));
        }
        self.state.saved = self.store.settings().clone();
    }

    /// Settings as the engine is given them.
    fn for_engine(&self, settings: &Settings) -> Box<Settings> {
        let computer = self.state.computer_name.as_deref();
        Box::new(device_name::named(settings.clone(), computer))
    }

    /// Takes the name typed on Home, leaving whatever else Settings holds
    /// unsaved as it is.
    fn save_my_name(&mut self) {
        let Some(draft) = self.state.name_draft.take() else {
            return;
        };
        let typed = one_line(&draft, MAX_NAME_CHARS);
        // The computer's own name is not a choice of another one.
        let own = self.state.computer_name.as_deref() == Some(typed.as_str());
        let alias = if own { String::new() } else { typed };
        if alias == self.state.saved.alias {
            return;
        }
        let kept = self
            .store
            .update_plain_settings(|s| s.alias.clone_from(&alias));
        if let Err(err) = kept {
            self.toast(ToastKind::Error, format!("Could not save: {err}"));
            return;
        }
        self.state.settings.alias = alias;
        self.state.saved = self.store.settings().clone();
        let settings = self.for_engine(&self.state.saved);
        self.engine.send(Command::ApplySettings(settings));
    }

    /// Whether somebody is looking at Remu.
    fn in_front(ctx: &egui::Context) -> bool {
        ctx.input(|i| i.focused && i.viewport().minimized != Some(true))
    }

    /// Says what happened, wherever it will be seen.
    fn happened(&mut self, ctx: &egui::Context, news: &News) {
        let who = self
            .state
            .session
            .as_ref()
            .map_or_else(String::new, SessionUi::remote_label);
        self.happened_with(ctx, news, &who);
    }

    fn happened_with(&mut self, ctx: &egui::Context, news: &News, who: &str) {
        let in_front = Self::in_front(ctx);
        let wave = self
            .notices
            .happened(&mut self.state, news, who, in_front, Instant::now());
        if let Some(wave) = wave {
            // Not taking the keyboard from whatever they are doing.
            let kind = if wave.urgent {
                egui::UserAttentionType::Critical
            } else {
                egui::UserAttentionType::Informational
            };
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(kind));
        }
    }

    /// Nobody is asking any more, so nothing calls for an answer.
    fn request_is_over(&mut self, ctx: &egui::Context) {
        self.notices.looked_at(&mut self.state, Topic::Request);
        ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
            egui::UserAttentionType::Reset,
        ));
    }

    /// The news in the end of a session or of a call for one, unless this user
    /// ended it or it is one more try at the same thing.
    fn tell_of_the_end(&mut self, ctx: &egui::Context, end: &SessionEnd) {
        let trying_again = self.state.ended.is_some();
        if end.by == EndedBy::You || trying_again {
            return;
        }
        let who = match self.state.session.as_ref() {
            Some(session) => session.remote_label(),
            None => self
                .state
                .called(end.remote)
                .map_or_else(|| end.remote.grouped(), str::to_owned),
        };
        let why = match (end.by, end.why.trim()) {
            (EndedBy::Them, "") => "They ended it.",
            (_, "") => "The connection was lost.",
            (_, why) => why,
        }
        .to_owned();
        let news = if end.never_opened {
            News::NoAnswer { why }
        } else {
            News::Ended { why }
        };
        self.happened_with(ctx, &news, &who);
    }

    /// Brings Remu forward, at what a notice was about.
    fn open_notice(&mut self, ctx: &egui::Context, topic: Topic) {
        let root = egui::ViewportId::ROOT;
        ctx.send_viewport_cmd_to(root, egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd_to(root, egui::ViewportCommand::Focus);
        if let Some(panel) = topic.panel() {
            self.show_panel(panel);
        }
        self.state.popup = None;
    }

    fn show_panel(&mut self, panel: SidePanel) {
        if let Some(session) = self.state.session.as_mut() {
            session.panel = panel;
            match panel {
                SidePanel::Chat => session.unread = 0,
                SidePanel::Files => session.unseen_files = 0,
                SidePanel::None => return,
            }
            let topic = if panel == SidePanel::Chat {
                Topic::Chat
            } else {
                Topic::Files
            };
            self.notices.looked_at(&mut self.state, topic);
        }
    }

    /// Keeps the notices going, whether or not the window is showing.
    fn attend(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        let in_front = Self::in_front(ctx);
        if let Some(topic) = self.notices.poll(&mut self.state, in_front, now) {
            self.open_notice(ctx, topic);
        }
        let (minimized, at) = ctx.input(|i| {
            (
                i.viewport().minimized == Some(true),
                i.viewport().outer_rect,
            )
        });
        if !minimized {
            self.window_at = at.or(self.window_at);
        }
        if let Some(action) = self.popup_window(ctx) {
            match action {
                Action::OpenNotice(topic) => self.open_notice(ctx, topic),
                _ => self.state.popup = None,
            }
        }
        if let Some(next) = self.notices.next(&self.state) {
            // Never in the past: a notice that waits for somebody to come has
            // nothing to be drawn for meanwhile.
            let wait = next.saturating_duration_since(now);
            ctx.request_repaint_after(wait.max(Duration::from_millis(100)));
        }
    }

    /// The small window for a notice the system will not show. It comes up over
    /// other windows without taking the keyboard from them.
    fn popup_window(&self, ctx: &egui::Context) -> Option<Action> {
        let popup = self.state.popup.as_ref()?;
        let size = views::popup::SIZE;
        let builder = egui::ViewportBuilder::default()
            .with_title("Remu")
            .with_app_id("dev.remu.desk")
            .with_inner_size(size)
            .with_min_inner_size(size)
            .with_position(views::popup::place(self.window_at))
            .with_decorations(false)
            .with_resizable(false)
            .with_taskbar(false)
            .with_active(false)
            .with_window_type(egui::X11WindowType::Notification)
            .with_always_on_top();
        let id = egui::ViewportId::from_hash_of("remu-popup");
        let mut out = Vec::new();
        ctx.show_viewport_immediate(id, builder, |ui, _class| {
            views::popup::show(ui, &self.state.palette, popup, &mut out);
        });
        out.pop()
    }

    fn on_id_standing(
        &mut self,
        relay: String,
        id: PeerId,
        status: Option<IdStatus>,
        previous: Option<PeerId>,
        remember: bool,
    ) {
        let standing = DeskIdUi::standing_of(status, previous);
        self.state.desk_id.standing = standing;
        // Home says it for as long as it takes; anywhere else it is said once.
        if let (IdStanding::Moved { from }, true) = (standing, self.state.route != Route::Home) {
            self.toast_lasting(
                Duration::from_secs(15),
                ToastKind::Info,
                format!(
                    "This desk has a new ID, {}. Its previous one, {}, could not be kept. People \
                     who saved the old number need the new one.",
                    id.grouped(),
                    from.grouped()
                ),
            );
        }
        if remember {
            self.state.settings.desk_ids.insert(relay.clone(), id);
            if let Err(err) = self.store.remember_desk_id(&relay, id) {
                tracing::warn!(%err, "could not save this desk's ID");
            }
            self.state.saved = self.store.settings().clone();
        }
    }

    /// Uploads a decoded frame as the session's texture.
    ///
    /// The texture is replaced in place rather than allocated per frame: at 60
    /// fps a fresh handle each time churns GPU memory and makes egui's texture
    /// table grow without bound.
    fn present_frame(&mut self, ctx: &egui::Context, width: u32, height: u32, rgba: Vec<u8>) {
        let Some(session) = self.state.session.as_mut() else {
            return;
        };
        let expected = width as usize * height as usize * 4;
        if rgba.len() != expected {
            tracing::debug!(got = rgba.len(), expected, "malformed frame; dropping");
            return;
        }
        let image =
            egui::ColorImage::from_rgba_unmultiplied([width as usize, height as usize], &rgba);
        session.picture_arrived();
        match session.frame.as_mut() {
            Some((handle, dims)) if *dims == [width, height] => {
                handle.set(image, egui::TextureOptions::LINEAR);
            }
            _ => {
                let handle = ctx.load_texture("remote-screen", image, egui::TextureOptions::LINEAR);
                session.frame = Some((handle, [width, height]));
            }
        }
    }

    fn toast(&mut self, kind: ToastKind, text: impl Into<String>) {
        let lasting = if kind == ToastKind::Error {
            ERROR_TOAST
        } else {
            TOAST
        };
        self.toast_lasting(lasting, kind, text);
    }

    /// A toast that offers to take back what it reports.
    fn toast_undo(&mut self, text: impl Into<String>, undo: Action) {
        self.toast_lasting(ERROR_TOAST, ToastKind::Ok, text);
        self.offer_on_toast("Undo", undo);
    }

    /// Puts a button on the toast just made.
    fn offer_on_toast(&mut self, label: &'static str, action: Action) {
        if let Some(toast) = self.state.toasts.last_mut() {
            toast.expires_at = toast.expires_at.max(Instant::now() + ERROR_TOAST);
            toast.action = Some((label, Box::new(action)));
        }
    }

    /// Tells the engine when the other desk's window takes or loses the
    /// keyboard: what was copied meanwhile has to be there before it is pasted.
    fn follow_clipboard_focus(&mut self, focused: bool) {
        let on = focused
            && self
                .state
                .session
                .as_ref()
                .is_some_and(|s| s.role_is_controller && !s.view_only);
        if on != self.clipboard_focus {
            self.clipboard_focus = on;
            self.engine.send(Command::ClipboardFocus(on));
        }
    }

    fn toast_lasting(
        &mut self,
        lasting: std::time::Duration,
        kind: ToastKind,
        text: impl Into<String>,
    ) {
        let id = self.next_toast;
        self.next_toast += 1;
        self.state.toasts.push(crate::state::Toast {
            id,
            kind,
            text: text.into(),
            expires_at: Instant::now() + lasting,
            action: None,
        });
    }

    /// Recomputes the palette from the current settings and restyles only if it
    /// changed.
    ///
    /// Called after every settings edit, not only on save: picking "Light" in
    /// Settings has to repaint immediately, or the control looks broken. An
    /// earlier build set the setting but never refreshed the palette, so the
    /// radio moved and nothing else did.
    fn sync_palette(&mut self, ctx: &egui::Context) {
        let system_dark = ctx.system_theme().is_none_or(|t| t == egui::Theme::Dark);
        let wanted = Palette::for_theme(self.state.settings.theme, system_dark);
        self.state.palette = wanted;
        if wanted != self.styled_with {
            theme::apply(ctx, wanted);
            self.styled_with = wanted;
        }
    }

    fn apply(&mut self, ctx: &egui::Context, frame: &eframe::Frame, action: Action) {
        match action {
            Action::SetAutostart(on) => {
                let done = autostart::set(&self.state.mac_setup.location, on);
                // Read back rather than assumed, so the box shows what the
                // system now has.
                self.refresh_autostart();
                match done {
                    Ok(()) if on => self.toast(
                        ToastKind::Ok,
                        "Remu will start when you sign in to this computer",
                    ),
                    Ok(()) => self.toast(ToastKind::Ok, "Remu will not start by itself"),
                    Err(why) => self.toast(ToastKind::Error, why),
                }
            }
            Action::Update(ask) => self.ask_update(ctx, ask),
            Action::Reconnect => self.engine.send(Command::Reconnect),
            Action::StopReconnecting => self.engine.send(Command::StopReconnecting),
            Action::Navigate(route) => {
                if route != Route::Session
                    && self.state.session.is_none()
                    && self.state.ended.take().is_some()
                {
                    self.engine.send(Command::ForgetSession);
                }
                if route != Route::Desks {
                    self.state.desk_form = None;
                }
                if route != Route::Home {
                    // As leaving the field does.
                    self.save_my_name();
                }
                if route == Route::Settings {
                    self.refresh_autostart();
                }
                // Leaving a live session by navigating would strand it; the
                // session route is only left via End. A call that still rings
                // is not one yet, and stays on Home.
                if self.state.route != Route::Session || self.state.session.is_none() {
                    self.state.route = route;
                }
            }
            Action::Edit(edit) => {
                let touches_theme = matches!(&edit, Edit::Settings(_));
                self.state.apply_edit(edit);
                if touches_theme {
                    self.sync_palette(ctx);
                }
            }
            Action::SaveSettings => {
                let next = self.state.settings.clone();
                match self.store.update_settings(|s| *s = next) {
                    // The page shows it: the bar with the button goes away.
                    Ok(()) => self.state.saved = self.store.settings().clone(),
                    Err(err) => self.toast(ToastKind::Error, format!("Could not save: {err}")),
                }
                self.updater.daily(self.state.saved.check_for_updates);
                self.sync_palette(ctx);
                if let Some(session) = self
                    .state
                    .session
                    .as_mut()
                    .filter(|s| !s.role_is_controller)
                {
                    session.permissions = self.state.saved.host_permissions();
                }
                let settings = self.for_engine(&self.state.settings);
                self.engine.send(Command::ApplySettings(settings));
            }
            Action::DiscardSettings => {
                self.state.settings = self.state.saved.clone();
                self.sync_palette(ctx);
            }
            Action::ShowSection(section) => self.state.section = section,
            Action::EditMyName => {
                let name = self.state.my_name().unwrap_or_default().to_owned();
                self.state.name_draft = Some(name);
            }
            Action::SaveMyName => self.save_my_name(),
            Action::KeepMyName => self.state.name_draft = None,
            Action::CopyMyId => match self.state.my_id {
                Some(id) => {
                    ctx.copy_text(id.grouped());
                    self.state.id_seen = true;
                    self.toast(ToastKind::Ok, "ID copied");
                }
                None => self.toast(ToastKind::Info, "This desk has no ID yet"),
            },
            Action::CopyId(id) => {
                ctx.copy_text(id.grouped());
                self.toast(ToastKind::Ok, "ID copied");
            }
            Action::DismissToast(id) => self.state.toasts.retain(|t| t.id != id),
            Action::HoldToast(id) => {
                let at_least = Instant::now() + Duration::from_secs(2);
                if let Some(toast) = self.state.toasts.iter_mut().find(|t| t.id == id) {
                    toast.expires_at = toast.expires_at.max(at_least);
                }
            }
            Action::OpenDeskForm(form) => {
                self.state.new_contact_id.clear();
                self.state.new_contact_alias = match form {
                    DeskForm::Add => String::new(),
                    DeskForm::Rename(peer) => views::desks::current_name(&self.state, peer),
                };
                self.state.desk_form = Some(form);
            }
            Action::CloseDeskForm => self.state.desk_form = None,
            Action::RestoreContact(record) => {
                if let Err(err) = self.store.upsert_contact(record) {
                    self.toast(ToastKind::Error, format!("Could not save: {err}"));
                }
                self.state.history = self.store.history().to_vec();
            }
            Action::BadDeskId => {
                self.state.refused = Some(RefusedUi {
                    text: "A desk ID is nine digits.".into(),
                    field: RefusedField::Id,
                });
            }
            Action::FocusConnect => {
                if self.state.calling.is_none() {
                    views::home::give_keyboard(ctx, views::home::connect_field());
                }
            }
            Action::FocusPassword => {
                if self.state.calling.is_none() {
                    views::home::give_keyboard(ctx, views::home::password_field());
                }
            }
            Action::AddContact => self.add_contact(),
            Action::RemoveContact(peer) => {
                let record = self.store.contact(peer).cloned();
                match (self.store.remove_contact(peer), record) {
                    (Ok(()), Some(record)) => {
                        let name = views::desk_card::spoken(&record);
                        self.toast_undo(format!("Removed {name}"), Action::RestoreContact(record));
                    }
                    (Ok(()), None) => {}
                    (Err(err), _) => {
                        self.toast(ToastKind::Error, format!("Could not remove: {err}"));
                    }
                }
                self.state.history = self.store.history().to_vec();
            }
            Action::SetFavorite(peer, favorite) => {
                if let Err(err) = self.store.set_favorite(peer, favorite) {
                    self.toast(ToastKind::Error, format!("Could not save: {err}"));
                }
                self.state.history = self.store.history().to_vec();
            }
            Action::Allow(permission) => self.allow(permission),
            Action::ReopenRemu => match self.state.mac_setup.location.bundle() {
                Some(bundle) => {
                    let bundle = bundle.to_path_buf();
                    self.relaunch(ctx, &bundle);
                }
                None => self.toast(
                    ToastKind::Info,
                    "Quit Remu and open it again: macOS applies screen recording on the next launch.",
                ),
            },
            Action::MoveToApplications => self.move_to_applications(ctx),
            Action::HideMacSetup => {
                mac_setup::not_now(&mut self.state.mac_setup, &mut self.state.settings);
                // Only this one field is written: the rest of the draft may
                // hold Settings edits nobody has saved yet.
                let kept = self.store.update_settings(|s| s.mac_setup_auto_open = false);
                self.state.saved = self.store.settings().clone();
                match kept {
                    Ok(()) => self.toast(
                        ToastKind::Info,
                        "Remu won't open System Settings by itself any more. \
                         You can still allow these in Settings.",
                    ),
                    Err(err) => self.toast(ToastKind::Error, format!("Could not save: {err}")),
                }
            }
            Action::ShowMacSetup => {
                self.state.mac_setup.hidden = false;
                if self.state.route != Route::Session || self.state.session.is_none() {
                    self.state.route = Route::Home;
                }
            }
            Action::ToggleFullscreen => {
                let on = !self.state.fullscreen;
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(on));
                self.fullscreen_for_session = on;
                if let Some(session) = self.state.session.as_mut().filter(|_| on) {
                    // Kept down in a window, it would stand on the one thing
                    // the whole screen was asked for. It can be pinned again.
                    session.pinned = false;
                }
            }
            Action::SetPanel(panel) => self.show_panel(panel),
            Action::DismissBanner(panel) => {
                self.state.banners.retain(|b| b.panel != panel);
            }
            Action::OpenNotice(topic) => self.open_notice(ctx, topic),
            Action::DismissPopup => self.state.popup = None,
            Action::AllowNotifications => {
                if !self.notices.allow() {
                    self.toast(
                        ToastKind::Info,
                        "Notifications are switched on in this computer's own settings.",
                    );
                }
            }
            Action::Connect { peer, password } => match remu_proto::PeerId::parse_lenient(&peer) {
                Ok(peer) => self.call(peer, password),
                Err(_) => self.apply(ctx, frame, Action::BadDeskId),
            },
            Action::ConnectTo(peer) => {
                self.state.connect_id = peer.grouped();
                self.state.connect_password.zeroize();
                self.call(peer, String::new());
            }
            Action::AcceptIncoming => {
                self.let_in = self.state.incoming.as_ref().map(|i| i.from);
                self.state.answer_incoming();
                self.request_is_over(ctx);
                self.engine.send(Command::AcceptIncoming);
            }
            Action::DeclineIncoming => {
                self.state.answer_incoming();
                self.request_is_over(ctx);
                self.engine.send(Command::DeclineIncoming);
            }
            Action::EndSession => self.engine.send(Command::EndSession),
            Action::SendChat(text) => {
                if let Some(session) = self.state.session.as_mut() {
                    session.say(crate::state::ChatLine {
                        mine: true,
                        text: text.clone(),
                        at: now_ms(),
                    });
                    session.chat_draft.clear();
                }
                self.engine.send(Command::SendChat(text));
            }
            Action::SwitchDisplay(id) => {
                // Nothing moves until the host answers: its display list is
                // the only thing that changes which display is active.
                if let Some(session) = self.state.session.as_mut() {
                    session.pending_display = Some(crate::state::PendingSwitch {
                        display_id: id.clone(),
                        since: Instant::now(),
                    });
                }
                self.engine.send(Command::SwitchDisplay(id));
            }
            Action::FollowDisplays(on) => {
                self.keep_now(|s| s.follow_displays = on);
            }
            Action::Paste { text, keys } => {
                let goes = self
                    .state
                    .session
                    .as_ref()
                    .is_some_and(SessionUi::input_reaches_host);
                if goes {
                    self.engine.send(Command::Paste { text, keys });
                }
            }
            Action::SendMyClipboard => self.engine.send(Command::SendMyClipboard),
            Action::FetchClipboard => {
                if let Some(session) = self.state.session.as_mut() {
                    session.clipboard.waiting = None;
                }
                self.engine.send(Command::FetchClipboard);
            }
            Action::ShowInFolder(path) => {
                if let Err(err) = crate::reveal::show_in_folder(&path) {
                    self.toast(ToastKind::Error, format!("Could not show the file: {err}"));
                }
            }
            Action::RemoteInput(event) => {
                // The view holds input back as well; asked again here because
                // an action can be older than the switch that stops it.
                let goes = event == InputEvent::ReleaseAll
                    || self.state.session.as_ref().is_some_and(|s| s.sends(&event));
                if goes {
                    self.engine.send(Command::RemoteInput(event));
                }
            }
            Action::SetViewMode(mode) => {
                if let Some(session) = self.state.session.as_mut() {
                    session.view_mode = mode;
                }
            }
            Action::SetSound {
                volume,
                muted,
                keep,
            } => {
                for settings in [&mut self.state.settings, &mut self.state.saved] {
                    settings.sound_volume = volume;
                    settings.sound_muted = muted;
                }
                self.engine.send(Command::SetSound { volume, muted });
                if keep {
                    let kept = self.store.update_plain_settings(|s| {
                        s.sound_volume = volume;
                        s.sound_muted = muted;
                    });
                    if let Err(err) = kept {
                        tracing::warn!(%err, "could not remember the volume");
                    }
                }
            }
            Action::ShareSound(on) => {
                self.keep_now(|s| s.share_sound = on);
                if let Some(session) = self.state.session.as_mut() {
                    session.permissions.sound = on;
                }
                let settings = self.for_engine(&self.state.saved);
                self.engine.send(Command::ApplySettings(settings));
            }
            Action::PinToolbar(on) => {
                if let Some(session) = self.state.session.as_mut() {
                    session.pinned = on;
                }
            }
            Action::SetViewOnly(on) => {
                if let Some(session) = self.state.session.as_mut() {
                    session.view_only = on;
                }
                if on {
                    self.engine.send(Command::OnlyWatch);
                }
            }
            Action::SendSpecialKey(send) => {
                let hold = self.state.session.as_ref().map(crate::hold::Hold::of);
                match hold {
                    Some(None) => self.engine.send(match send {
                        special_keys::Send::Keys(codes) => Command::SendKeys(codes),
                        special_keys::Send::LockScreen => Command::LockScreen,
                    }),
                    // The menu was open already when this came up: say why the
                    // press did nothing.
                    Some(Some(hold)) => self.toast(ToastKind::Info, hold.sentence()),
                    None => {}
                }
            }
            Action::ReconnectRelay => {
                let settings = self.for_engine(&self.state.saved);
                self.engine.send(Command::ConnectRelay(settings));
            }
            // Both dialogs are built here, on the UI thread, because on macOS
            // rfd opens the sheet as the future is created; the engine awaits
            // them, so the window keeps drawing while they are open.
            Action::PickFiles => {
                if !self.engine.dialog_open() {
                    let dialog = rfd::AsyncFileDialog::new()
                        .set_title("Send files")
                        .set_parent(frame)
                        .pick_files();
                    self.engine.send_picked_files(dialog);
                }
            }
            Action::ChooseDownloadDir => {
                if !self.engine.dialog_open() {
                    let mut dialog = rfd::AsyncFileDialog::new()
                        .set_title("Save received files to")
                        .set_parent(frame);
                    if let Ok(current) = crate::transfers::download_dir(&self.state.settings) {
                        dialog = dialog.set_directory(current);
                    }
                    self.engine.pick_download_dir(dialog.pick_folder());
                }
            }
            Action::SendFiles(paths) => self.engine.send(Command::SendFiles(paths)),
            Action::AcceptFile(id) => {
                self.notices.looked_at(&mut self.state, Topic::Files);
                self.engine.send(Command::AcceptFile(id));
            }
            Action::DeclineFile(id) => {
                self.notices.looked_at(&mut self.state, Topic::Files);
                self.engine.send(Command::DeclineFile(id));
            }
            Action::CancelTransfer(id) => self.engine.send(Command::CancelTransfer(id)),
            Action::ToggleRecording => {
                // Recording is not implemented; saying so beats a button that
                // toggles a label and records nothing.
                self.toast(ToastKind::Info, "Session recording is not implemented yet");
            }
        }
    }

    /// Calls a desk, from Home, where the answer will be.
    fn call(&mut self, peer: PeerId, password: String) {
        if self.state.session.is_some() {
            return;
        }
        self.state.ended = None;
        self.state.refused = None;
        self.state.desk_form = None;
        self.state.calling = Some(CallingUi {
            peer,
            with_password: !password.is_empty(),
        });
        self.state.route = Route::Home;
        self.engine.send(Command::Connect { peer, password });
    }

    /// Saves what the row on the Desks screen holds.
    fn add_contact(&mut self) {
        let alias = self.state.new_contact_alias.trim().to_owned();
        let saved = if let Some(DeskForm::Rename(peer)) = self.state.desk_form {
            self.store.set_alias(peer, Some(alias))
        } else {
            let Ok(peer) = PeerId::parse_lenient(&self.state.new_contact_id) else {
                self.toast(ToastKind::Error, "A desk ID is nine digits.");
                return;
            };
            // A contact saved by hand has never been connected to, so
            // last_connected_at stays at the existing value (zero for a new
            // one) rather than pretending the user just used it.
            let existing = self.store.contact(peer).cloned();
            self.store.upsert_contact(remu_proto::ConnectionRecord {
                peer_id: peer,
                alias: if alias.is_empty() {
                    existing.as_ref().and_then(|r| r.alias.clone())
                } else {
                    Some(alias)
                },
                favorite: true,
                last_connected_at: existing.as_ref().map_or(0, |r| r.last_connected_at),
                announced_name: existing.and_then(|r| r.announced_name),
            })
        };
        match saved {
            Ok(()) => {
                self.state.new_contact_id.clear();
                self.state.new_contact_alias.clear();
                self.state.desk_form = None;
            }
            Err(err) => self.toast(ToastKind::Error, format!("Could not save: {err}")),
        }
        self.state.history = self.store.history().to_vec();
    }

    fn refresh_autostart(&mut self) {
        self.state.autostart = autostart::read(&self.state.mac_setup.location);
    }

    fn refresh_permissions(&mut self) {
        use remu_input::permissions;
        self.state.permissions = crate::state::PermissionsUi {
            screen_recording: permissions::screen_recording(),
            accessibility: permissions::accessibility(),
        };
        self.permissions_read_at = Instant::now();
    }

    /// Asks for `permission` and opens the pane where it is switched on.
    ///
    /// Asking first is what adds Remu to the pane's list at all; opening the
    /// pane straight after is what people could not find on their own. Both
    /// happen on one click, and the pane is skipped if asking was enough.
    fn allow(&mut self, permission: Permission) {
        use remu_input::permissions::{self, PrivacyPane};
        let (asked_enough, pane) = match permission {
            Permission::ScreenRecording => {
                // macOS hands the permission to the next launch, so from now
                // on the card offers to reopen Remu.
                self.state.mac_setup.screen_recording_requested = true;
                (
                    remu_capture::request_permission(),
                    PrivacyPane::ScreenRecording,
                )
            }
            Permission::Accessibility => {
                self.state.mac_setup.accessibility_requested = true;
                permissions::request_accessibility();
                (
                    !mac_setup::needs_granting(permissions::accessibility()),
                    PrivacyPane::Accessibility,
                )
            }
        };
        self.refresh_permissions();
        if !asked_enough {
            permissions::open_privacy_settings(pane);
        }
    }

    /// Someone has started asking to control this desk. If a permission is
    /// missing, open its pane and bring the card back, whatever "Not now" or
    /// the launch chain did, at most once a minute.
    fn answer_knock(&mut self) {
        self.refresh_permissions();
        let now = Instant::now();
        let Some(permission) = mac_setup::knock_opens(
            &self.state.permissions,
            self.state.mac_setup.knock_opened_at,
            now,
        ) else {
            return;
        };
        self.state.mac_setup.knock_opened_at = Some(now);
        self.state.bring_back_mac_setup();
        self.allow(permission);
    }

    /// Starts a helper that opens `bundle` once this process has exited, then
    /// closes the window through eframe so Remu shuts down the normal way.
    fn relaunch(&mut self, ctx: &egui::Context, bundle: &Path) {
        match mac_setup::relaunch_command(std::process::id(), bundle).spawn() {
            Ok(_) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Err(err) => {
                tracing::warn!(%err, bundle = %bundle.display(), "could not start the relaunch helper");
                self.toast(
                    ToastKind::Error,
                    format!("Could not reopen Remu ({err}). Quit it and open it again."),
                );
            }
        }
    }

    /// Copies a transient bundle into Applications, unless a copy is already
    /// there, and relaunches from Applications.
    ///
    /// The copy runs on the UI thread: it is a few tens of megabytes, done
    /// once, and the app quits straight after, so there is nothing for the
    /// window to keep drawing meanwhile.
    fn move_to_applications(&mut self, ctx: &egui::Context) {
        let AppLocation::Transient(bundle) = self.state.mac_setup.location.clone() else {
            return;
        };
        let target = Path::new(mac_setup::APPLICATIONS_COPY);
        if !target.exists() {
            let copied = mac_setup::copy_command(&bundle, target).status();
            if !copied.as_ref().is_ok_and(|status| status.success()) {
                tracing::warn!(?copied, from = %bundle.display(), "could not copy Remu into Applications");
                self.state.mac_setup.move_failed = true;
                self.toast(ToastKind::Error, "Could not copy Remu into Applications");
                return;
            }
        }
        self.relaunch(ctx, target);
    }

    /// The shortcuts that work on every screen but a session, where the keys
    /// belong to the other desk.
    fn shortcuts(&self, ctx: &egui::Context, out: &mut Vec<Action>) {
        if self.state.in_session() || self.state.incoming.is_some() {
            return;
        }
        let pressed = |key| ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, key));
        for (key, route) in [
            (egui::Key::Num1, Route::Home),
            (egui::Key::Num2, Route::Desks),
            (egui::Key::Num3, Route::Settings),
        ] {
            if pressed(key) {
                out.push(Action::Navigate(route));
            }
        }
        if pressed(egui::Key::L) {
            out.push(Action::Navigate(Route::Home));
            out.push(Action::FocusConnect);
        }
        if pressed(egui::Key::S) && self.state.unsaved() {
            out.push(Action::SaveSettings);
        }
    }
}

impl eframe::App for DeskApp {
    fn on_exit(&mut self) {
        self.notices.leave();
        self.engine.shutdown();
    }

    /// Runs while the window is minimized too, when `ui` does not, so a call
    /// that comes in then is still seen.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_engine(ctx);
        self.attend(ctx);
        self.drain_updates(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        // With the small window up this is drawn even while this window is
        // hidden, and thrown away. A texture lost that way is lost for good.
        if ctx.input(|i| i.viewport().visible() == Some(false)) {
            return;
        }
        // Here and not in `logic`: a texture uploaded while the window is
        // hidden never reaches the GPU.
        if let Some(frame) = self.engine.take_frame() {
            self.present_frame(&ctx, frame.width, frame.height, frame.rgba);
        }
        if self.first_frame_at.is_none() && self.store.settings().start_minimized {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }
        let now = Instant::now();
        self.state.prune_toasts(now);
        let unanswered = self
            .state
            .session
            .as_mut()
            .and_then(|s| s.expire_pending_switch(now));
        if unanswered.is_some() {
            self.toast(
                ToastKind::Error,
                "The other desk did not answer the display switch. It may be running an older Remu.",
            );
        }
        if let Some(session) = self.state.session.as_mut() {
            session.expire_awaited_picture(now);
        }
        if self
            .state
            .session
            .as_ref()
            .is_some_and(SessionUi::switching)
        {
            // The timeout has to fire on a screen nothing else is repainting.
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }

        self.state.fullscreen = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
        let returning = self.state.ended.as_ref().is_some_and(|e| e.returning());
        if self.fullscreen_for_session && self.state.session.is_none() && !returning {
            self.fullscreen_for_session = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
        }

        let focused = ctx.input(|i| i.focused);
        let missing = mac_setup::anything_missing(&self.state.permissions);
        let due = missing && self.permissions_read_at.elapsed() >= PERMISSION_RECHECK;
        if (focused && !self.focused) || due {
            self.refresh_permissions();
        }
        if focused && !self.focused {
            // The user may be coming back from the system's own list.
            self.refresh_autostart();
            // A laptop may have crossed a border since.
            self.state.utc_offset = clock::utc_offset();
        }
        self.focused = focused;
        self.follow_clipboard_focus(focused);
        if missing {
            // Nothing else repaints an idle home screen, and the re-check
            // only runs when a frame does.
            ctx.request_repaint_after(PERMISSION_RECHECK);
        }
        // The saved setting, not the Settings draft: an unsaved tick in the
        // checkbox should not start opening windows.
        let shown_for = self.first_frame_at.get_or_insert(now).elapsed();
        match mac_setup::launch_chain(
            &self.state.permissions,
            &self.state.mac_setup,
            self.store.settings().mac_setup_auto_open,
            shown_for,
        ) {
            ChainStep::Open(permission) => self.allow(permission),
            ChainStep::Wait(left) => ctx.request_repaint_after(left),
            ChainStep::Idle => {}
        }

        let mut out: Vec<Action> = Vec::new();

        self.shortcuts(&ctx, &mut out);
        views::window(ui, &self.state, &mut out);

        for action in out {
            self.apply(&ctx, frame, action);
        }

        // A toast has to go by itself, on a screen nothing else repaints.
        if let Some(next) = self.state.toasts.iter().map(|t| t.expires_at).min() {
            ctx.request_repaint_after(next.saturating_duration_since(Instant::now()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_embedded_window_icon_decodes_to_an_opaque_square_mark() {
        let icon = window_icon().expect("docs/media/mark.png decodes");
        assert_eq!((icon.width, icon.height), (256, 256));
        assert_eq!(icon.rgba.len(), 256 * 256 * 4);
        // The centre is the accent fill, never transparent: a blank or
        // truncated image would still have the right dimensions.
        let centre = ((128 * 256 + 128) * 4) as usize;
        assert_eq!(icon.rgba[centre + 3], 255, "the mark's centre is opaque");
    }
}
