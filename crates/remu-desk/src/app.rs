//! The application shell: panels, the action loop, and persistence.
//!
//! Views are pure — they read [`AppState`] and push [`Action`]s. This module is
//! the only place that mutates state, writes to disk or talks to the OS, which
//! is what keeps the views testable without a GPU or a network.
//!
//! One frame is: draw the chrome, draw the route, drain the actions, apply
//! them. Actions are applied *after* drawing so a view never observes a
//! half-applied frame.

use std::path::Path;
use std::time::{Duration, Instant};

use eframe::egui;
use egui::{Align, Layout, Margin};

use crate::autostart;
use crate::instance::Instance;
use crate::mac_setup::{self, AppLocation, ChainStep, Permission};
use crate::runtime::{now_ms, Command, Runtime, Update, Withdrawn};
use crate::special_keys;
use crate::state::{
    transfer_toast, Action, AppState, DeskIdUi, Edit, IdStanding, LinkStatus, Route, SessionUi,
    SidePanel, ToastKind, TransferPhase,
};
use crate::store::Store;
use crate::theme::{self, space, Palette};
use crate::views;
use remu_proto::{IdStatus, InputEvent, Migration, PeerId};
use zeroize::Zeroize;

/// Vertical room reserved at the top of the sidebar for the macOS traffic
/// lights, which float over the content because the window uses a full-size
/// content view. Zero elsewhere, where the OS draws its own title bar.
#[cfg(target_os = "macos")]
pub const TITLEBAR_INSET: f32 = 26.0;
#[cfg(not(target_os = "macos"))]
pub const TITLEBAR_INSET: f32 = 0.0;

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

pub const SIDEBAR_WIDTH: f32 = 236.0;
pub const TOPBAR_HEIGHT: f32 = 52.0;
pub const STATUSBAR_HEIGHT: f32 = 28.0;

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
    /// Whether the window had focus last frame. Permissions are re-read when
    /// it comes back, because that is when someone returns from granting one
    /// in the system settings.
    focused: bool,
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
            history: store.history().to_vec(),
            secret_backend_is_keychain: matches!(
                store.secret_backend(),
                crate::store::SecretBackend::Keychain
            ),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            platform: std::env::consts::OS.to_owned(),
            link: LinkStatus::Offline,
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
        let engine = Runtime::start(store.settings().clone(), identity.secret, move || {
            ctx.request_repaint()
        });

        if let Some(instance) = instance.as_mut() {
            let ctx = cc.egui_ctx.clone();
            instance.on_second_start(move || {
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            });
        }

        let mut app = Self {
            _instance: instance,
            state,
            store,
            next_toast: 1,
            styled_with: palette,
            engine,
            focused: true,
            permissions_read_at: Instant::now(),
            first_frame_at: None,
            fullscreen_for_session: false,
        };
        // Read once up front. Neither probe prompts, and without this the
        // setup card could not know whether to show on the first frame.
        app.refresh_permissions();
        app.refresh_autostart();
        for migration in app.store.migrations().to_vec() {
            match migration {
                // Longer than an ordinary toast: it is read once, on a launch
                // where the user was not expecting anything to have changed.
                Migration::RelayDefaultMovedToPublic => app.toast_lasting(
                    std::time::Duration::from_secs(15),
                    ToastKind::Info,
                    "Remu now connects through the public server remu.guardyn.dev. \
                     Your relay address was the old built-in ws://localhost:8765; \
                     change it under Settings if you run your own relay.",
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
                Update::MyId(id) => self.state.my_id = Some(id),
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
                }
                Update::Incoming {
                    from,
                    alias,
                    session_id,
                    authenticated,
                } => {
                    // A question nobody can see goes unanswered.
                    if ctx.input(|i| i.viewport().minimized == Some(true)) {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                    }
                    self.state.incoming = Some(crate::state::IncomingRequest {
                        from,
                        from_alias: alias,
                        session_id,
                        // The dialog warns when the caller did not prove the
                        // password, so invert: "needs" means "did not present".
                        needs_password: !authenticated,
                    });
                }
                Update::IncomingWithdrawn(why) => {
                    self.state.incoming = None;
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
                    self.state.incoming = None;
                    let mut session = SessionUi::new(remote, controller);
                    session.remote_alias = alias;
                    // The host's card describes its own settings; a controller
                    // starts from the protocol default until the host says.
                    if !controller {
                        session.permissions = self.state.settings.host_permissions();
                    }
                    self.state.begin_session(session);
                    // Only a connection that actually happened is worth
                    // remembering, which is why this is here and not at Connect.
                    let _ = self.store.touch_contact(remote, now_ms());
                    self.state.history = self.store.history().to_vec();
                }
                Update::SessionEnded(end) => {
                    if !self.state.end_session(&end) {
                        let (kind, text) = end.toast();
                        self.toast(kind, text);
                    }
                }
                Update::Reconnect(state) => {
                    if let Some(ended) = self.state.ended.as_mut() {
                        ended.reconnect = state;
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
                Update::Permissions(permissions) => {
                    if let Some(session) = self.state.session.as_mut() {
                        session.permissions = permissions;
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
                Update::Chat { text, at } => {
                    if let Some(session) = self.state.session.as_mut() {
                        session.chat.push(crate::state::ChatLine {
                            mine: false,
                            text,
                            at,
                        });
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
                    // The rows say it all when the panel is open; otherwise a
                    // toast does, and an offer opens the panel if nothing else
                    // is using the space.
                    let panel_open = session.panel == SidePanel::Files;
                    if row.phase == TransferPhase::Offered && session.panel == SidePanel::None {
                        session.panel = SidePanel::Files;
                    }
                    if let Some((kind, text)) = transfer_toast(&row, new, &session.remote_label()) {
                        if kind == ToastKind::Error || !panel_open {
                            self.toast(kind, text);
                        }
                    }
                }
                Update::ChannelsOpen => {
                    if let Some(session) = self.state.session.as_mut() {
                        session.channels_open = true;
                        if session.role_is_controller {
                            self.state.ended = None;
                            // It has done its work. The engine keeps its own
                            // copy, for as long as a lost session may need it.
                            self.state.connect_password.zeroize();
                        }
                    }
                }
                Update::DownloadDirPicked(path) => match path.to_str() {
                    // Into the draft, like any other edit on the Settings page.
                    Some(text) => {
                        self.state.settings.download_dir = text.to_owned();
                        self.toast(ToastKind::Info, "Folder chosen — save settings to keep it");
                    }
                    None => self.toast(
                        ToastKind::Error,
                        "That folder's name cannot be stored in the settings file; choose another",
                    ),
                },
                Update::Toast { error, text } => self.toast(
                    if error {
                        ToastKind::Error
                    } else {
                        ToastKind::Ok
                    },
                    text,
                ),
                Update::ControlAsked => self.answer_knock(),
                Update::ScreenRecordingRefused => {
                    // Words alone are what left people stuck: bring back the
                    // card with the button, even if "Not now" hid it.
                    self.refresh_permissions();
                    self.state.mac_setup.hidden = false;
                    let shows_the_button = matches!(
                        self.state.route,
                        Route::NewConnection | Route::Settings | Route::Session
                    );
                    if !shows_the_button {
                        self.state.route = Route::NewConnection;
                    }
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
        if let IdStanding::Moved { from } = standing {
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
        self.toast_lasting(std::time::Duration::from_millis(3500), kind, text);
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
            Action::Reconnect => self.engine.send(Command::Reconnect),
            Action::StopReconnecting => self.engine.send(Command::StopReconnecting),
            Action::Navigate(route) => {
                if route != Route::Session
                    && self.state.session.is_none()
                    && self.state.ended.take().is_some()
                {
                    self.engine.send(Command::ForgetSession);
                }
                if route == Route::Settings {
                    self.refresh_autostart();
                }
                // Leaving a live session by navigating would strand it; the
                // session route is only left via End.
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
                    Ok(()) => self.toast(ToastKind::Ok, "Settings saved"),
                    Err(err) => self.toast(ToastKind::Error, format!("Could not save: {err}")),
                }
                self.sync_palette(ctx);
                if let Some(session) = self
                    .state
                    .session
                    .as_mut()
                    .filter(|s| !s.role_is_controller)
                {
                    session.permissions = self.state.settings.host_permissions();
                }
                self.engine.send(Command::ApplySettings(Box::new(
                    self.state.settings.clone(),
                )));
            }
            Action::CopyMyId => match self.state.my_id {
                Some(id) => {
                    ctx.copy_text(id.to_string());
                    self.toast(ToastKind::Ok, "Desk ID copied");
                }
                None => self.toast(ToastKind::Info, "No desk ID yet — not connected to a relay"),
            },
            Action::AddContact => self.add_contact(),
            Action::RemoveContact(peer) => {
                if let Err(err) = self.store.remove_contact(peer) {
                    self.toast(ToastKind::Error, format!("Could not remove: {err}"));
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
                match self.store.update_settings(|s| s.mac_setup_auto_open = false) {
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
                    self.state.route = Route::NewConnection;
                }
            }
            Action::ToggleFullscreen => {
                let on = !self.state.fullscreen;
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(on));
                self.fullscreen_for_session = on;
            }
            Action::SetPanel(panel) => {
                if let Some(session) = self.state.session.as_mut() {
                    session.panel = panel;
                }
            }
            Action::Connect { peer, password } => match remu_proto::PeerId::parse_lenient(&peer) {
                Ok(peer) => self.engine.send(Command::Connect { peer, password }),
                Err(_) => self.toast(ToastKind::Error, "That is not a nine-digit desk ID"),
            },
            Action::ConnectTo(peer) => self.engine.send(Command::Connect {
                peer,
                password: String::new(),
            }),
            Action::AcceptIncoming => self.engine.send(Command::AcceptIncoming),
            Action::DeclineIncoming => {
                self.state.incoming = None;
                self.engine.send(Command::DeclineIncoming);
            }
            Action::EndSession => self.engine.send(Command::EndSession),
            Action::SendChat(text) => {
                if let Some(session) = self.state.session.as_mut() {
                    session.chat.push(crate::state::ChatLine {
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
            Action::ShareClipboard(text) => {
                // Offered only where it can be accepted; the engine checks the
                // same things again, and the host enforces its own side.
                let shareable = self.state.settings.allow_clipboard
                    && self
                        .state
                        .session
                        .as_ref()
                        .is_some_and(|s| {
                            s.role_is_controller && !s.view_only && s.permissions.clipboard
                        });
                if shareable {
                    self.engine.send(Command::ShareClipboard(text));
                }
            }
            Action::RemoteInput(event) => {
                // The view holds input back as well; asked again here because
                // an action can be older than the switch that stops it.
                let goes = event == InputEvent::ReleaseAll
                    || self
                        .state
                        .session
                        .as_ref()
                        .is_some_and(SessionUi::input_reaches_host);
                if goes {
                    self.engine.send(Command::RemoteInput(event));
                }
            }
            Action::SetViewMode(mode) => {
                if let Some(session) = self.state.session.as_mut() {
                    session.view_mode = mode;
                }
            }
            Action::SetViewOnly(on) => {
                if let Some(session) = self.state.session.as_mut() {
                    session.view_only = on;
                }
            }
            Action::SendSpecialKey(send) => {
                let reaches = self
                    .state
                    .session
                    .as_ref()
                    .is_some_and(SessionUi::input_reaches_host);
                if reaches {
                    self.engine.send(match send {
                        special_keys::Send::Keys(codes) => Command::SendKeys(codes),
                        special_keys::Send::LockScreen => Command::LockScreen,
                    });
                }
            }
            Action::ReconnectRelay => {
                self.engine
                    .send(Command::ConnectRelay(Box::new(self.state.settings.clone())));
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
            Action::AcceptFile(id) => self.engine.send(Command::AcceptFile(id)),
            Action::DeclineFile(id) => self.engine.send(Command::DeclineFile(id)),
            Action::CancelTransfer(id) => self.engine.send(Command::CancelTransfer(id)),
            Action::ToggleRecording => {
                // Recording is not implemented; saying so beats a button that
                // toggles a label and records nothing.
                self.toast(ToastKind::Info, "Session recording is not implemented yet");
            }
        }
    }

    fn add_contact(&mut self) {
        let Ok(peer) = remu_proto::PeerId::parse_lenient(&self.state.new_contact_id) else {
            self.toast(ToastKind::Error, "That is not a nine-digit desk ID");
            return;
        };
        let alias = self.state.new_contact_alias.trim();
        // A contact saved by hand has never been connected to, so
        // last_connected_at stays at the existing value (zero for a new one)
        // rather than pretending the user just used it.
        let existing = self.store.contact(peer).cloned();
        let record = remu_proto::ConnectionRecord {
            peer_id: peer,
            alias: if alias.is_empty() {
                existing.as_ref().and_then(|r| r.alias.clone())
            } else {
                Some(alias.to_owned())
            },
            favorite: true,
            last_connected_at: existing.map(|r| r.last_connected_at).unwrap_or(0),
        };
        match self.store.upsert_contact(record) {
            Ok(()) => {
                self.state.history = self.store.history().to_vec();
                self.state.new_contact_id.clear();
                self.state.new_contact_alias.clear();
                self.toast(ToastKind::Ok, "Added to the address book");
            }
            Err(err) => self.toast(ToastKind::Error, format!("Could not save: {err}")),
        }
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
        self.state.mac_setup.hidden = false;
        if !matches!(
            self.state.route,
            Route::NewConnection | Route::Settings | Route::Session
        ) {
            self.state.route = Route::NewConnection;
        }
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
    /// The sidebar and the two bars around every screen.
    fn chrome(&self, ui: &mut egui::Ui, out: &mut Vec<Action>) {
        let p = self.state.palette;
        // Sidebar spans the full height so the macOS traffic lights sit over it
        // rather than over a light strip of their own, matching the predecessor.
        egui::Panel::left("sidebar")
            .exact_size(SIDEBAR_WIDTH)
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(p.bg_surface)
                    .stroke(egui::Stroke::new(1.0, p.border))
                    .inner_margin(Margin {
                        left: space::MD as i8,
                        right: space::MD as i8,
                        top: (space::MD + TITLEBAR_INSET) as i8,
                        bottom: space::MD as i8,
                    }),
            )
            .show(ui, |ui| views::sidebar::show(ui, &self.state, out));

        egui::Panel::top("topbar")
            .exact_size(TOPBAR_HEIGHT)
            .resizable(false)
            .frame(egui::Frame::new().fill(p.bg_surface).inner_margin(Margin {
                left: space::LG as i8,
                right: space::LG as i8,
                top: space::SM as i8,
                bottom: space::SM as i8,
            }))
            .show(ui, |ui| views::topbar::show(ui, &self.state, out));

        egui::Panel::bottom("statusbar")
            .exact_size(STATUSBAR_HEIGHT)
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(p.bg_surface)
                    .inner_margin(Margin::symmetric(space::LG as i8, space::XS as i8)),
            )
            .show(ui, |ui| views::statusbar::show(ui, &self.state, out));
    }
}

impl eframe::App for DeskApp {
    fn on_exit(&mut self) {
        self.engine.shutdown();
    }

    /// Runs while the window is minimized too, when `ui` does not, so a call
    /// that comes in then is still seen.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_engine(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        // Here and not in `logic`: a texture uploaded while the window is
        // hidden never reaches the GPU.
        if let Some(frame) = self.engine.take_frame() {
            self.present_frame(&ctx, frame.width, frame.height, frame.rgba);
        }
        if self.first_frame_at.is_none() && self.store.settings().start_minimized {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }
        let p = self.state.palette;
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
        if self
            .state
            .session
            .as_ref()
            .is_some_and(|s| s.pending_display.is_some())
        {
            // The timeout has to fire on a screen nothing else is repainting.
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }

        self.state.fullscreen = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
        if self.fullscreen_for_session && self.state.session.is_none() {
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
        }
        self.focused = focused;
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

        let immersive = self.state.immersive();
        if !immersive {
            self.chrome(ui, &mut out);
        }

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(p.bg_base)
                    // The session view fills its area edge to edge; every other
                    // screen is a document and wants breathing room.
                    .inner_margin(if immersive {
                        Margin::ZERO
                    } else if self.state.route == Route::Session {
                        Margin::same(space::SM as i8)
                    } else {
                        Margin::symmetric(space::XL as i8, space::LG as i8)
                    }),
            )
            .show(ui, |ui| {
                if self.state.route == Route::Session {
                    // The session fills its area exactly and must not scroll.
                    views::show_route(ui, &self.state, &mut out);
                } else {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                                views::show_route(ui, &self.state, &mut out);
                            });
                        });
                }
            });

        if self.state.incoming.is_some() {
            views::incoming_dialog::show(ui, &self.state, &mut out);
        }
        views::toasts::show(ui, &self.state, &mut out);

        for action in out {
            self.apply(&ctx, frame, action);
        }

        // A live toast has to tick away on its own; without this the last one
        // sits on screen until some other input happens to repaint.
        if !self.state.toasts.is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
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

    #[test]
    fn chrome_heights_leave_room_for_content_at_the_minimum_window_size() {
        // The window's minimum inner height, from main.rs.
        const MIN_WINDOW_H: f32 = 560.0;
        let chrome = TOPBAR_HEIGHT + STATUSBAR_HEIGHT + TITLEBAR_INSET;
        assert!(
            MIN_WINDOW_H - chrome > 380.0,
            "chrome leaves only {}px for content",
            MIN_WINDOW_H - chrome
        );
    }
}
