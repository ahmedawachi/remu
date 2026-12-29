//! The live session: the remote picture, the toolbar, chat and files.
//!
//! The stage is painted rather than built from widgets. That is deliberate: the
//! frame, the letterbox bars and the placeholder all have to occupy exactly the
//! rect the pointer is normalized against, and a painter cannot accidentally
//! advance the layout cursor out from under that rect.

use egui::{
    pos2, vec2, Align, Align2, Color32, CornerRadius, FontId, Layout, Pos2, Rect, Sense, Stroke,
    StrokeKind, Vec2,
};
use remu_proto::{DisplayInfo, InputEvent};

use crate::stage_view::{self, ViewMode};
use crate::state::{
    Action, AppState, Edit, LinkStatus, SessionUi, SidePanel, TransferPhase, TransferRow,
};
use crate::theme::{radius, space, Palette, StatusTone};
use crate::views::{ended, session_menus};
use crate::widgets;

const TOOLBAR_HEIGHT: f32 = 34.0;
const PANEL_WIDTH: f32 = 320.0;
/// About what the toolbar's buttons take up.
const CONTROLS_WIDTH: f32 = 420.0;

pub fn show(ui: &mut egui::Ui, state: &AppState, out: &mut Vec<Action>) {
    let palette = &state.palette;
    let Some(session) = state.session.as_ref() else {
        if let Some(ended) = state.ended.as_ref() {
            ended::show(ui, palette, ended, out);
            return;
        }
        widgets::card(palette).show(ui, |ui| {
            widgets::hint(ui, palette, "No session is running.");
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

    if state.immersive() {
        fullscreen(ui, state, session, out);
        return;
    }
    ui.data_mut(|d| d.remove::<Reveal>(egui::Id::new(REVEAL)));

    let full = ui.available_rect_before_wrap();
    let panel_gutter = if session.panel == SidePanel::None {
        0.0
    } else {
        PANEL_WIDTH + space::MD
    };
    let stage_width = (full.width() - panel_gutter).max(160.0);
    let stage_height = (full.height() - TOOLBAR_HEIGHT - space::SM).max(120.0);

    ui.horizontal_top(|ui| {
        ui.allocate_ui_with_layout(
            vec2(stage_width, full.height()),
            Layout::top_down(Align::Min),
            |ui| {
                let (_, rect) = ui.allocate_space(vec2(stage_width, stage_height));
                stage(ui, state, session, rect, out);
                ui.add_space(space::SM);
                toolbar(ui, state, session, out);
            },
        );

        if session.panel != SidePanel::None {
            ui.add_space(space::MD);
            ui.allocate_ui_with_layout(
                vec2(PANEL_WIDTH, full.height()),
                Layout::top_down(Align::Min),
                |ui| side_panel(ui, state, session, out),
            );
        }
    });
}

fn side_panel(ui: &mut egui::Ui, state: &AppState, session: &SessionUi, out: &mut Vec<Action>) {
    match session.panel {
        SidePanel::Chat => chat_panel(ui, state, session, out),
        SidePanel::Files => files_panel(ui, state, session, out),
        SidePanel::None => {}
    }
}

/// Where the fullscreen toolbar's [`Reveal`] lives in egui's memory.
const REVEAL: &str = "remu-fullscreen-toolbar";
/// How long the toolbar stays on entering fullscreen, so it is known to exist.
const REVEAL_FIRST: f64 = 4.0;
/// How long it stays after the pointer has left it.
const REVEAL_LINGER: f64 = 1.2;
/// How long the pointer rests on the top edge before the toolbar comes. The
/// other screen's own menus are up there, and passing over them must not
/// bring it out.
const REVEAL_DWELL: f64 = 0.25;

/// When the fullscreen toolbar is shown.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Reveal {
    until: f64,
    at_edge_since: Option<f64>,
    /// Where the toolbar was drawn last frame.
    bar: Rect,
}

impl Reveal {
    fn entered(now: f64) -> Self {
        Self {
            until: now + REVEAL_FIRST,
            at_edge_since: None,
            bar: Rect::NOTHING,
        }
    }

    /// Whether the toolbar shows this frame.
    fn step(&mut self, now: f64, top: f32, pointer: Option<Pos2>, menu_open: bool) -> bool {
        let shown = now < self.until;
        if pointer.is_some_and(|p| p.y <= top + 3.0) {
            let since = *self.at_edge_since.get_or_insert(now);
            if now - since >= REVEAL_DWELL {
                self.until = self.until.max(now + REVEAL_LINGER);
            }
        } else {
            self.at_edge_since = None;
        }
        let on_bar = pointer.is_some_and(|p| self.bar.expand(space::MD).contains(p));
        if shown && (on_bar || menu_open) {
            self.until = self.until.max(now + REVEAL_LINGER);
        }
        now < self.until
    }
}

/// The remote picture over the whole window, with the toolbar on call at the
/// top edge.
fn fullscreen(ui: &mut egui::Ui, state: &AppState, session: &SessionUi, out: &mut Vec<Action>) {
    let palette = &state.palette;
    let full = ui.max_rect();
    let mut rect = full;
    if session.panel != SidePanel::None {
        rect.max.x -= PANEL_WIDTH + space::MD * 2.0;
        let panel = Rect::from_min_max(pos2(rect.max.x, full.min.y), full.max).shrink(space::MD);
        ui.scope_builder(egui::UiBuilder::new().max_rect(panel), |ui| {
            side_panel(ui, state, session, out);
        });
    }
    stage(ui, state, session, rect, out);

    let id = egui::Id::new(REVEAL);
    let (now, pointer) = ui.input(|i| (i.time, i.pointer.hover_pos()));
    let mut reveal = ui
        .data(|d| d.get_temp::<Reveal>(id))
        .unwrap_or_else(|| Reveal::entered(now));
    if reveal.step(now, full.top(), pointer, egui::Popup::is_any_open(ui.ctx())) {
        // macOS slides its menu bar over the window when the pointer reaches
        // the top edge, which is also what brings this out.
        let below = if cfg!(target_os = "macos") { 44.0 } else { 8.0 };
        let width = (rect.width() - space::LG * 2.0).clamp(200.0, 1040.0);
        let shown = egui::Area::new(id)
            .order(egui::Order::Middle)
            .fixed_pos(pos2(rect.center().x - width / 2.0, full.top() + below))
            .show(ui.ctx(), |ui| {
                widgets::subtle_card(palette).show(ui, |ui| {
                    ui.set_width(width - space::SM * 2.0);
                    toolbar(ui, state, session, out);
                    widgets::hint(
                        ui,
                        palette,
                        "Rest the pointer on the top edge to bring this back.",
                    );
                });
            });
        reveal.bar = shown.response.rect;
        let left = std::time::Duration::from_secs_f64((reveal.until - now).max(0.0));
        ui.ctx().request_repaint_after(left);
    } else if reveal.at_edge_since.is_some() {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_secs_f64(REVEAL_DWELL));
    }
    ui.data_mut(|d| d.insert_temp(id, reveal));
}

/// The remote picture and the input that goes to it.
fn stage(
    ui: &mut egui::Ui,
    state: &AppState,
    session: &SessionUi,
    rect: Rect,
    out: &mut Vec<Action>,
) {
    // A fixed id: going fullscreen lays the screen out differently, and a key
    // held across that still has to be lifted by the same forwarder.
    let response = ui.interact(rect, egui::Id::new("remu-stage"), Sense::click_and_drag());
    let (picture, panned) = paint_stage(ui, state, session, rect, &response);
    if ui.input(|i| !i.raw.hovered_files.is_empty()) {
        drop_overlay(ui, &state.palette, session, rect);
    }
    if session.role_is_controller {
        let cursor = if session.view_only {
            egui::CursorIcon::Default
        } else {
            egui::CursorIcon::Crosshair
        };
        let response = response.on_hover_cursor(cursor);
        forward_input(ui, session, rect, picture, panned, &response, out);
    }
}

/// Paints the stage and returns where the picture ended up, which is the rect
/// every pointer coordinate is measured against, and whether it was panned
/// this frame.
fn paint_stage(
    ui: &mut egui::Ui,
    state: &AppState,
    session: &SessionUi,
    stage: Rect,
    response: &egui::Response,
) -> (Rect, bool) {
    let palette = &state.palette;
    if state.immersive() {
        ui.painter().rect_filled(stage, 0.0, palette.stage);
    } else {
        ui.painter().rect(
            stage,
            CornerRadius::same(radius::MD),
            palette.stage,
            Stroke::new(1.0, palette.border),
            StrokeKind::Inside,
        );
    }

    if !session.role_is_controller {
        host_card(ui, state, session, stage);
        return (stage, false);
    }

    let Some((texture, size)) = session.frame.as_ref() else {
        placeholder(ui, state, session, stage);
        return (stage, false);
    };

    let (picture, panned) = place_picture(ui, session, stage, *size, response);
    // Clipped, because at its original size it reaches past the stage.
    ui.painter_at(stage).image(
        texture.id(),
        picture,
        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
        Color32::WHITE,
    );
    (picture, panned)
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
fn drop_overlay(ui: &egui::Ui, palette: &Palette, session: &SessionUi, stage: Rect) {
    ui.painter().rect(
        stage,
        CornerRadius::same(radius::MD),
        palette.accent_soft.gamma_multiply(0.9),
        Stroke::new(2.0, palette.accent),
        StrokeKind::Inside,
    );
    let note = match can_send_files(session) {
        Ok(()) => format!("Drop to send to {}", session.remote_label()),
        Err(why) => why.to_owned(),
    };
    widgets::centered_note(
        ui,
        palette,
        Rect::from_center_size(stage.center(), vec2(stage.width(), 20.0)),
        &note,
    );
}

/// Whether this desk can send files now, and if not, why not.
///
/// A controller knows what the host allows. A host sending to its controller
/// finds out from the answer, since each side decides for itself what it
/// takes.
fn can_send_files(session: &SessionUi) -> Result<(), &'static str> {
    if !session.channels_open {
        return Err("Available once the session has finished connecting.");
    }
    if session.role_is_controller && !session.permissions.files {
        return Err("The other desk has file transfer switched off.");
    }
    Ok(())
}

/// What the controller sees before the first frame arrives.
fn placeholder(ui: &egui::Ui, state: &AppState, session: &SessionUi, stage: Rect) {
    let palette = &state.palette;
    let centre = stage.center();
    let remote = session.remote.grouped();
    let note = if state.link == LinkStatus::Asking {
        format!("Waiting for {remote} to let you in…")
    } else {
        format!("Negotiating session with {remote}…")
    };
    spinner(ui, palette.accent, centre - vec2(0.0, 24.0), 13.0);
    widgets::centered_note(
        ui,
        palette,
        Rect::from_center_size(centre + vec2(0.0, 14.0), vec2(stage.width(), 20.0)),
        &note,
    );
    // Without this the arc freezes: egui only repaints on input.
    ui.ctx().request_repaint();
}

/// A rotating arc, drawn as line segments so it needs no widget and no texture.
fn spinner(ui: &egui::Ui, color: Color32, centre: Pos2, radius: f32) {
    const SEGMENTS: usize = 18;
    let time = ui.input(|i| i.time) as f32;
    let start = time * 3.0;
    let painter = ui.painter();
    for i in 0..SEGMENTS {
        let t0 = start + i as f32 * 0.09;
        let t1 = t0 + 0.07;
        let fade = i as f32 / SEGMENTS as f32;
        painter.line_segment(
            [
                centre + Vec2::angled(t0) * radius,
                centre + Vec2::angled(t1) * radius,
            ],
            Stroke::new(2.5, color.gamma_multiply(fade)),
        );
    }
}

/// The host's side of a session: no picture, just what the other end can do.
fn host_card(ui: &egui::Ui, state: &AppState, session: &SessionUi, stage: Rect) {
    let palette = &state.palette;
    let painter = ui.painter();
    let mut y = stage.center().y - 48.0;

    painter.text(
        pos2(stage.center().x, y),
        Align2::CENTER_CENTER,
        "Sharing your screen",
        FontId::proportional(16.0),
        palette.fg_primary,
    );
    y += 28.0;
    painter.text(
        pos2(stage.center().x, y),
        Align2::CENTER_CENTER,
        format!("Connected to {}.", session.remote.grouped()),
        FontId::proportional(13.0),
        palette.fg_secondary,
    );
    y += 28.0;
    let showing = session
        .active_display_info()
        .map(|d| format!("Showing: {}", display_name(&session.displays, d)));
    for line in showing.into_iter().chain([
        format!(
            "Keyboard & mouse: {}",
            yes_no(session.permissions.input, "forwarded", "blocked")
        ),
        format!(
            "File transfer: {}",
            yes_no(session.permissions.files, "allowed", "blocked")
        ),
        format!(
            "Clipboard: {}",
            yes_no(session.permissions.clipboard, "shared", "blocked")
        ),
        format!(
            "Choosing a display: {}",
            yes_no(session.permissions.display_switch, "allowed", "blocked")
        ),
    ]) {
        painter.text(
            pos2(stage.center().x, y),
            Align2::CENTER_CENTER,
            line,
            FontId::proportional(13.0),
            palette.fg_muted,
        );
        y += 20.0;
    }
}

fn yes_no(flag: bool, yes: &'static str, no: &'static str) -> &'static str {
    if flag {
        yes
    } else {
        no
    }
}

/// Turns this frame's egui input into remote input events.
///
/// Three gates, all of which have to hold: only a controller sends anything,
/// only a host that permits input receives it, and the keyboard is only
/// forwarded when no local text field has focus — otherwise typing a chat
/// message would also type it on the remote machine.
fn forward_input(
    ui: &egui::Ui,
    session: &SessionUi,
    stage: Rect,
    picture: Rect,
    panned: bool,
    response: &egui::Response,
    out: &mut Vec<Action>,
) {
    // The forwarder has to remember what it pressed on the host between frames,
    // and the view is handed nothing mutable, so it rides in egui's per-widget
    // memory next to the rest of this widget's state.
    let id = response.id.with("remu-input-forwarder");
    let mut forwarder: widgets::InputForwarder =
        ui.ctx().data_mut(|d| d.get_temp(id).unwrap_or_default());

    if session.view_only {
        let released = forwarder.suspend();
        ui.ctx().data_mut(|d| d.insert_temp(id, forwarder));
        ui.memory_mut(|m| m.surrender_focus(response.id));
        out.extend(released.into_iter().map(Action::RemoteInput));
        return;
    }

    // An open menu takes the keyboard, and pressing the picture gives it back
    // from whatever button Tab had reached meanwhile.
    let menu = egui::Popup::is_any_open(ui.ctx());
    let pressed = response.is_pointer_button_down_on();
    let elsewhere =
        menu || !pressed && ui.memory(|m| m.focused().is_some_and(|w| w != response.id));
    let keyboard = keyboard_is_ours(session.panel, elsewhere);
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
    };
    let mut translated = forwarder.translate(frame, &events);
    if let (true, true, Some(pointer)) = (panned, owns_pointer, pointer) {
        translated.extend(forwarder.follow(picture, pointer));
    }
    ui.ctx().data_mut(|d| d.insert_temp(id, forwarder));

    // A paste the remote screen receives carries the controller's clipboard
    // text; it is offered to the host before the keystroke so the host pastes
    // it rather than whatever it had copied itself. Whether it is actually
    // shared is the shell's decision, against both desks' settings.
    if keyboard {
        for event in &events {
            if let egui::Event::Paste(text) = event {
                out.push(Action::ShareClipboard(text.clone()));
            }
        }
    }

    for event in translated {
        // Held back while the host refuses input, while a display switch is
        // under way, and on a display the host cannot place input on. A
        // ReleaseAll still goes: it is what clears a key that was already
        // held when that changed.
        if !session.input_reaches_host() && !matches!(event, InputEvent::ReleaseAll) {
            continue;
        }
        out.push(Action::RemoteInput(event));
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

/// Turns only watching on or off. The host lets go of everything first: once
/// it is on there is nothing left that would lift a key or button held now.
fn set_view_only(on: bool, out: &mut Vec<Action>) {
    if on {
        out.push(Action::RemoteInput(InputEvent::ReleaseAll));
    }
    out.push(Action::SetViewOnly(on));
}

/// Whether this frame's keystrokes belong to the remote machine or to us.
///
/// The chat panel and any focused text field are local typing surfaces:
/// forwarding while one of them is open would type the chat message on the
/// remote machine as well.
fn keyboard_is_ours(panel: SidePanel, local_focus: bool) -> bool {
    panel != SidePanel::Chat && !local_focus
}

/// Ends the session, releasing the host first.
///
/// Tearing the session down stops input forwarding for good, so any key or
/// button we pressed on the host has to come up now — after this there is no
/// channel left to lift it on, and the host would hold it until a human pressed
/// it locally.
fn end_session(session: &SessionUi, out: &mut Vec<Action>) {
    if session.role_is_controller {
        out.push(Action::RemoteInput(InputEvent::ReleaseAll));
    }
    out.push(Action::EndSession);
}

fn toolbar(ui: &mut egui::Ui, state: &AppState, session: &SessionUi, out: &mut Vec<Action>) {
    let palette = &state.palette;
    ui.horizontal(|ui| {
        let verb = if session.role_is_controller {
            "Viewing"
        } else {
            "Sharing"
        };
        widgets::pill(
            ui,
            palette,
            StatusTone::Good,
            &format!("{verb} · {}", session.remote_label()),
        );

        // The buttons matter more than the numbers when there is not room for
        // both beside an open panel.
        let roomy = ui.available_width() >= CONTROLS_WIDTH + 180.0;
        if let Some(stats) = session.stats.filter(|_| roomy) {
            ui.label(
                egui::RichText::new(format!(
                    "{:.0} fps · {} kbps · {} ms{}",
                    stats.fps,
                    stats.bitrate_kbps,
                    stats.rtt_ms,
                    if stats.dropped_frames > 0 {
                        format!(" · {} dropped", stats.dropped_frames)
                    } else {
                        String::new()
                    }
                ))
                .size(11.5)
                .color(palette.fg_muted),
            );
        }
        if session.role_is_controller && session.view_only {
            widgets::pill(ui, palette, StatusTone::Warn, "View only");
        } else if session.role_is_controller && !session.permissions.input {
            widgets::pill(ui, palette, StatusTone::Warn, "Input disabled by host");
        }
        if session.role_is_controller && !session.permissions.clipboard {
            widgets::pill(ui, palette, StatusTone::Idle, "Clipboard off on host");
        }
        if session.role_is_controller && session.pending_display.is_some() {
            widgets::pill(ui, palette, StatusTone::Working, "Switching display…");
        } else if session.role_is_controller
            && session
                .active_display_info()
                .is_some_and(|d| !d.accepts_input)
        {
            widgets::pill(ui, palette, StatusTone::Warn, "View only on this display");
        }

        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if widgets::danger_button(ui, palette, "End", true).clicked() {
                end_session(session, out);
            }
            // An offer waiting on this user is counted on the toggle, so it is
            // not missed while the chat has the side of the window.
            let files = match session.pending_offers() {
                0 => "Files".to_owned(),
                n => format!("Files · {n}"),
            };
            panel_toggle(ui, state, session, SidePanel::Files, &files, out);
            panel_toggle(ui, state, session, SidePanel::Chat, "Chat", out);

            if session.role_is_controller {
                let (label, tip) = if state.fullscreen {
                    ("Exit fullscreen", "Back to a window")
                } else {
                    ("⛶", "Fullscreen")
                };
                if widgets::ghost_button(ui, palette, label, false, true)
                    .on_hover_text(tip)
                    .clicked()
                {
                    out.push(Action::ToggleFullscreen);
                }
                display_picker(ui, session, out);
                if widgets::ghost_button(ui, palette, "View only", session.view_only, true)
                    .on_hover_text(if session.view_only {
                        "Control the other computer again"
                    } else {
                        "Only watch: your keyboard and mouse stay here"
                    })
                    .clicked()
                {
                    set_view_only(!session.view_only, out);
                }
                session_menus::view(ui, palette, session, out);
                session_menus::keys(ui, palette, session, out);
            }
        });
    });
}

fn panel_toggle(
    ui: &mut egui::Ui,
    state: &AppState,
    session: &SessionUi,
    panel: SidePanel,
    label: &str,
    out: &mut Vec<Action>,
) {
    let active = session.panel == panel;
    if widgets::ghost_button(ui, &state.palette, label, active, true).clicked() {
        out.push(Action::SetPanel(if active {
            SidePanel::None
        } else {
            panel
        }));
    }
}

/// Only shown when there is a choice to make: one monitor needs no picker.
fn has_choice(session: &SessionUi) -> bool {
    session.displays.len() >= 2
}

/// Whether `display` can be chosen now, and if not, why not.
fn display_choice(session: &SessionUi, display: &DisplayInfo) -> Result<(), &'static str> {
    if session.pending_display.is_some() {
        return Err("A switch is already under way");
    }
    if !session.permissions.display_switch {
        return Err("The other desk does not let you choose its display");
    }
    if !crate::displays::fits_encoder(display.width, display.height) {
        return Err("Too large for the other desk to stream");
    }
    Ok(())
}

/// Asks for `display`, releasing the host first: the next click after a
/// switch lands on another screen, and a button still down would drag
/// across to it.
fn choose_display(session: &SessionUi, display: &DisplayInfo, out: &mut Vec<Action>) {
    if display.id == session.active_display || display_choice(session, display).is_err() {
        return;
    }
    out.push(Action::RemoteInput(InputEvent::ReleaseAll));
    out.push(Action::SwitchDisplay(display.id.clone()));
}

fn display_picker(ui: &mut egui::Ui, session: &SessionUi, out: &mut Vec<Action>) {
    if !has_choice(session) {
        return;
    }
    let label = |d: &DisplayInfo| {
        let name = display_name(&session.displays, d);
        if d.accepts_input {
            name
        } else {
            format!("{name} · view only")
        }
    };
    let selected = if session.pending_display.is_some() {
        "Switching…".to_owned()
    } else {
        session
            .active_display_info()
            .map_or_else(|| "Display".to_owned(), label)
    };
    let usable = session.pending_display.is_none() && session.permissions.display_switch;
    let why_not = if session.permissions.display_switch {
        "Waiting for the other desk to switch"
    } else {
        "The other desk does not let you choose its display"
    };

    ui.add_enabled_ui(usable, |ui| {
        egui::ComboBox::from_id_salt("session-display")
            .width(190.0)
            .selected_text(selected)
            .show_ui(ui, |ui| {
                for display in &session.displays {
                    let active = display.id == session.active_display;
                    let choice = display_choice(session, display);
                    let response = ui.add_enabled(
                        active || choice.is_ok(),
                        egui::Button::selectable(active, label(display)),
                    );
                    let response = match choice {
                        Err(why) => response.on_disabled_hover_text(why),
                        Ok(()) => response,
                    };
                    if response.clicked() {
                        choose_display(session, display, out);
                    }
                }
            })
    })
    .response
    .on_disabled_hover_text(why_not);
}

/// A host that reported no name for a monitor still needs one in the list.
fn display_name(all: &[remu_proto::DisplayInfo], display: &remu_proto::DisplayInfo) -> String {
    if !display.name.trim().is_empty() {
        return display.name.clone();
    }
    let index = all.iter().position(|d| d.id == display.id).unwrap_or(0);
    format!("Display {}", index + 1)
}

fn chat_panel(ui: &mut egui::Ui, state: &AppState, session: &SessionUi, out: &mut Vec<Action>) {
    let palette = &state.palette;
    widgets::card(palette)
        .inner_margin(egui::Margin::same(space::SM as i8))
        .show(ui, |ui| {
            ui.set_min_height(ui.available_height());
            widgets::section_title(ui, palette, "Chat");

            let input_height = 40.0;
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .stick_to_bottom(true)
                .max_height((ui.available_height() - input_height).max(60.0))
                .show(ui, |ui| {
                    if session.chat.is_empty() {
                        widgets::hint(ui, palette, "No messages yet.");
                    }
                    for line in &session.chat {
                        let layout = if line.mine {
                            Layout::right_to_left(Align::Min)
                        } else {
                            Layout::left_to_right(Align::Min)
                        };
                        ui.with_layout(layout, |ui| {
                            let (fill, fg) = if line.mine {
                                (palette.accent, palette.on_accent)
                            } else {
                                (palette.bg_sunken, palette.fg_primary)
                            };
                            egui::Frame::new()
                                .fill(fill)
                                .corner_radius(CornerRadius::same(radius::MD))
                                .inner_margin(egui::Margin::symmetric(10, 6))
                                .show(ui, |ui| {
                                    ui.set_max_width(PANEL_WIDTH * 0.75);
                                    ui.label(egui::RichText::new(&line.text).size(13.0).color(fg));
                                });
                        });
                    }
                });

            ui.add_space(space::XS);
            ui.horizontal(|ui| {
                let mut draft = session.chat_draft.clone();
                let response = ui.add(
                    egui::TextEdit::singleline(&mut draft)
                        .id_salt("chat-draft")
                        .hint_text("Message…")
                        .desired_width(ui.available_width() - 70.0),
                );
                if draft != session.chat_draft {
                    out.push(Action::Edit(Edit::ChatDraft(draft)));
                }

                let sendable = !session.chat_draft.trim().is_empty();
                let submitted =
                    response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let clicked = widgets::primary_button(ui, palette, "Send", sendable).clicked();
                if sendable && (submitted || clicked) {
                    out.push(Action::SendChat(session.chat_draft.trim().to_owned()));
                }
            });
        });
}

fn files_panel(ui: &mut egui::Ui, state: &AppState, session: &SessionUi, out: &mut Vec<Action>) {
    let palette = &state.palette;
    widgets::card(palette)
        .inner_margin(egui::Margin::same(space::SM as i8))
        .show(ui, |ui| {
            ui.set_min_height(ui.available_height());
            widgets::section_title(ui, palette, "File transfer");

            let sendable = can_send_files(session);
            if widgets::secondary_button(ui, palette, "Send files…", sendable.is_ok()).clicked() {
                out.push(Action::PickFiles);
            }
            match sendable {
                Ok(()) => widgets::hint(ui, palette, "Or drop files onto this window."),
                Err(why) => {
                    ui.label(egui::RichText::new(why).size(12.0).color(palette.warning));
                }
            }

            ui.add_space(space::SM);
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if session.transfers.is_empty() {
                        widgets::hint(ui, palette, "No transfers yet.");
                    }
                    // Newest first, so an offer that just arrived is on top.
                    for row in session.transfers.iter().rev() {
                        transfer_row(ui, palette, row, out);
                        ui.add_space(space::XS);
                    }
                });
        });
}

fn transfer_row(ui: &mut egui::Ui, palette: &Palette, row: &TransferRow, out: &mut Vec<Action>) {
    widgets::subtle_card(palette).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let arrow = if row.outgoing { "↑" } else { "↓" };
        ui.label(egui::RichText::new(format!("{arrow}  {}", row.name)).size(12.0))
            .on_hover_text(if row.outgoing {
                "Sending to the other desk"
            } else {
                "From the other desk"
            });

        let failed = row.phase.is_failure();
        // Until bytes can move there is no progress to show, only a size.
        let moved = row.transferred > 0
            || matches!(
                row.phase,
                TransferPhase::Accepted
                    | TransferPhase::Active
                    | TransferPhase::Sent
                    | TransferPhase::Saved(_)
            );
        if moved {
            ui.add(
                egui::ProgressBar::new(row.fraction())
                    .desired_height(4.0)
                    .fill(if failed {
                        palette.danger
                    } else {
                        palette.accent
                    })
                    .corner_radius(CornerRadius::same(radius::SM)),
            );
        }
        let size = if moved {
            format!(
                "{} / {}",
                widgets::format_bytes(row.transferred),
                widgets::format_bytes(row.size)
            )
        } else {
            widgets::format_bytes(row.size)
        };
        let status = ui.label(
            egui::RichText::new(format!("{size} · {}", row.status_text()))
                .size(11.0)
                .color(if failed {
                    palette.danger
                } else {
                    palette.fg_muted
                }),
        );
        if let TransferPhase::Saved(path) = &row.phase {
            status.on_hover_text(path.display().to_string());
        }

        let actions = row_actions(row);
        if !actions.is_empty() {
            ui.add_space(space::XS);
            ui.horizontal(|ui| {
                for (label, action) in actions {
                    // Accept is the one answer worth drawing the eye to; a
                    // primary button is reserved for the screen's main action.
                    let response = if matches!(action, Action::AcceptFile(_)) {
                        widgets::secondary_button(ui, palette, label, true)
                    } else {
                        widgets::ghost_button(ui, palette, label, false, true)
                    };
                    if response.clicked() {
                        out.push(action);
                    }
                }
            });
        }
    });
}

/// The buttons a row offers, in the order they are drawn.
fn row_actions(row: &TransferRow) -> Vec<(&'static str, Action)> {
    let id = row.transfer_id;
    match row.phase {
        TransferPhase::Offered if !row.outgoing => vec![
            ("Accept", Action::AcceptFile(id)),
            ("Decline", Action::DeclineFile(id)),
        ],
        TransferPhase::Queued
        | TransferPhase::Waiting
        | TransferPhase::Accepted
        | TransferPhase::Active => vec![("Cancel", Action::CancelTransfer(id))],
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{SessionUi, TransferFailure};
    use crate::views::test_support::{files_session, peer, populated};
    use egui_kittest::kittest::Queryable;
    use remu_proto::TransferError;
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
    fn a_paste_into_the_remote_offers_the_clipboard_before_the_keystroke() {
        let state = controller_state();
        let ctx = egui::Context::default();
        run_frame(&ctx, &state, Vec::new());
        let out = run_frame(&ctx, &state, vec![egui::Event::Paste("from here".into())]);

        let offered = out
            .iter()
            .position(|a| matches!(a, Action::ShareClipboard(t) if t == "from here"))
            .unwrap_or_else(|| panic!("the paste text was not offered: {out:?}"));
        let keystroke = out
            .iter()
            .position(|a| {
                matches!(
                    a,
                    Action::RemoteInput(InputEvent::KeyDown {
                        code: remu_proto::KeyCode::V,
                        ..
                    })
                )
            })
            .unwrap_or_else(|| panic!("the paste keystroke was not forwarded: {out:?}"));
        assert!(
            offered < keystroke,
            "the host has to have the text before the paste lands: {out:?}"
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
            !out.iter().any(|a| matches!(a, Action::ShareClipboard(_))),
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
    fn fullscreen_fills_the_window_and_maps_the_pointer_to_it() {
        let ctx = egui::Context::default();
        let mut state = large_picture(&ctx, false);
        state.route = crate::state::Route::Session;
        state.fullscreen = true;
        if let Some(session) = state.session.as_mut() {
            session.view_mode = ViewMode::Fit;
        }
        assert!(state.immersive());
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
    fn the_fullscreen_toolbar_comes_for_a_resting_pointer_and_stays_while_used() {
        let top = Some(pos2(300.0, 0.0));
        let away = Some(pos2(300.0, 400.0));
        let mut reveal = Reveal::entered(0.0);
        assert!(reveal.step(1.0, 0.0, away, false), "shown on entering");
        assert!(!reveal.step(5.0, 0.0, away, false), "then out of the way");
        assert!(
            !reveal.step(6.0, 0.0, top, false),
            "not for a passing pointer"
        );
        assert!(!reveal.step(6.1, 0.0, away, false));
        assert!(!reveal.step(7.0, 0.0, top, false));
        assert!(reveal.step(7.3, 0.0, top, false));
        reveal.bar = Rect::from_min_size(pos2(200.0, 40.0), vec2(400.0, 40.0));
        for tenth in 0..50 {
            let now = 8.0 + f64::from(tenth) / 10.0;
            assert!(reveal.step(now, 0.0, Some(pos2(300.0, 60.0)), false));
        }
        assert!(reveal.step(14.0, 0.0, away, true), "an open menu keeps it");
        assert!(!reveal.step(16.0, 0.0, away, false));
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
    fn the_keyboard_is_not_ours_while_a_local_surface_has_it() {
        assert!(keyboard_is_ours(SidePanel::None, false));
        assert!(keyboard_is_ours(SidePanel::Files, false));
        assert!(
            !keyboard_is_ours(SidePanel::Chat, false),
            "chat is a local typing surface"
        );
        assert!(!keyboard_is_ours(SidePanel::None, true));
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

    #[test]
    fn each_row_offers_exactly_the_buttons_its_phase_allows() {
        let id = Uuid::from_u128(42);
        assert_eq!(
            row_actions(&row(TransferPhase::Offered, false)),
            vec![
                ("Accept", Action::AcceptFile(id)),
                ("Decline", Action::DeclineFile(id))
            ]
        );
        for phase in [
            TransferPhase::Queued,
            TransferPhase::Waiting,
            TransferPhase::Accepted,
            TransferPhase::Active,
        ] {
            assert_eq!(
                row_actions(&row(phase.clone(), true)),
                vec![("Cancel", Action::CancelTransfer(id))],
                "{phase:?}"
            );
        }
        for phase in [
            TransferPhase::Sent,
            TransferPhase::Saved(PathBuf::from("/tmp/report.pdf")),
            TransferPhase::Declined,
            TransferPhase::Cancelled { by_peer: true },
            TransferPhase::Failed(TransferFailure::Peer(TransferError::Declined)),
        ] {
            assert!(
                row_actions(&row(phase.clone(), false)).is_empty(),
                "{phase:?}"
            );
        }
        assert!(
            row_actions(&row(TransferPhase::Offered, true)).is_empty(),
            "this desk cannot accept its own file"
        );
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
    fn a_pending_offer_is_counted_on_the_files_toggle() {
        let mut state = one_row_state(TransferPhase::Offered, false);
        if let Some(session) = state.session.as_mut() {
            session.panel = SidePanel::Chat;
        }
        let harness = egui_kittest::Harness::builder()
            .with_size(vec2(1100.0, 700.0))
            .build_ui_state(
                |ui, state: &mut AppState| {
                    let mut out = Vec::new();
                    show(ui, state, &mut out);
                },
                state,
            );
        assert!(harness.query_by_label("Files · 1").is_some());
    }

    fn with_displays() -> SessionUi {
        let mut session = SessionUi::new(peer(987_654_321), true);
        session.channels_open = true;
        session.apply_display_list(
            vec![
                DisplayInfo {
                    id: "display:1".into(),
                    name: "Built-in Retina".into(),
                    width: 3024,
                    height: 1964,
                    primary: true,
                    accepts_input: true,
                },
                DisplayInfo {
                    id: "display:2".into(),
                    name: "DELL U2720Q".into(),
                    width: 3840,
                    height: 2160,
                    primary: false,
                    accepts_input: false,
                },
                DisplayInfo {
                    id: "display:3".into(),
                    name: "LG UltraFine 5K".into(),
                    width: 5120,
                    height: 2880,
                    primary: false,
                    accepts_input: true,
                },
            ],
            "display:1".into(),
        );
        session
    }

    #[test]
    fn choosing_another_display_releases_the_host_before_asking_to_switch() {
        let session = with_displays();
        let mut out = Vec::new();
        choose_display(&session, &session.displays[1], &mut out);
        assert_eq!(
            out,
            vec![
                Action::RemoteInput(InputEvent::ReleaseAll),
                Action::SwitchDisplay("display:2".into())
            ]
        );
    }

    #[test]
    fn choosing_the_display_already_shown_asks_for_nothing() {
        let session = with_displays();
        let mut out = Vec::new();
        choose_display(&session, &session.displays[0], &mut out);
        assert!(out.is_empty(), "{out:?}");
    }

    #[test]
    fn nothing_is_asked_while_a_switch_is_pending() {
        let mut session = with_displays();
        session.pending_display = Some(crate::state::PendingSwitch {
            display_id: "display:2".into(),
            since: std::time::Instant::now(),
        });
        let mut out = Vec::new();
        choose_display(&session, &session.displays[1], &mut out);
        assert!(out.is_empty(), "{out:?}");
        assert!(display_choice(&session, &session.displays[1]).is_err());
    }

    #[test]
    fn nothing_is_asked_when_the_host_forbids_choosing_a_display() {
        let mut session = with_displays();
        session.permissions.display_switch = false;
        let mut out = Vec::new();
        choose_display(&session, &session.displays[1], &mut out);
        assert!(out.is_empty(), "{out:?}");
    }

    #[test]
    fn a_display_too_large_to_stream_cannot_be_chosen() {
        let session = with_displays();
        assert_eq!(
            display_choice(&session, &session.displays[2]),
            Err("Too large for the other desk to stream")
        );
        let mut out = Vec::new();
        choose_display(&session, &session.displays[2], &mut out);
        assert!(out.is_empty(), "{out:?}");
    }

    #[test]
    fn a_single_display_needs_no_picker() {
        let mut session = with_displays();
        assert!(has_choice(&session));
        session.displays.truncate(1);
        assert!(!has_choice(&session));
        session.displays.clear();
        assert!(!has_choice(&session));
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

    #[test]
    fn an_unnamed_monitor_still_gets_a_label() {
        let displays = vec![
            remu_proto::DisplayInfo {
                id: "display:1".into(),
                name: String::new(),
                width: 1920,
                height: 1080,
                primary: true,
                accepts_input: true,
            },
            remu_proto::DisplayInfo {
                id: "display:2".into(),
                name: "  ".into(),
                width: 1920,
                height: 1080,
                primary: false,
                accepts_input: true,
            },
        ];
        assert_eq!(display_name(&displays, &displays[0]), "Display 1");
        assert_eq!(display_name(&displays, &displays[1]), "Display 2");
    }
}
