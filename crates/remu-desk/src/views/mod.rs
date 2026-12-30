//! The screens, one file each.
//!
//! Every view has the same shape: `show(ui, state, out)`. It reads the state,
//! draws, and pushes [`crate::state::Action`]s onto `out`. None of them own
//! state, touch the network or block, which is why they can be unit-tested
//! against a hand-built [`AppState`].

pub mod about;
mod banners;
pub mod desk_card;
pub mod desks;
pub mod ended;
pub mod home;
pub mod incoming_dialog;
pub mod mac_setup;
pub mod popup;
pub mod rail;
pub mod session;
mod session_displays;
mod session_panels;
mod session_sound;
mod session_toolbar;
pub mod settings;
pub mod sharing;
pub mod toasts;
pub mod update;

use crate::state::{Action, AppState, Route};

/// The whole window: the rail, the screen the route names, and what floats
/// over it.
pub fn window(ui: &mut egui::Ui, state: &AppState, out: &mut Vec<Action>) {
    let p = &state.palette;
    if !state.in_session() {
        egui::Panel::left("rail")
            .exact_size(rail::width(ui.available_width()))
            .resizable(false)
            .show_separator_line(false)
            .frame(egui::Frame::new().fill(p.rail))
            .show(ui, |ui| rail::show(ui, state, out));
    }
    egui::CentralPanel::default()
        .frame(egui::Frame::new().fill(p.bg))
        .show(ui, |ui| match state.route {
            Route::Home => home::show(ui, state, out),
            Route::Desks => desks::show(ui, state, out),
            Route::Settings => settings::show(ui, state, out),
            Route::About => about::show(ui, state, out),
            Route::Session => session::show(ui, state, out),
        });
    if state.incoming.is_some() {
        incoming_dialog::show(ui, state, out);
    }
    toasts::show(ui, state, out);
}

/// Whether whatever `id` names was not on the screen a moment ago. For giving
/// the keyboard to something once, as it comes up.
pub(crate) fn appeared(ctx: &egui::Context, id: egui::Id) -> bool {
    let id = id.with("shown");
    let pass = ctx.cumulative_pass_nr();
    let before: Option<u64> = ctx.data(|d| d.get_temp(id));
    ctx.data_mut(|d| d.insert_temp(id, pass));
    before.is_none_or(|before| before + 1 < pass)
}

/// How long nothing may have been pressed on a screen that came up by itself
/// before it can be answered.
pub(crate) const SETTLE: f64 = 0.5;

/// Whether a screen that came up under somebody's hands can be answered yet.
#[derive(Clone, Copy)]
pub(crate) struct Settling {
    /// This is its first frame.
    pub fresh: bool,
    pub settled: bool,
}

/// Holds a screen's answers back until whatever was being typed or clicked as
/// it came up has stopped, because that was meant for something else.
///
/// Anything pressed too early starts the wait again, so somebody in the middle
/// of a sentence answers nothing with the rest of it. Enter, Space and Escape
/// also count for as long as they are held: they repeat, and egui takes a
/// repeat for a press.
pub(crate) fn settling(ctx: &egui::Context, id: egui::Id) -> Settling {
    let fresh = appeared(ctx, id);
    let (held, busy) = ctx.input(|i| {
        let answers = [egui::Key::Enter, egui::Key::Space, egui::Key::Escape];
        let held = i.pointer.any_down() || answers.into_iter().any(|key| i.key_down(key));
        let key = |event: &egui::Event| matches!(event, egui::Event::Key { .. });
        let busy = held || i.pointer.any_released() || i.events.iter().any(key);
        (held, busy)
    });
    Settling {
        fresh,
        settled: quiet_for_long_enough(ctx, id, fresh, held, busy),
    }
}

/// The same for what comes up beside something this user goes on typing at,
/// which takes none of those keys: only the mouse can be on its way to
/// something else.
///
/// `offers` stands for what a click there does, and where. Once that changes
/// it is as good as new.
pub(crate) fn settling_beside(ctx: &egui::Context, id: egui::Id, offers: egui::Id) -> Settling {
    let fresh = appeared(ctx, id);
    let kept = id.with("offers");
    let before: Option<egui::Id> = ctx.data(|d| d.get_temp(kept));
    ctx.data_mut(|d| d.insert_temp(kept, offers));
    let changed = fresh || before != Some(offers);
    let (held, busy) = ctx.input(|i| {
        let held = i.pointer.any_down();
        (held, held || i.pointer.any_released())
    });
    Settling {
        fresh,
        settled: quiet_for_long_enough(ctx, id, changed, held, busy),
    }
}

/// Whether nothing has been pressed for [`SETTLE`], beginning now if `anew`.
/// Once it has, whatever is pressed later was meant.
fn quiet_for_long_enough(
    ctx: &egui::Context,
    id: egui::Id,
    anew: bool,
    held: bool,
    busy: bool,
) -> bool {
    #[derive(Clone, Copy)]
    struct Quiet {
        since: f64,
        held: bool,
    }
    let id = id.with("settling");
    let now = ctx.input(|i| i.time);
    let mut quiet = ctx
        .data(|d| d.get_temp::<Quiet>(id))
        .filter(|_| !anew)
        .unwrap_or(Quiet { since: now, held });
    let waiting = quiet.held || now - quiet.since < SETTLE;
    if waiting && busy {
        quiet.since = now;
    }
    quiet.held = waiting && held;
    ctx.data_mut(|d| d.insert_temp(id, quiet));
    !quiet.held && now - quiet.since >= SETTLE
}

/// Draws `add` in the middle of `area`, `width` wide and as tall as it turns
/// out to be. What it draws is centred along each line too.
pub(crate) fn centred(
    ui: &mut egui::Ui,
    id: egui::Id,
    area: egui::Rect,
    width: f32,
    add: impl FnOnce(&mut egui::Ui),
) {
    let before: f32 = ui.data(|d| d.get_temp(id)).unwrap_or(300.0);
    let size = egui::vec2(width.min(area.width() - 32.0), before);
    let rect = egui::Rect::from_center_size(area.center(), size);
    let layout = egui::Layout::top_down(egui::Align::Center);
    let drawn = ui.scope_builder(egui::UiBuilder::new().max_rect(rect).layout(layout), |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        add(ui);
        ui.min_rect().height()
    });
    if (drawn.inner - before).abs() > 0.5 {
        ui.data_mut(|d| d.insert_temp(id, drawn.inner));
        ui.ctx().request_discard("the height was not known");
    }
}

/// Unix milliseconds, for the "last connected" column.
///
/// A clock before the epoch is impossible on any machine that can run this, so
/// the error case collapses to zero, which reads as "never".
pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use egui_kittest::kittest::Queryable;
    use remu_input::permissions::PermissionState;

    use super::*;
    use crate::views::test_support::{click_in, populated, settle};

    #[test]
    fn a_yes_that_cannot_be_kept_leaves_the_button_that_fixes_it() {
        let mut state = populated();
        state.session = None;
        state.route = Route::Desks;
        state.platform = "macos".into();
        state.permissions.screen_recording = PermissionState::Denied;
        state.mac_setup.hidden = true;
        assert!(state.incoming.is_some());

        // Accepted, and then the capture is refused.
        state.answer_incoming();
        state.bring_back_mac_setup();
        let out = click_in(egui::vec2(1180.0, 900.0), state, window, |h| {
            settle(h);
            assert!(h.query_by_label("Accept").is_none());
            h.get_by_label("Allow screen recording").click();
        });
        let allow = Action::Allow(crate::mac_setup::Permission::ScreenRecording);
        assert!(out.contains(&allow), "{out:?}");
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use remu_input::permissions::PermissionState;
    use remu_proto::{
        ConnectionRecord, DisplayInfo, HostPermissions, PeerId, SessionId, SessionStats,
        TransferError,
    };
    use uuid::Uuid;

    use crate::state::{
        Action, AppState, ChatLine, IncomingRequest, LinkStatus, PermissionsUi, SessionUi,
        SidePanel, Toast, ToastKind, TransferFailure, TransferPhase, TransferRow,
    };
    use crate::theme::Palette;

    /// Draws `view`, lets `press` do something to it, and returns what came
    /// out of that.
    pub fn click_in(
        size: egui::Vec2,
        state: AppState,
        view: impl Fn(&mut egui::Ui, &AppState, &mut Vec<Action>) + 'static,
        press: impl FnOnce(&mut egui_kittest::Harness<'static, Vec<Action>>),
    ) -> Vec<Action> {
        let mut harness = egui_kittest::Harness::builder()
            .with_size(size)
            .with_step_dt(1.0 / 60.0)
            .build_ui_state(
                move |ui, out: &mut Vec<Action>| view(ui, &state, out),
                Vec::new(),
            );
        // Steps, not `run`: a call on the screen keeps asking for frames.
        harness.run_steps(3);
        harness.state_mut().clear();
        press(&mut harness);
        harness.run_steps(2);
        harness.state().clone()
    }

    /// Lets a screen that came up by itself be up for long enough to be
    /// answered.
    pub fn settle<S>(harness: &mut egui_kittest::Harness<'static, S>) {
        harness.run_steps((super::SETTLE * 60.0) as usize + 5);
    }

    pub fn peer(n: u32) -> PeerId {
        PeerId::new(n).expect("test peer id is in range")
    }

    /// A state with something in every field, so a view that dereferences an
    /// optional or indexes a list is exercised rather than skipped.
    pub fn populated() -> AppState {
        let mut session = SessionUi::new(peer(987_654_321), true);
        session.remote_alias = Some("Reception PC".into());
        session.chat = vec![
            ChatLine {
                mine: false,
                text: "are you seeing this?".into(),
                at: 1_700_000_000_000,
            },
            ChatLine {
                mine: true,
                text: "yes".into(),
                at: 1_700_000_001_000,
            },
        ];
        session.chat_draft = "typing…".into();
        session.transfers = vec![TransferRow {
            transfer_id: Uuid::nil(),
            name: "report.pdf".into(),
            size: 91_233,
            transferred: 40_000,
            outgoing: true,
            phase: TransferPhase::Active,
        }];
        session.channels_open = true;
        session.displays = vec![
            DisplayInfo {
                id: "display:1".into(),
                name: "Built-in Retina".into(),
                width: 2560,
                height: 1654,
                primary: true,
                accepts_input: true,
                input_block: None,
                bounds: None,
            },
            DisplayInfo {
                id: "display:2".into(),
                name: "Dell U2720Q".into(),
                width: 3840,
                height: 2160,
                primary: false,
                accepts_input: true,
                input_block: None,
                bounds: None,
            },
            DisplayInfo {
                id: "display:3".into(),
                name: "LG UltraFine 5K".into(),
                width: 5120,
                height: 2880,
                primary: false,
                accepts_input: false,
                input_block: None,
                bounds: None,
            },
        ];
        session.active_display = "display:1".into();
        session.panel = SidePanel::Chat;
        session.stats = Some(SessionStats {
            fps: 58.5,
            bitrate_kbps: 4200,
            rtt_ms: 18,
            dropped_frames: 3,
        });
        session.permissions = HostPermissions::default();
        session.recording = true;

        AppState {
            palette: Palette::LIGHT,
            my_id: Some(peer(123_456_789)),
            link: LinkStatus::Connected,
            history: vec![
                ConnectionRecord {
                    peer_id: peer(987_654_321),
                    alias: Some("Reception PC".into()),
                    last_connected_at: 1_700_000_000_000,
                    favorite: true,
                    announced_name: None,
                },
                ConnectionRecord {
                    peer_id: peer(111_222_333),
                    alias: None,
                    last_connected_at: 0,
                    favorite: false,
                    announced_name: None,
                },
            ],
            toasts: vec![
                Toast {
                    id: 1,
                    kind: ToastKind::Ok,
                    text: "Saved".into(),
                    action: None,
                    expires_at: Instant::now() + Duration::from_secs(30),
                },
                Toast {
                    id: 2,
                    kind: ToastKind::Error,
                    text: "Connection rejected: busy".into(),
                    action: None,
                    expires_at: Instant::now() + Duration::from_secs(30),
                },
                Toast {
                    id: 3,
                    kind: ToastKind::Info,
                    text: "expired, must not be drawn".into(),
                    action: None,
                    expires_at: Instant::now() - Duration::from_secs(1),
                },
            ],
            incoming: Some(IncomingRequest {
                from: peer(555_666_777),
                from_alias: Some("Ahmed's Mac".into()),
                session_id: SessionId::random(),
                needs_password: true,
                hears_sound: true,
            }),
            session: Some(session),
            connect_id: "987 654 321".into(),
            connect_password: "hunter2".into(),
            new_contact_id: "111222333".into(),
            new_contact_alias: "Warehouse".into(),
            permissions: PermissionsUi {
                screen_recording: PermissionState::Granted,
                accessibility: PermissionState::Denied,
            },
            secret_backend_is_keychain: false,
            ..AppState::default()
        }
    }

    /// A session with three displays: one to control, one only to watch and
    /// one too large to stream.
    pub fn with_displays() -> SessionUi {
        let mut session = SessionUi::new(peer(987_654_321), true);
        session.channels_open = true;
        let display = |n: u32, name: &str, [width, height]: [u32; 2], accepts_input| DisplayInfo {
            id: format!("display:{n}"),
            name: name.into(),
            width,
            height,
            primary: n == 1,
            accepts_input,
            input_block: None,
            bounds: None,
        };
        session.apply_display_list(
            vec![
                display(1, "Built-in Retina", [3024, 1964], true),
                display(2, "DELL U2720Q", [3840, 2160], false),
                display(3, "LG UltraFine 5K", [5120, 2880], true),
            ],
            "display:1".into(),
        );
        session
    }

    /// A session with the files panel open and one row in every phase.
    pub fn files_session(controller: bool) -> AppState {
        let mut session = SessionUi::new(peer(987_654_321), controller);
        session.remote_alias = Some("Reception PC".into());
        session.channels_open = true;
        session.panel = SidePanel::Files;
        let phases = [
            (TransferPhase::Offered, false),
            (TransferPhase::Queued, true),
            (TransferPhase::Waiting, true),
            (TransferPhase::Accepted, true),
            (TransferPhase::Active, true),
            (TransferPhase::Sent, true),
            (
                TransferPhase::Saved(PathBuf::from("/tmp/photo (2).jpg")),
                false,
            ),
            (TransferPhase::Declined, false),
            (TransferPhase::Cancelled { by_peer: true }, true),
            (
                TransferPhase::Failed(TransferFailure::Peer(TransferError::Declined)),
                true,
            ),
            (
                TransferPhase::Failed(TransferFailure::Local(
                    "No space left on device (os error 28)".into(),
                )),
                false,
            ),
        ];
        session.transfers = phases
            .into_iter()
            .enumerate()
            .map(|(n, (phase, outgoing))| TransferRow {
                transfer_id: Uuid::from_u128(n as u128 + 1),
                name: format!("file-{n}.bin"),
                size: 4_000_000,
                transferred: 1_500_000,
                outgoing,
                phase,
            })
            .collect();
        AppState {
            session: Some(session),
            ..AppState::default()
        }
    }
}
