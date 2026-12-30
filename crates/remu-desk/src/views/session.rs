//! A live session: the other desk's picture, and what is typed and clicked on
//! it.
//!
//! The stage is painted rather than built from widgets. That is deliberate: the
//! frame, the letterbox bars and the placeholder all have to occupy exactly the
//! rect the pointer is normalized against, and a painter cannot accidentally
//! advance the layout cursor out from under that rect.
//!
//! It is dark whatever the theme, because what is looked at is the other
//! screen. The desk being controlled has a screen of its own, in
//! [`super::sharing`].

use egui::{pos2, vec2, Color32, Id, Key, Modifiers, Rect, Sense, Stroke, StrokeKind, Ui, Vec2};
use egui_phosphor::regular as icons;
use remu_proto::{DeskOs, InputEvent};

use crate::controls::{button_row, icon, text, Button};
use crate::hold::Hold;
use crate::keyboard::{Keymap, Sent};
use crate::screens::screen_pair;
use crate::stage_view::{self, ViewMode};
use crate::state::{Action, AppState, SessionUi, SidePanel};
use crate::theme::{self, ease, motion, Face, Palette};
use crate::views::session_toolbar::Reveal;
use crate::views::{
    appeared, banners, centred, ended, session_displays, session_panels, session_toolbar, sharing,
};
use crate::widgets::{self, InputForwarder};

pub const PANEL_WIDTH: f32 = 340.0;
/// Below this an open panel floats over the picture instead of shrinking it
/// to a stamp.
const DOCKS: f32 = 860.0;
/// What the picture is known by to egui.
const STAGE: &str = "remu-stage";
/// Where the macOS window buttons are, over the content.
const LIGHTS: f32 = 28.0;

pub fn show(ui: &mut Ui, state: &AppState, out: &mut Vec<Action>) {
    // While Remu gets back into a lost session there is an attempt under way
    // here as well, and nothing of it to look at yet.
    if let Some(ended) = state.ended.as_ref() {
        ended::show(ui, state, ended, out);
        return;
    }
    let Some(session) = state.session.as_ref() else {
        let area = ui.max_rect();
        centred(ui, Id::new("remu-no-session"), area, 400.0, |ui| {
            text(
                ui,
                Face::Body,
                state.palette.text_2,
                "No session is running.",
            );
            ui.add_space(16.0);
            let home = Button::secondary("Back to Home");
            if button_row(ui, &state.palette, [home])[0].clicked() {
                out.push(Action::Navigate(crate::state::Route::Home));
            }
        });
        return;
    };

    // Files dropped anywhere on the window are for the other desk. Whether
    // they can go is the engine's call, and its answer says why not.
    let dropped: Vec<std::path::PathBuf> = ui.input(|i| {
        i.raw
            .dropped_files
            .iter()
            .filter_map(|f| f.path.clone())
            .collect()
    });
    if !dropped.is_empty() {
        out.push(Action::SendFiles(dropped));
    }

    if session.role_is_controller {
        controlling(ui, state, session, out);
    } else {
        sharing::show(ui, state, session, out);
    }
}

/// The picture over the whole window, less what must not cover it.
pub(super) fn stage_in(window: Rect, state: &AppState, panel: bool) -> Rect {
    let mut stage = window;
    if state.platform == "macos" && !state.fullscreen {
        stage.min.y += LIGHTS;
    }
    if panel && window.width() >= DOCKS {
        stage.max.x -= PANEL_WIDTH;
    }
    stage
}

fn controlling(ui: &mut Ui, state: &AppState, session: &SessionUi, out: &mut Vec<Action>) {
    let p = Palette::DARK;
    if !state.palette.is_dark() {
        theme::restyle(ui.style_mut(), &p);
    }
    let ctx = ui.ctx().clone();
    let window = ui.max_rect();
    let panel = session.panel != SidePanel::None;
    let stage_rect = stage_in(window, state, panel);
    ui.painter().rect_filled(window, 0.0, p.stage);

    let mut reveal = Reveal::load(&ctx, session);
    if session_toolbar::summoned_by(&ctx, Key::M) {
        reveal.grab = true;
    }
    if session_toolbar::summoned_by(&ctx, Key::F) {
        // Whatever is held was held for the shortcut, not for the other desk.
        let_go(&ctx, session, out);
        out.push(Action::ToggleFullscreen);
    }
    session_displays::on_shortcut(&ctx, session, out);
    let menu = egui::Popup::is_any_open(&ctx);
    let on_stage = ctx.memory(|m| m.has_focus(Id::new(STAGE)));
    let local =
        reveal.focused || reveal.panel_focused || session.panel == SidePanel::Chat && !on_stage;
    if local && !menu && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
        // From the toolbar it only gives the keyboard back.
        if panel && !reveal.focused {
            out.push(Action::SetPanel(SidePanel::None));
        }
    }

    let stage_id = stage(ui, state, session, stage_rect, reveal.grab, out);
    if ui.input(|i| !i.raw.hovered_files.is_empty()) {
        drop_overlay(ui, &p, session, stage_rect);
    }

    if panel {
        if window.width() >= DOCKS {
            let side = Rect::from_min_max(pos2(stage_rect.right(), window.top()), window.max);
            session_panels::show(ui, &p, state, session, side, out);
        } else {
            session_panels::float(&ctx, &p, state, session, window, out);
        }
    }
    let within = Rect::from_min_max(pos2(stage_rect.left(), window.top()), stage_rect.max);
    session_toolbar::show(ui, state, session, window, within, &mut reveal, out);
    let floats = panel && window.width() < DOCKS;
    let area = if floats {
        // Beside the panel rather than over it.
        Rect::from_min_max(
            window.min,
            pos2(window.right() - PANEL_WIDTH, window.bottom()),
        )
    } else {
        within
    };
    banners::show(&ctx, &p, state, area, reveal.clear_of(area), out);
    reveal.panel_focused =
        panel && !reveal.focused && ctx.memory(|m| m.focused().is_some_and(|id| id != stage_id));
    reveal.store(&ctx, session);
}

/// The remote picture and the input that goes to it. Returns the id it is
/// known by.
fn stage(
    ui: &mut Ui,
    state: &AppState,
    session: &SessionUi,
    rect: Rect,
    grabbed: bool,
    out: &mut Vec<Action>,
) -> Id {
    // A fixed id: going fullscreen lays the screen out differently, and a key
    // held across that still has to be lifted by the same forwarder.
    let response = ui.interact(rect, Id::new(STAGE), Sense::click_and_drag());
    let id = response.id;
    let (picture, panned) = match session.frame.as_ref() {
        Some((texture, size)) => {
            let (picture, panned) = place_picture(ui, session, rect, *size, &response);
            // Clipped, because at its original size it reaches past the stage.
            ui.painter_at(rect).image(
                texture.id(),
                picture,
                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                Color32::WHITE,
            );
            (picture, panned)
        }
        None => {
            starting(ui, state, session, rect, out);
            (rect, false)
        }
    };
    let cursor = match (Hold::of(session), &session.frame) {
        (None, Some(_)) => egui::CursorIcon::Crosshair,
        // It will be back in a moment, unlike the others.
        (Some(Hold::PersonThere(_)), Some(_)) => egui::CursorIcon::NotAllowed,
        _ => egui::CursorIcon::Default,
    };
    let response = response.on_hover_cursor(cursor);
    session_displays::switching(ui, &Palette::DARK, session, rect, picture);
    if state.saved.follow_displays && session.frame.is_some() {
        session_displays::follow(ui, session, picture, &response, out);
    }
    forward_input(
        ui, state, session, rect, picture, panned, &response, grabbed, out,
    );
    id
}

/// What there is to see before the first picture: the two screens, on their
/// way over each other.
fn starting(
    ui: &mut Ui,
    state: &AppState,
    session: &SessionUi,
    stage: Rect,
    out: &mut Vec<Action>,
) {
    let p = Palette::DARK;
    let id = Id::new(("remu-starting", session.remote, session.opened_at));
    let there = !appeared(ui.ctx(), id);
    let gap = 0.4 * (1.0 - ease(ui.ctx(), id.with("gap"), there, motion::SCREEN));
    centred(ui, id.with("height"), stage, 520.0, |ui| {
        let name = session.remote_name().unwrap_or_default();
        screen_pair(ui, &p, p.stage, Some(session.remote), name, gap);
        ui.add_space(24.0);
        let remote = session.remote_label();
        text(ui, Face::Title, p.text, format!("Connecting to {remote}"));
        ui.add_space(2.0);
        let what = if session.channels_open {
            "Waiting for the first picture"
        } else if state.link == crate::state::LinkStatus::Asking {
            "Waiting to be let in"
        } else {
            "Setting up the connection"
        };
        text(ui, Face::Body, p.text_2, what);
        ui.add_space(20.0);
        let [end] = button_row(ui, &p, [Button::end("End").name("End the session")]);
        if end.clicked() {
            end_session(session, out);
        }
    });
}

/// Where the picture goes, after this frame's panning.
///
/// While controlling, the pointer near an edge pans; the wheel and the buttons
/// belong to the host. While only watching they are free, so the picture can
/// be dragged and scrolled.
fn place_picture(
    ui: &egui::Ui,
    session: &SessionUi,
    stage: Rect,
    size: [u32; 2],
    response: &egui::Response,
) -> (Rect, bool) {
    let id = egui::Id::new("remu-stage-pan");
    let ppp = ui.ctx().pixels_per_point();
    let kept = ui.data(|d| d.get_temp::<Vec2>(id)).unwrap_or_default();
    let before = stage_view::place(stage, size, ppp, session.view_mode, kept);
    if session.view_mode == ViewMode::Fit || !stage_view::overflows(stage, before) {
        return (before, false);
    }

    let by = if session.view_only {
        let scrolled = if response.contains_pointer() {
            ui.input(|i| i.smooth_scroll_delta())
        } else {
            Vec2::ZERO
        };
        response.drag_delta() + scrolled
    } else if response.contains_pointer() || response.is_pointer_button_down_on() {
        let (pointer, dt, focused) = ui.input(|i| (i.pointer.hover_pos(), i.stable_dt, i.focused));
        pointer
            .filter(|_| focused)
            .map_or(Vec2::ZERO, |p| stage_view::edge_pan(stage, p, dt))
    } else {
        Vec2::ZERO
    };

    let pan = stage_view::clamp_pan(stage, before.size(), kept + by);
    ui.data_mut(|d| d.insert_temp(id, pan));
    let after = stage_view::place(stage, size, ppp, session.view_mode, pan);
    let panned = after != before;
    if panned {
        ui.ctx().request_repaint();
    }
    (after, panned)
}

/// Shown while files are dragged over the window: what dropping them will do.
fn drop_overlay(ui: &Ui, p: &Palette, session: &SessionUi, stage: Rect) {
    let painter = ui.painter();
    painter.rect(
        stage,
        0.0,
        p.soft.gamma_multiply(0.9),
        Stroke::new(2.0, p.link),
        StrokeKind::Inside,
    );
    let (note, ink) = match can_send_files(session) {
        Ok(()) => (
            format!("Drop to send to {}", session.remote_label()),
            p.text,
        ),
        Err(why) => (why.to_owned(), p.warn),
    };
    let at = stage.center();
    icon(
        painter,
        at - vec2(0.0, 26.0),
        icons::FILE_ARROW_UP,
        40.0,
        ink,
    );
    let galley = Face::Title.line_galley(ui.ctx(), &note, ink, stage.width() - 40.0);
    painter.galley(at + vec2(-galley.size().x / 2.0, 10.0), galley, ink);
}

/// Whether this desk can send files now, and if not, why not.
///
/// A controller knows what the host allows. A host sending to its controller
/// finds out from the answer, since each side decides for itself what it
/// takes.
pub(super) fn can_send_files(session: &SessionUi) -> Result<(), &'static str> {
    if !session.channels_open {
        return Err("Available once connected");
    }
    if session.role_is_controller && !session.permissions.files {
        return Err("The other desk has files switched off");
    }
    Ok(())
}

/// Turns this frame's egui input into remote input events.
///
/// Three gates, all of which have to hold: only a controller sends anything,
/// only a host that permits input receives it, and the keyboard is only
/// forwarded when no local text field has focus — otherwise typing a chat
/// message would also type it on the remote machine.
#[allow(clippy::too_many_arguments)]
fn forward_input(
    ui: &egui::Ui,
    state: &AppState,
    session: &SessionUi,
    stage: Rect,
    picture: Rect,
    panned: bool,
    response: &egui::Response,
    grabbed: bool,
    out: &mut Vec<Action>,
) {
    if session.view_only {
        let released = with_forwarder(ui.ctx(), session, InputForwarder::suspend);
        ui.memory_mut(|m| m.surrender_focus(response.id));
        send(session, released, out);
        return;
    }

    // An open menu takes the keyboard, and pressing the picture gives it back
    // from whatever button Tab had reached meanwhile.
    let menu = egui::Popup::is_any_open(ui.ctx());
    let pressed = response.is_pointer_button_down_on();
    let focused = ui.memory(|m| m.focused());
    let keyboard =
        !menu && !grabbed && (pressed || keyboard_is_ours(session.panel, focused, response.id));
    hold_keyboard_focus(ui, response, keyboard);

    let (events, pointer) = ui.input(|i| (i.events.clone(), i.pointer.hover_pos()));
    // Whether the *stage* owns the pointer, not merely whether the pointer is
    // inside its rectangle: `contains_pointer` is false when another layer — a
    // popup, a tooltip, anything drawn over the video — covers it, and a click
    // there is handled locally. Gating on the rectangle alone sent that click
    // to the remote desktop as well. `is_pointer_button_down_on` keeps a drag
    // that started on the stage alive after it wanders off.
    let owns_pointer = response.contains_pointer() || response.is_pointer_button_down_on();

    let frame = widgets::StageInput {
        stage,
        picture,
        pointer,
        owns_pointer,
        keyboard,
        keymap: Keymap::between(here(state), session.host_os, state.saved.match_shortcuts),
    };
    let translated = with_forwarder(ui.ctx(), session, |forwarder| {
        let mut sent = forwarder.hold_back(Hold::of(session));
        sent.extend(forwarder.translate(frame, &events));
        if let (true, true, Some(pointer)) = (panned, owns_pointer, pointer) {
            sent.extend(forwarder.follow(picture, pointer));
        }
        sent
    });
    send(session, translated, out);
}

/// Does something with what this window pressed on the host and still has to
/// lift.
///
/// That has to be remembered between frames, and the view is handed nothing
/// mutable, so it rides in egui's memory. Together with the session it belongs
/// to: whatever the last one held is not down in this one.
fn with_forwarder<T>(
    ctx: &egui::Context,
    session: &SessionUi,
    act: impl FnOnce(&mut InputForwarder) -> T,
) -> T {
    type Kept = (Option<std::time::Instant>, InputForwarder);
    let id = Id::new(STAGE).with("remu-input-forwarder");
    let kept: Option<Kept> = ctx.data(|d| d.get_temp(id));
    let mut forwarder = kept
        .filter(|(since, _)| *since == session.opened_at)
        .map_or_else(InputForwarder::default, |(_, forwarder)| forwarder);
    let done = act(&mut forwarder);
    ctx.data_mut(|d| d.insert_temp(id, (session.opened_at, forwarder)));
    done
}

/// Has the host let go of everything before something this window does by
/// itself. Said through what remembers it, or a Ctrl held on through this
/// would still count as down there.
pub(super) fn let_go(ctx: &egui::Context, session: &SessionUi, out: &mut Vec<Action>) {
    let released = with_forwarder(ctx, session, InputForwarder::let_go);
    send(session, released, out);
}

/// Passes on what the host may have.
///
/// Held back while the host refuses input, while the person there is using it,
/// while a display switch is under way, and on a display the host cannot place
/// input on.
fn send(session: &SessionUi, sent: Vec<Sent>, out: &mut Vec<Action>) {
    out.extend(sent.into_iter().filter_map(|sent| {
        match sent {
            Sent::Input(event) => session.sends(&event).then_some(Action::RemoteInput(event)),
            Sent::Paste { text, keys } => session
                .input_reaches_host()
                .then_some(Action::Paste { text, keys }),
        }
    }));
}

/// The system this window is on.
fn here(state: &AppState) -> DeskOs {
    match state.platform.as_str() {
        "macos" => DeskOs::Macos,
        "windows" => DeskOs::Windows,
        "linux" => DeskOs::Linux,
        _ => DeskOs::Other,
    }
}

/// Keeps egui's keyboard focus on the stage while the keyboard is the host's.
///
/// With nothing focused, egui takes Tab and the arrow keys as moving focus to
/// the toolbar's buttons. That stopped the forwarding, since a focused widget
/// is a local typing surface, and left the next Space or Enter pressing the
/// button it had landed on. "End" is one of them.
fn hold_keyboard_focus(ui: &egui::Ui, stage: &egui::Response, keyboard: bool) {
    ui.memory_mut(|m| {
        if !keyboard {
            m.surrender_focus(stage.id);
            return;
        }
        if !m.has_focus(stage.id) {
            m.request_focus(stage.id);
        }
        m.set_focus_lock_filter(
            stage.id,
            egui::EventFilter {
                tab: true,
                horizontal_arrows: true,
                vertical_arrows: true,
                escape: true,
            },
        );
    });
}

/// Whether this frame's keystrokes belong to the remote machine or to us.
///
/// Anything here with the keyboard keeps it, and pressing the picture takes
/// it back. With nothing focused it is the picture's too, but not beside an
/// open chat: a click on Send leaves nothing focused, and the next message
/// would be typed on the other machine.
fn keyboard_is_ours(panel: SidePanel, focused: Option<Id>, stage: Id) -> bool {
    match focused {
        Some(widget) => widget == stage,
        None => panel != SidePanel::Chat,
    }
}

/// Ends the session, releasing the host first.
///
/// Tearing the session down stops input forwarding for good, so any key or
/// button we pressed on the host has to come up now — after this there is no
/// channel left to lift it on, and the host would hold it until a human pressed
/// it locally.
pub(super) fn end_session(session: &SessionUi, out: &mut Vec<Action>) {
    if session.role_is_controller {
        out.push(Action::RemoteInput(InputEvent::ReleaseAll));
    }
    out.push(Action::EndSession);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{TransferPhase, TransferRow};
    use crate::views::session_toolbar::set_view_only;
    use crate::views::test_support::{click_in, files_session, peer, populated, with_displays};
    use egui::Pos2;
    use egui_kittest::kittest::Queryable;
    use std::path::PathBuf;
    use uuid::Uuid;

    fn controller_state() -> AppState {
        AppState {
            session: Some(SessionUi::new(peer(987_654_321), true)),
            ..AppState::default()
        }
    }

    #[test]
    fn draws_against_a_default_and_a_populated_state() {
        for state in [AppState::default(), populated(), controller_state()] {
            let mut out = Vec::new();
            egui::__run_test_ui(|ui| show(ui, &state, &mut out));
        }
    }

    #[test]
    fn draws_the_host_side_without_a_frame() {
        let state = AppState {
            session: Some(SessionUi::new(peer(987_654_321), false)),
            ..AppState::default()
        };
        let mut out = Vec::new();
        egui::__run_test_ui(|ui| show(ui, &state, &mut out));
        assert!(
            !out.iter().any(|a| matches!(a, Action::RemoteInput(_))),
            "a host must never forward input to its controller: {out:?}"
        );
    }

    #[test]
    fn a_missing_session_draws_a_notice_instead_of_panicking() {
        let state = AppState::default();
        assert!(state.session.is_none());
        let mut out = Vec::new();
        egui::__run_test_ui(|ui| show(ui, &state, &mut out));
        assert!(out.is_empty());
    }

    /// One real egui frame of the session view, so the pointer gating and the
    /// forwarder's memory are exercised the way the app exercises them.
    fn run_frame(ctx: &egui::Context, state: &AppState, events: Vec<egui::Event>) -> Vec<Action> {
        run_frame_under(ctx, state, events, false)
    }

    /// `overlay` puts an interactive `Area` over the middle of the video, the
    /// way a popup or a tooltip does.
    fn run_frame_under(
        ctx: &egui::Context,
        state: &AppState,
        events: Vec<egui::Event>,
        overlay: bool,
    ) -> Vec<Action> {
        let mut out = Vec::new();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 600.0))),
            focused: true,
            events,
            ..Default::default()
        };
        // `run_ui` may run several passes; only the last one's actions are the
        // frame's actions.
        let _ = ctx.run_ui(input, |ui| {
            out.clear();
            show(ui, state, &mut out);
            if overlay {
                egui::Area::new(egui::Id::new("test-overlay"))
                    .fixed_pos(pos2(300.0, 150.0))
                    .show(ui.ctx(), |ui| {
                        let (rect, _) = ui.allocate_exact_size(vec2(200.0, 120.0), Sense::click());
                        ui.painter().rect_filled(rect, 0.0, Color32::RED);
                    });
            }
        });
        out
    }

    fn press(pos: Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        }
    }

    #[test]
    fn a_release_outside_the_stage_still_lifts_the_button_on_the_host() {
        // The whole path, not just the translator: press on the video, drag off
        // it, release. Dropping the release left the button down on the host.
        let state = controller_state();
        let ctx = egui::Context::default();
        let inside = pos2(400.0, 200.0);
        let outside = pos2(2000.0, 2000.0);

        run_frame(&ctx, &state, Vec::new());
        let down = run_frame(
            &ctx,
            &state,
            vec![egui::Event::PointerMoved(inside), press(inside, true)],
        );
        assert!(
            down.iter()
                .any(|a| matches!(a, Action::RemoteInput(InputEvent::MouseDown { .. }))),
            "the press should reach the host: {down:?}"
        );

        let up = run_frame(
            &ctx,
            &state,
            vec![egui::Event::PointerMoved(outside), press(outside, false)],
        );
        assert!(
            up.iter()
                .any(|a| matches!(a, Action::RemoteInput(InputEvent::MouseUp { .. }))),
            "and so should the release, or the button sticks: {up:?}"
        );
    }

    #[test]
    fn a_click_on_a_layer_drawn_over_the_video_is_not_forwarded() {
        // Gating on the stage rectangle alone sent a click on a popup, a
        // tooltip or any other overlay to the remote desktop as well as to the
        // thing the user actually clicked.
        let state = controller_state();
        let ctx = egui::Context::default();
        let over = pos2(400.0, 200.0);

        run_frame_under(&ctx, &state, Vec::new(), true);
        run_frame_under(&ctx, &state, vec![egui::Event::PointerMoved(over)], true);
        let out = run_frame_under(
            &ctx,
            &state,
            vec![egui::Event::PointerMoved(over), press(over, true)],
            true,
        );
        assert!(
            !out.iter()
                .any(|a| matches!(a, Action::RemoteInput(InputEvent::MouseDown { .. }))),
            "the overlay owns this click: {out:?}"
        );
    }

    #[test]
    fn a_paste_into_the_remote_carries_the_text_and_the_whole_shortcut() {
        let state = controller_state();
        let ctx = egui::Context::default();
        run_frame(&ctx, &state, Vec::new());
        let out = run_frame(&ctx, &state, vec![egui::Event::Paste("from here".into())]);
        let [Action::Paste { text, keys }] = out.as_slice() else {
            panic!("one paste and nothing beside it: {out:?}");
        };
        assert_eq!(text.as_deref(), Some("from here"));
        assert!(
            matches!(
                keys.as_slice(),
                [
                    InputEvent::KeyDown { .. },
                    InputEvent::KeyDown {
                        code: remu_proto::KeyCode::V,
                        ..
                    },
                    InputEvent::KeyUp {
                        code: remu_proto::KeyCode::V,
                        ..
                    },
                    InputEvent::KeyUp { .. },
                ]
            ),
            "{keys:?}"
        );
    }

    #[test]
    fn a_paste_into_the_chat_box_offers_nothing_to_the_host() {
        let mut state = controller_state();
        if let Some(session) = state.session.as_mut() {
            session.panel = SidePanel::Chat;
        }
        let ctx = egui::Context::default();
        run_frame(&ctx, &state, Vec::new());
        let out = run_frame(&ctx, &state, vec![egui::Event::Paste("a secret".into())]);
        assert!(
            !out.iter().any(|a| matches!(a, Action::Paste { .. })),
            "text pasted locally must not be sent anywhere: {out:?}"
        );
    }

    fn key(key: egui::Key, pressed: bool) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::default(),
        }
    }

    fn inputs(out: &[Action]) -> Vec<&InputEvent> {
        out.iter()
            .filter_map(|a| match a {
                Action::RemoteInput(event) => Some(event),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn tab_and_the_arrows_go_to_the_host_and_the_keys_after_them_do_too() {
        let state = controller_state();
        let ctx = egui::Context::default();
        run_frame(&ctx, &state, Vec::new());
        run_frame(&ctx, &state, Vec::new());
        for k in [
            egui::Key::Tab,
            egui::Key::ArrowDown,
            egui::Key::Escape,
            egui::Key::Space,
            egui::Key::Enter,
        ] {
            let down = run_frame(&ctx, &state, vec![key(k, true)]);
            assert!(
                matches!(inputs(&down).as_slice(), [InputEvent::KeyDown { .. }]),
                "{k:?}: {down:?}"
            );
            let up = run_frame(&ctx, &state, vec![key(k, false)]);
            assert!(
                matches!(inputs(&up).as_slice(), [InputEvent::KeyUp { .. }]),
                "{k:?}: {up:?}"
            );
            assert!(
                !down
                    .iter()
                    .chain(&up)
                    .any(|a| matches!(a, Action::EndSession)),
                "a key meant for the host pressed a button here"
            );
        }
    }

    #[test]
    fn view_only_forwards_nothing_at_all() {
        let mut state = controller_state();
        if let Some(session) = state.session.as_mut() {
            session.view_only = true;
        }
        let ctx = egui::Context::default();
        let inside = pos2(400.0, 200.0);
        run_frame(&ctx, &state, Vec::new());
        let out = run_frame(
            &ctx,
            &state,
            vec![
                egui::Event::PointerMoved(inside),
                press(inside, true),
                key(egui::Key::A, true),
                egui::Event::Text("a".into()),
                egui::Event::Paste("a secret".into()),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Line,
                    delta: vec2(0.0, 3.0),
                    phase: egui::TouchPhase::Move,
                    modifiers: egui::Modifiers::default(),
                },
            ],
        );
        assert!(out.is_empty(), "{out:?}");
    }

    #[test]
    fn turning_view_only_on_lifts_what_is_held_and_its_late_release_is_not_sent() {
        let mut state = controller_state();
        let ctx = egui::Context::default();
        let inside = pos2(400.0, 200.0);
        run_frame(&ctx, &state, Vec::new());
        run_frame(&ctx, &state, Vec::new());
        run_frame(
            &ctx,
            &state,
            vec![
                key(egui::Key::ShiftLeft, true),
                egui::Event::PointerMoved(inside),
                press(inside, true),
            ],
        );

        let mut asked = Vec::new();
        set_view_only(true, &mut asked);
        assert_eq!(
            asked,
            vec![
                Action::RemoteInput(InputEvent::ReleaseAll),
                Action::SetViewOnly(true)
            ],
            "released in the same frame, before anything is held back"
        );

        if let Some(session) = state.session.as_mut() {
            session.view_only = true;
        }
        run_frame(&ctx, &state, Vec::new());
        if let Some(session) = state.session.as_mut() {
            session.view_only = false;
        }
        run_frame(&ctx, &state, Vec::new());
        let late = run_frame(
            &ctx,
            &state,
            vec![key(egui::Key::ShiftLeft, false), press(inside, false)],
        );
        assert!(inputs(&late).is_empty(), "{late:?}");
    }

    /// A session showing a picture larger than the 900 by 600 test window.
    fn large_picture(ctx: &egui::Context, view_only: bool) -> AppState {
        let mut state = controller_state();
        let texture = ctx.load_texture(
            "test-frame",
            egui::ColorImage::filled([4, 4], Color32::GRAY),
            egui::TextureOptions::default(),
        );
        if let Some(session) = state.session.as_mut() {
            session.view_only = view_only;
            session.view_mode = ViewMode::Original;
            session.frame = Some((texture, [3000, 2000]));
        }
        state
    }

    fn last_position(out: &[Action]) -> Option<(f32, f32)> {
        inputs(out).iter().rev().find_map(|event| match event {
            InputEvent::MouseMove { x, y }
            | InputEvent::MouseDown { x, y, .. }
            | InputEvent::MouseUp { x, y, .. } => Some((*x, *y)),
            _ => None,
        })
    }

    #[test]
    fn resting_on_an_edge_at_original_size_pans_and_the_hosts_cursor_follows() {
        let ctx = egui::Context::default();
        let state = large_picture(&ctx, false);
        run_frame(&ctx, &state, Vec::new());
        let right = pos2(898.0, 280.0);
        let first = last_position(&run_frame(
            &ctx,
            &state,
            vec![egui::Event::PointerMoved(right)],
        ))
        .expect("the move is sent");
        let mut at = first;
        for _ in 0..200 {
            if let Some(moved) = last_position(&run_frame(&ctx, &state, Vec::new())) {
                assert!(moved.0 >= at.0, "{moved:?} after {at:?}");
                at = moved;
            }
        }
        assert!(first.0 < 0.7, "{first:?}");
        assert!(at.0 > 0.99, "the far edge is reachable: {at:?}");
    }

    #[test]
    fn dragging_moves_the_picture_only_while_nothing_is_being_controlled() {
        let ctx = egui::Context::default();
        let state = large_picture(&ctx, true);
        let (from, to) = (pos2(450.0, 280.0), pos2(350.0, 280.0));
        run_frame(&ctx, &state, Vec::new());
        run_frame(&ctx, &state, vec![egui::Event::PointerMoved(from)]);
        let mut sent = run_frame(&ctx, &state, vec![press(from, true)]);
        sent.extend(run_frame(&ctx, &state, vec![egui::Event::PointerMoved(to)]));
        sent.extend(run_frame(&ctx, &state, vec![press(to, false)]));
        assert!(sent.is_empty(), "{sent:?}");
        let pan = ctx.data(|d| d.get_temp::<Vec2>(egui::Id::new("remu-stage-pan")));
        assert_eq!(pan, Some(vec2(-100.0, 0.0)));
    }

    #[test]
    fn pushing_against_an_edge_shows_what_stands_there_only_for_who_asked_for_it() {
        let bounds = |x| {
            Some(remu_proto::DisplayBounds {
                x,
                y: 0,
                width: 1500,
                height: 1000,
            })
        };
        for (follows, side, wanted) in [
            (true, 898.0, Some("display:2")),
            (true, 1.0, None),
            (false, 898.0, None),
        ] {
            let ctx = egui::Context::default();
            let mut state = large_picture(&ctx, false);
            state.saved.follow_displays = follows;
            state.fullscreen = true;
            let session = state.session.as_mut().unwrap();
            session.view_mode = ViewMode::Fit;
            let list = with_displays().displays;
            session.apply_display_list(list[..2].to_vec(), "display:1".into());
            session.displays[0].bounds = bounds(0);
            session.displays[1].bounds = bounds(1500);
            run_frame(&ctx, &state, Vec::new());
            let at = egui::Event::PointerMoved(pos2(side, 300.0));
            let mut out = run_frame(&ctx, &state, vec![at]);
            for _ in 0..60 {
                out.extend(run_frame(&ctx, &state, Vec::new()));
            }
            let asked: Vec<_> = out
                .iter()
                .filter_map(|a| match a {
                    Action::SwitchDisplay(id) => Some(id.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(asked, Vec::from_iter(wanted), "{follows} at {side}");
        }
    }

    #[test]
    fn fullscreen_fills_the_window_and_maps_the_pointer_to_it() {
        let ctx = egui::Context::default();
        let mut state = large_picture(&ctx, false);
        state.route = crate::state::Route::Session;
        state.fullscreen = true;
        if let Some(session) = state.session.as_mut() {
            session.view_mode = ViewMode::Fit;
        }
        assert!(state.fullscreen);
        run_frame(&ctx, &state, Vec::new());
        let at = last_position(&run_frame(
            &ctx,
            &state,
            vec![egui::Event::PointerMoved(pos2(225.0, 450.0))],
        ))
        .expect("the move is sent");
        // 3000 by 2000 fits 900 by 600 exactly, less the test Ui's margin.
        assert!(
            (at.0 - 0.25).abs() < 0.01 && (at.1 - 0.75).abs() < 0.01,
            "{at:?}"
        );
    }

    #[test]
    fn ending_the_session_releases_the_host_first() {
        // The teardown is the last chance to lift anything we pressed on the
        // host: after it there is no channel left to send a release on.
        let state = controller_state();
        let session = state.session.as_ref().expect("controller session");
        let mut out = Vec::new();
        end_session(session, &mut out);
        assert_eq!(
            out.first(),
            Some(&Action::RemoteInput(InputEvent::ReleaseAll)),
            "release must come before the session goes away: {out:?}"
        );
        assert!(matches!(out.last(), Some(Action::EndSession)), "{out:?}");
    }

    #[test]
    fn a_host_ending_a_session_forwards_nothing() {
        let session = SessionUi::new(peer(987_654_321), false);
        let mut out = Vec::new();
        end_session(&session, &mut out);
        assert_eq!(out, vec![Action::EndSession]);
    }

    #[test]
    fn whatever_has_the_keyboard_here_keeps_it_until_the_picture_is_pressed() {
        let stage = Id::new(STAGE);
        let field = Some(Id::new("a text field"));
        for panel in [SidePanel::None, SidePanel::Files, SidePanel::Chat] {
            assert!(keyboard_is_ours(panel, Some(stage), stage));
            assert!(!keyboard_is_ours(panel, field, stage));
        }
        assert!(keyboard_is_ours(SidePanel::None, None, stage));
        assert!(keyboard_is_ours(SidePanel::Files, None, stage));
        assert!(
            !keyboard_is_ours(SidePanel::Chat, None, stage),
            "the next message would be typed on the other machine"
        );
    }

    #[test]
    fn pressing_the_picture_beside_an_open_chat_gives_the_other_desk_the_keyboard() {
        let mut state = controller_state();
        if let Some(session) = state.session.as_mut() {
            session.panel = SidePanel::Chat;
            session.channels_open = true;
        }
        let ctx = egui::Context::default();
        for _ in 0..3 {
            run_frame(&ctx, &state, Vec::new());
        }
        let typed = run_frame(&ctx, &state, vec![key(egui::Key::Enter, true)]);
        assert!(inputs(&typed).is_empty(), "the chat has it: {typed:?}");
        run_frame(&ctx, &state, vec![key(egui::Key::Enter, false)]);

        let at = pos2(200.0, 300.0);
        run_frame(&ctx, &state, vec![egui::Event::PointerMoved(at)]);
        run_frame(&ctx, &state, vec![press(at, true)]);
        run_frame(&ctx, &state, vec![press(at, false)]);
        run_frame(&ctx, &state, Vec::new());
        for k in [egui::Key::Enter, egui::Key::Escape, egui::Key::Tab] {
            let typed = run_frame(&ctx, &state, vec![key(k, true)]);
            assert!(
                matches!(inputs(&typed).as_slice(), [InputEvent::KeyDown { .. }]),
                "{k:?}: {typed:?}"
            );
            assert!(
                !typed.iter().any(|a| matches!(a, Action::SetPanel(_))),
                "Escape belongs to the other desk now: {typed:?}"
            );
            run_frame(&ctx, &state, vec![key(k, false)]);
        }
    }

    #[test]
    fn typing_goes_on_reaching_the_host_after_a_click_on_the_toolbar() {
        let mut state = controller_state();
        if let Some(session) = state.session.as_mut() {
            session.channels_open = true;
            session.pinned = true;
        }
        let ctx = egui::Context::default();
        for _ in 0..40 {
            run_frame(&ctx, &state, Vec::new());
        }
        // Across the whole toolbar, whatever is where: some of these are
        // buttons, and none of them may keep the keyboard.
        for x in (60..860).step_by(40) {
            let at = pos2(x as f32, 60.0);
            run_frame(&ctx, &state, vec![egui::Event::PointerMoved(at)]);
            run_frame(&ctx, &state, vec![press(at, true)]);
            run_frame(&ctx, &state, vec![press(at, false)]);
            // A menu it opened is closed by a click beside it.
            let beside = pos2(450.0, 560.0);
            run_frame(&ctx, &state, vec![egui::Event::PointerMoved(beside)]);
            run_frame(&ctx, &state, vec![press(beside, true)]);
            run_frame(&ctx, &state, vec![press(beside, false)]);
            run_frame(&ctx, &state, Vec::new());
            let typed = run_frame(&ctx, &state, vec![key(egui::Key::Enter, true)]);
            assert!(
                matches!(inputs(&typed).as_slice(), [InputEvent::KeyDown { .. }]),
                "after a click at {x}: {typed:?}"
            );
            run_frame(&ctx, &state, vec![key(egui::Key::Enter, false)]);
        }
    }

    #[test]
    fn the_files_panel_draws_a_row_in_every_phase_for_both_roles() {
        for controller in [true, false] {
            let state = files_session(controller);
            let mut out = Vec::new();
            egui::__run_test_ui(|ui| show(ui, &state, &mut out));
            if !controller {
                assert!(
                    !out.iter().any(|a| matches!(a, Action::RemoteInput(_))),
                    "a host forwards nothing: {out:?}"
                );
            }
        }
    }

    fn row(phase: TransferPhase, outgoing: bool) -> TransferRow {
        TransferRow {
            transfer_id: Uuid::from_u128(42),
            name: "report.pdf".into(),
            size: 2_048,
            transferred: 1_024,
            outgoing,
            phase,
        }
    }

    /// The host's side, which draws a still card rather than the controller's
    /// spinner, so a harness can settle.
    fn one_row_state(phase: TransferPhase, outgoing: bool) -> AppState {
        let mut session = SessionUi::new(peer(987_654_321), false);
        session.channels_open = true;
        session.panel = SidePanel::Files;
        session.transfers.push(row(phase, outgoing));
        AppState {
            session: Some(session),
            ..AppState::default()
        }
    }

    /// Every action pushed from the click on, across however many frames the
    /// harness runs to settle.
    fn click(state: AppState, label: &str) -> Vec<Action> {
        let mut harness = egui_kittest::Harness::builder()
            .with_size(vec2(1100.0, 700.0))
            .build_ui_state(
                |ui, (state, out): &mut (AppState, Vec<Action>)| show(ui, state, out),
                (state, Vec::new()),
            );
        harness.state_mut().1.clear();
        harness.get_by_label(label).click();
        harness.run();
        harness.state().1.clone()
    }

    #[test]
    fn clicking_cancel_on_a_moving_transfer_asks_to_cancel_that_transfer() {
        let out = click(one_row_state(TransferPhase::Active, true), "Cancel");
        assert_eq!(out, vec![Action::CancelTransfer(Uuid::from_u128(42))]);
    }

    #[test]
    fn accepting_an_offer_asks_for_that_transfer_by_id() {
        let accept = click(one_row_state(TransferPhase::Offered, false), "Accept");
        assert_eq!(accept, vec![Action::AcceptFile(Uuid::from_u128(42))]);
        let decline = click(one_row_state(TransferPhase::Offered, false), "Decline");
        assert_eq!(decline, vec![Action::DeclineFile(Uuid::from_u128(42))]);
    }

    fn with_files(
        ctx: &egui::Context,
        state: &AppState,
        dropped: Vec<egui::DroppedFile>,
    ) -> Vec<Action> {
        let mut out = Vec::new();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 600.0))),
            focused: true,
            dropped_files: dropped,
            ..Default::default()
        };
        let _ = ctx.run_ui(input, |ui| {
            out.clear();
            show(ui, state, &mut out);
        });
        out
    }

    #[test]
    fn files_dropped_on_the_session_are_offered_to_the_shell() {
        let state = one_row_state(TransferPhase::Sent, true);
        let ctx = egui::Context::default();
        // The first frame may be laid out twice, and only the first of the two
        // sees what was dropped.
        with_files(&ctx, &state, Vec::new());
        let path = PathBuf::from("/home/ana/notes.txt");
        let out = with_files(
            &ctx,
            &state,
            vec![egui::DroppedFile {
                path: Some(path.clone()),
                ..Default::default()
            }],
        );
        assert!(out.contains(&Action::SendFiles(vec![path])), "{out:?}");

        // The web backend hands over bytes with no path, which cannot be sent.
        let out = with_files(
            &ctx,
            &state,
            vec![egui::DroppedFile {
                name: "notes.txt".into(),
                ..Default::default()
            }],
        );
        assert!(
            !out.iter().any(|a| matches!(a, Action::SendFiles(_))),
            "{out:?}"
        );
    }

    #[test]
    fn send_files_is_disabled_until_the_channels_open_and_when_the_host_refuses_files() {
        let mut session = SessionUi::new(peer(987_654_321), true);
        assert!(can_send_files(&session).is_err(), "still connecting");
        session.channels_open = true;
        assert_eq!(can_send_files(&session), Ok(()));
        session.permissions.files = false;
        assert!(can_send_files(&session).is_err(), "the host refuses files");

        let mut host = SessionUi::new(peer(987_654_321), false);
        host.channels_open = true;
        host.permissions.files = false;
        assert_eq!(
            can_send_files(&host),
            Ok(()),
            "the controller decides what it takes, not the host's own setting"
        );
    }

    #[test]
    fn a_pending_offer_is_counted_on_the_files_button_of_both_desks() {
        for (controller, label) in [(true, "Files, 1 to look at"), (false, "Files (1)")] {
            let mut state = one_row_state(TransferPhase::Offered, false);
            if let Some(session) = state.session.as_mut() {
                session.role_is_controller = controller;
                session.pinned = true;
                session.panel = SidePanel::Chat;
            }
            click_in(vec2(1100.0, 700.0), state, show, |harness| {
                assert!(harness.query_by_label(label).is_some(), "{label}");
            });
        }
    }

    #[test]
    fn a_click_on_the_handle_brings_the_toolbar_and_is_not_forwarded() {
        let state = controller_state();
        let out = click_in(vec2(1100.0, 700.0), state, show, |harness| {
            assert!(harness.query_by_label("Keys").is_none());
            let handle = harness.get_by_label("Show the session toolbar");
            let at = handle.rect().center();
            harness.hover_at(at);
            harness.step();
            harness.drag_at(at);
            harness.step();
            harness.drop_at(at);
            harness.run_steps(20);
            assert!(harness.query_by_label("Keys").is_some());
        });
        assert!(
            !inputs(&out)
                .iter()
                .any(|e| matches!(e, InputEvent::MouseDown { .. } | InputEvent::MouseUp { .. })),
            "{out:?}"
        );
    }

    /// The shortcut as the window system delivers it, and what is held first.
    fn summon(ctx: &egui::Context, state: &AppState) -> Vec<Action> {
        let modifiers = Modifiers {
            alt: true,
            shift: true,
            ctrl: !cfg!(target_os = "macos"),
            mac_cmd: cfg!(target_os = "macos"),
            command: true,
        };
        run_frame(ctx, state, Vec::new());
        run_frame(ctx, state, vec![key(Key::ShiftLeft, true)]);
        run_frame(
            ctx,
            state,
            vec![egui::Event::Key {
                key: Key::M,
                physical_key: Some(Key::M),
                pressed: true,
                repeat: false,
                modifiers,
            }],
        )
    }

    #[test]
    fn the_toolbar_shortcut_stays_here_and_lets_go_of_what_is_held_there() {
        let state = controller_state();
        let ctx = egui::Context::default();
        let out = summon(&ctx, &state);
        assert_eq!(inputs(&out), [&InputEvent::ReleaseAll], "{out:?}");

        let typed = run_frame(&ctx, &state, vec![key(Key::A, true)]);
        assert!(inputs(&typed).is_empty(), "the toolbar has it: {typed:?}");
        run_frame(&ctx, &state, vec![key(Key::A, false)]);
        let escape = run_frame(&ctx, &state, vec![key(Key::Escape, true)]);
        assert!(inputs(&escape).is_empty(), "{escape:?}");
        run_frame(&ctx, &state, vec![key(Key::Escape, false)]);
        run_frame(&ctx, &state, Vec::new());
        let back = run_frame(&ctx, &state, vec![key(Key::A, true)]);
        assert!(
            matches!(inputs(&back).as_slice(), [InputEvent::KeyDown { .. }]),
            "and gives it back: {back:?}"
        );
    }

    #[test]
    fn a_shortcut_held_down_is_pressed_once_and_writes_nothing_there() {
        let state = AppState {
            session: Some(with_displays()),
            ..AppState::default()
        };
        let ctx = egui::Context::default();
        run_frame(&ctx, &state, Vec::new());
        let modifiers = Modifiers {
            alt: true,
            shift: true,
            ctrl: !cfg!(target_os = "macos"),
            mac_cmd: cfg!(target_os = "macos"),
            command: true,
        };
        let down = |k| {
            vec![
                egui::Event::Key {
                    key: k,
                    physical_key: Some(k),
                    pressed: true,
                    repeat: false,
                    modifiers,
                },
                egui::Event::Text("\u{143}".into()),
            ]
        };
        for (k, does) in [
            (Key::F, Action::ToggleFullscreen),
            (Key::N, Action::SwitchDisplay("display:2".into())),
        ] {
            let first = run_frame(&ctx, &state, down(k));
            assert_eq!(first.iter().filter(|a| **a == does).count(), 1, "{first:?}");
            assert!(
                inputs(&first).iter().all(|e| **e == InputEvent::ReleaseAll),
                "{first:?}"
            );
            let held = run_frame(&ctx, &state, down(k));
            assert!(!held.contains(&does), "{held:?}");
            assert!(inputs(&held).is_empty(), "{held:?}");
        }
    }

    #[test]
    fn with_one_display_the_next_one_is_a_key_like_any_other() {
        let state = controller_state();
        let ctx = egui::Context::default();
        run_frame(&ctx, &state, Vec::new());
        run_frame(&ctx, &state, Vec::new());
        let modifiers = Modifiers {
            alt: true,
            shift: true,
            ctrl: !cfg!(target_os = "macos"),
            mac_cmd: cfg!(target_os = "macos"),
            command: true,
        };
        let pressed = egui::Event::Key {
            key: Key::N,
            physical_key: Some(Key::N),
            pressed: true,
            repeat: false,
            modifiers,
        };
        let out = run_frame(&ctx, &state, vec![pressed]);
        // After the modifiers it was pressed with.
        let sent = inputs(&out);
        assert!(
            matches!(
                sent.last(),
                Some(InputEvent::KeyDown {
                    code: remu_proto::KeyCode::N,
                    ..
                })
            ),
            "{out:?}"
        );
    }

    #[test]
    fn escape_closes_the_chat_and_is_not_sent() {
        let mut state = controller_state();
        if let Some(session) = state.session.as_mut() {
            session.channels_open = true;
            session.panel = SidePanel::Chat;
        }
        let ctx = egui::Context::default();
        run_frame(&ctx, &state, Vec::new());
        run_frame(&ctx, &state, Vec::new());
        let out = run_frame(&ctx, &state, vec![key(Key::Escape, true)]);
        assert_eq!(out, [Action::SetPanel(SidePanel::None)]);
    }

    #[test]
    fn a_press_on_the_video_is_not_forwarded_while_a_switch_is_pending() {
        let mut session = with_displays();
        session.pending_display = Some(crate::state::PendingSwitch {
            display_id: "display:2".into(),
            since: std::time::Instant::now(),
        });
        let state = AppState {
            session: Some(session),
            ..AppState::default()
        };
        let ctx = egui::Context::default();
        let inside = pos2(400.0, 200.0);
        run_frame(&ctx, &state, Vec::new());
        let out = run_frame(
            &ctx,
            &state,
            vec![egui::Event::PointerMoved(inside), press(inside, true)],
        );
        assert!(
            !out.iter()
                .any(|a| matches!(a, Action::RemoteInput(InputEvent::MouseDown { .. }))),
            "{out:?}"
        );
    }

    /// A key pressed here, with the modifiers the window reports with it.
    fn key_with(key: egui::Key, pressed: bool, modifiers: Modifiers) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat: false,
            modifiers,
        }
    }

    const CTRL: Modifiers = Modifiers {
        ctrl: true,
        command: true,
        ..Modifiers::NONE
    };

    /// The keys that went down there, in order.
    fn pressed_there(out: &[Action]) -> Vec<remu_proto::KeyCode> {
        inputs(out)
            .into_iter()
            .filter_map(|event| match event {
                InputEvent::KeyDown { code, .. } => Some(*code),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_modifier_pressed_while_nothing_gets_there_is_pressed_there_afterwards() {
        use remu_proto::KeyCode;
        type Change = fn(&mut SessionUi);
        let holds: [(Change, Change); 4] = [
            (
                |s| {
                    s.pending_display = Some(crate::state::PendingSwitch {
                        display_id: "display:2".into(),
                        since: std::time::Instant::now(),
                    });
                },
                |s| s.pending_display = None,
            ),
            // Shown there already, and its first picture is still on its way.
            (
                |s| s.awaiting_picture = Some(std::time::Instant::now()),
                SessionUi::picture_arrived,
            ),
            (
                |s| s.permissions.input = false,
                |s| s.permissions.input = true,
            ),
            (
                |s| s.active_display = "display:2".into(),
                |s| s.active_display = "display:1".into(),
            ),
        ];
        for (n, (begin, end)) in holds.into_iter().enumerate() {
            let mut state = AppState {
                session: Some(with_displays()),
                ..AppState::default()
            };
            let ctx = egui::Context::default();
            run_frame(&ctx, &state, Vec::new());
            run_frame(&ctx, &state, Vec::new());
            begin(state.session.as_mut().unwrap());
            assert!(Hold::of(state.session.as_ref().unwrap()).is_some(), "{n}");
            let held = run_frame(&ctx, &state, vec![key_with(Key::ControlLeft, true, CTRL)]);
            assert!(inputs(&held).is_empty(), "{n}: {held:?}");
            run_frame(&ctx, &state, Vec::new());

            end(state.session.as_mut().unwrap());
            let copied = run_frame(&ctx, &state, vec![egui::Event::Copy]);
            assert_eq!(
                pressed_there(&copied),
                [KeyCode::ControlLeft, KeyCode::C],
                "{n}: without Ctrl it types a c over the selection"
            );
            let up = run_frame(
                &ctx,
                &state,
                vec![key_with(Key::ControlLeft, false, Modifiers::NONE)],
            );
            assert!(
                matches!(
                    inputs(&up).as_slice(),
                    [InputEvent::KeyUp {
                        code: KeyCode::ControlLeft,
                        ..
                    }]
                ),
                "{n}: {up:?}"
            );
        }
    }

    #[test]
    fn a_modifier_held_through_this_windows_own_doing_goes_down_there_again() {
        use remu_proto::KeyCode;
        let shortcut = Modifiers {
            alt: true,
            shift: true,
            ctrl: !cfg!(target_os = "macos"),
            mac_cmd: cfg!(target_os = "macos"),
            command: true,
        };
        for letter in [Key::N, Key::F] {
            let mut state = AppState {
                session: Some(with_displays()),
                ..AppState::default()
            };
            let ctx = egui::Context::default();
            run_frame(&ctx, &state, Vec::new());
            run_frame(&ctx, &state, Vec::new());
            let down = run_frame(
                &ctx,
                &state,
                vec![key_with(Key::ShiftLeft, true, Modifiers::SHIFT)],
            );
            assert_eq!(pressed_there(&down), [KeyCode::ShiftLeft]);
            let out = run_frame(&ctx, &state, vec![key_with(letter, true, shortcut)]);
            assert_eq!(inputs(&out), [&InputEvent::ReleaseAll], "{out:?}");
            let switches = out.iter().any(|a| matches!(a, Action::SwitchDisplay(_)));
            assert_eq!(switches, letter == Key::N);

            // The new screen came, and Shift was never let go of.
            state.session.as_mut().unwrap().active_display = "display:3".into();
            let at = pos2(400.0, 300.0);
            let mut click = press(at, true);
            if let egui::Event::PointerButton { modifiers, .. } = &mut click {
                *modifiers = Modifiers::SHIFT;
            }
            let events = vec![egui::Event::PointerMoved(at), click];
            let out = run_frame(&ctx, &state, events);
            assert_eq!(
                pressed_there(&out),
                [KeyCode::ShiftLeft],
                "{letter:?}: a plain click would choose something else: {out:?}"
            );
        }
    }

    #[test]
    fn what_is_held_when_input_stops_getting_there_is_let_go_of_once() {
        let mut state = AppState {
            session: Some(with_displays()),
            ..AppState::default()
        };
        let ctx = egui::Context::default();
        let at = pos2(400.0, 300.0);
        run_frame(&ctx, &state, Vec::new());
        run_frame(&ctx, &state, Vec::new());
        let down = vec![
            key(Key::ArrowDown, true),
            egui::Event::PointerMoved(at),
            press(at, true),
        ];
        run_frame(&ctx, &state, down);

        // The screen shown was unplugged, and what took its place cannot be
        // controlled.
        state.session.as_mut().unwrap().active_display = "display:2".into();
        let out = run_frame(&ctx, &state, Vec::new());
        assert_eq!(inputs(&out), [&InputEvent::ReleaseAll], "{out:?}");
        let out = run_frame(&ctx, &state, vec![key(Key::ArrowDown, true)]);
        assert!(inputs(&out).is_empty(), "{out:?}");

        state.session.as_mut().unwrap().active_display = "display:1".into();
        let events = vec![key(Key::ArrowDown, false), press(at, false)];
        let out = run_frame(&ctx, &state, events);
        assert!(inputs(&out).is_empty(), "already up there: {out:?}");
    }

    #[test]
    fn what_was_held_as_one_session_was_lost_is_not_down_in_the_next() {
        use remu_proto::KeyCode;
        let mut state = controller_state();
        let ctx = egui::Context::default();
        run_frame(&ctx, &state, Vec::new());
        run_frame(&ctx, &state, Vec::new());
        let down = run_frame(&ctx, &state, vec![key_with(Key::ControlLeft, true, CTRL)]);
        assert_eq!(pressed_there(&down), [KeyCode::ControlLeft]);

        let mut next = SessionUi::new(peer(987_654_321), true);
        next.opened_at = Some(std::time::Instant::now());
        state.session = Some(next);
        run_frame(&ctx, &state, Vec::new());
        let out = run_frame(&ctx, &state, vec![key_with(Key::Tab, true, CTRL)]);
        assert_eq!(pressed_there(&out), [KeyCode::ControlLeft, KeyCode::Tab]);
    }

    #[test]
    fn while_the_person_there_has_the_mouse_a_drag_is_let_go_and_no_new_one_begins() {
        let mut state = AppState {
            session: Some(with_displays()),
            ..AppState::default()
        };
        let ctx = egui::Context::default();
        let inside = pos2(400.0, 300.0);
        run_frame(&ctx, &state, Vec::new());
        let events = vec![egui::Event::PointerMoved(inside), press(inside, true)];
        let out = run_frame(&ctx, &state, events);
        assert!(
            out.iter()
                .any(|a| matches!(a, Action::RemoteInput(InputEvent::MouseDown { .. }))),
            "{out:?}"
        );

        if let Some(session) = state.session.as_mut() {
            session.held_by_person = Some(remu_proto::InputDevice::Mouse);
        }
        // The finger comes up over here, and the host has to hear that it did.
        let events = vec![
            egui::Event::PointerMoved(inside + vec2(20.0, 0.0)),
            press(inside + vec2(20.0, 0.0), false),
            press(inside + vec2(20.0, 0.0), true),
        ];
        let out = run_frame(&ctx, &state, events);
        let sent: Vec<_> = out
            .iter()
            .filter(|a| matches!(a, Action::RemoteInput(_)))
            .collect();
        assert!(
            matches!(sent[..], [Action::RemoteInput(InputEvent::MouseUp { .. })]),
            "{out:?}"
        );
    }

    #[test]
    fn the_line_under_the_toolbar_leaves_the_picture_its_pointer() {
        let mut session = with_displays();
        session.active_display = "display:2".into();
        session.pinned = true;
        let state = AppState {
            session: Some(session),
            platform: "windows".into(),
            ..AppState::default()
        };
        let ctx = egui::Context::default();
        // Under the middle of a 52 high toolbar, where the line hangs.
        let on_the_line = pos2(450.0, 64.0);
        for _ in 0..4 {
            run_frame(&ctx, &state, vec![egui::Event::PointerMoved(on_the_line)]);
        }
        let owner = ctx.layer_id_at(on_the_line).map(|layer| layer.order);
        assert_ne!(owner, Some(egui::Order::Foreground), "{owner:?}");
        let on_the_bar = ctx.layer_id_at(pos2(450.0, 20.0)).map(|layer| layer.order);
        assert_eq!(on_the_bar, Some(egui::Order::Foreground));
    }

    #[test]
    fn draws_a_pending_switch_and_a_view_only_display_without_panicking() {
        let mut pending = with_displays();
        pending.pending_display = Some(crate::state::PendingSwitch {
            display_id: "display:2".into(),
            since: std::time::Instant::now(),
        });
        let mut view_only = with_displays();
        view_only.active_display = "display:2".into();
        let mut forbidden = with_displays();
        forbidden.permissions.display_switch = false;
        let mut host = with_displays();
        host.role_is_controller = false;
        for session in [pending, view_only, forbidden, host] {
            let host_side = !session.role_is_controller;
            let state = AppState {
                session: Some(session),
                ..AppState::default()
            };
            let mut out = Vec::new();
            egui::__run_test_ui(|ui| show(ui, &state, &mut out));
            if host_side {
                assert!(!out.iter().any(|a| matches!(a, Action::RemoteInput(_))));
            }
        }
    }
}
