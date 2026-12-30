//! Home: your desk drawn as the outline, the desk you want as the solid
//! screen in front of it, and the desks you already know underneath.

use egui::text::{CCursor, CCursorRange};
use egui::{pos2, vec2, Color32, Id, Key, Rect, ScrollArea, Sense, Stroke, StrokeKind, UiBuilder};
use egui_phosphor::regular as icons;
use remu_proto::name::MAX_NAME_CHARS;
use remu_proto::AcceptPolicy;

use crate::controls::{focus_ring, icon, icon_fill, link, text, text_line, tip, Button, Field};
use crate::mac_setup;
use crate::screens::desk_screen;
use crate::state::{
    Action, AppState, CallingUi, Edit, IdStanding, LinkStatus, RefusedField, Route,
};
use crate::theme::{ease, motion, radius, space, Face, Palette};
use crate::vault::KeyStatus;
use crate::views::{appeared, desk_card, now_ms};
use crate::widgets;

/// Recent desks shown before "See all desks".
const RECENT: usize = 12;

const NO_ID: &str = "--- --- ---";

/// How far the connect pane hangs out of the blue field.
const HANG: f32 = 30.0;
/// How far it moves over your desk while calling.
const REACH: f32 = 26.0;

/// The connect field, so that a shortcut can put the keyboard there.
pub fn connect_field() -> Id {
    Id::new("connect-id")
}

/// The password beside it, for a desk whose password has to be typed again.
pub fn password_field() -> Id {
    Id::new("connect-password")
}

fn wanted() -> Id {
    Id::new("remu-home-keyboard")
}

/// Puts the keyboard in one of the two fields the next time they are drawn.
///
/// Not at once: Home may not be on the screen yet, and the accessibility tree
/// must never name a focus that is not in it.
pub fn give_keyboard(ctx: &egui::Context, field: Id) {
    ctx.data_mut(|d| d.insert_temp(wanted(), Some(field)));
    ctx.request_repaint();
}

pub fn show(ui: &mut egui::Ui, state: &AppState, out: &mut Vec<Action>) {
    ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
            let shape = Shape::of(ui.available_width());
            hero(ui, state, &shape, out);

            let page = ui.available_rect_before_wrap();
            let inner = Rect::from_x_y_ranges(
                page.x_range().shrink(shape.margin),
                page.top()..=f32::INFINITY,
            );
            let mut body = ui.new_child(UiBuilder::new().max_rect(inner));
            body.spacing_mut().item_spacing = egui::Vec2::ZERO;
            body.add_space(shape.hang + 32.0);
            crate::views::mac_setup::card(&mut body, state, out);
            crate::views::update::card(&mut body, state, out);
            desks(&mut body, state, out);
            body.add_space(4.0);
            let used = body.min_rect().height();
            ui.allocate_space(vec2(page.width(), used));
        });
}

/// How the two screens sit in a window of this width.
struct Shape {
    margin: f32,
    /// One under the other rather than side by side.
    stacked: bool,
    outline: f32,
    pane: f32,
    overlap: f32,
    hang: f32,
    id: Face,
}

impl Shape {
    fn of(width: f32) -> Self {
        if width < 880.0 {
            return Self {
                margin: space::PAGE_NARROW,
                stacked: true,
                outline: width - 2.0 * space::PAGE_NARROW,
                pane: width - 2.0 * space::PAGE_NARROW - 40.0,
                overlap: 16.0,
                hang: 40.0,
                id: Face::IdNarrow,
            };
        }
        let (pane, overlap, id) = if width < 956.0 {
            (480.0, 60.0, Face::IdNarrow)
        } else {
            (560.0, 72.0, Face::Id)
        };
        // The two always overlap: apart would mean a session has ended.
        let across = (width - 2.0 * space::PAGE).min(1240.0);
        Self {
            margin: space::PAGE,
            stacked: false,
            outline: across - pane + overlap,
            pane,
            overlap,
            hang: HANG,
            id,
        }
    }
}

fn hero(ui: &mut egui::Ui, state: &AppState, shape: &Shape, out: &mut Vec<Action>) {
    let p = &state.palette;
    let ctx = ui.ctx().clone();
    let width = ui.available_width();
    let origin = ui.cursor().min;

    let outline_at = origin + vec2(shape.margin, 40.0);
    let pane_left = if shape.stacked {
        outline_at.x + 40.0
    } else {
        outline_at.x + shape.outline - shape.overlap
    };
    let stroke = if shape.stacked { 8.0 } else { 10.0 };
    // Beside the pane, the lines under the ID have only the part of the
    // outline it leaves free.
    let free = if shape.stacked {
        shape.outline - 2.0 * (stroke + 24.0)
    } else {
        pane_left - outline_at.x - stroke - 24.0 - 20.0
    };
    let lines = Lines::of(state, &ctx, free);
    let outline_height = lines.height(shape) + 2.0 * (stroke + 20.0);
    let outline_height = if shape.stacked {
        outline_height + shape.overlap
    } else {
        outline_height.max(232.0)
    };
    let outline = Rect::from_min_size(outline_at, vec2(shape.outline, outline_height));

    let answer = answer(state);
    let hint = Face::Small.wrapped_galley(&ctx, &answer.text, answer.ink(p), shape.pane - 52.0);
    let pane_height = 228.0 + hint.size().y;

    let field_height = if shape.stacked {
        outline.bottom() - shape.overlap + pane_height - shape.hang - origin.y
    } else {
        outline.bottom() + 36.0 - origin.y
    };
    let (field, _) = ui.allocate_exact_size(vec2(width, field_height), Sense::hover());
    ui.painter().rect_filled(field, 0.0, p.hero);

    ui.painter().rect_stroke(
        outline,
        egui::CornerRadius::same(26),
        Stroke::new(stroke, p.hero_line),
        StrokeKind::Inside,
    );
    mine(
        ui,
        state,
        shape,
        outline.shrink2(vec2(stroke + 24.0, stroke + 20.0)),
        &lines,
        out,
    );

    let calling = state.calling;
    let reach = ease(&ctx, Id::new("reach"), calling.is_some(), motion::SCREEN);
    let pane = if shape.stacked {
        Rect::from_min_size(
            pos2(
                pane_left,
                outline.bottom() - shape.overlap - reach * REACH / 2.0,
            ),
            vec2(shape.pane, pane_height),
        )
    } else {
        Rect::from_min_size(
            pos2(
                pane_left - reach * REACH,
                field.bottom() + shape.hang - pane_height,
            ),
            vec2(shape.pane, pane_height),
        )
    };
    let corner = egui::CornerRadius::same(radius::DIALOG);
    // Outside the field's own clip: it hangs out of it.
    ui.painter().add(p.float().as_shape(pane, corner));
    ui.painter().rect_filled(pane, corner, p.surface);
    let mut inside = ui.new_child(
        UiBuilder::new()
            .id_salt("connect")
            .max_rect(pane.shrink2(vec2(26.0, 24.0))),
    );
    inside.spacing_mut().item_spacing = egui::Vec2::ZERO;
    match calling {
        Some(call) => ringing(&mut inside, state, call, out),
        None => connect(&mut inside, state, &answer, hint, out),
    }
}

/// The text under this desk's ID, measured before the field behind it is
/// drawn, because a long line makes the field taller.
struct Lines {
    /// The part of the outline the connect pane leaves free.
    width: f32,
    status: Status,
    status_text: std::sync::Arc<egui::Galley>,
    /// What became of the ID, and more about it under the pointer.
    notice: Option<(std::sync::Arc<egui::Galley>, bool, String)>,
}

/// One thing to know about this desk, and what can be done about it.
struct Status {
    glyph: &'static str,
    filled: bool,
    text: String,
    action: Option<(&'static str, Action)>,
}

impl Lines {
    fn of(state: &AppState, ctx: &egui::Context, width: f32) -> Self {
        let p = &state.palette;
        let status = status(state);
        let link = status.action.as_ref().map_or(0.0, |(label, _)| {
            Face::SmallStrong
                .line_galley(ctx, label, p.hero_text_2, f32::INFINITY)
                .size()
                .x
                + 10.0
        });
        let room = width - 26.0 - link;
        let status_text = Face::Small.wrapped_galley(ctx, &status.text, p.hero_text_2, room);
        let notice = id_notice(state).map(|(text, warns, more)| {
            (
                Face::Small.wrapped_galley(ctx, text, p.hero_text_2, width - 26.0),
                warns,
                more,
            )
        });
        Self {
            width,
            status,
            status_text,
            notice,
        }
    }

    fn height(&self, shape: &Shape) -> f32 {
        let notice = self
            .notice
            .as_ref()
            .map_or(0.0, |(galley, ..)| galley.size().y + 4.0);
        22.0 + 4.0 + shape.id.line() + 12.0 + 36.0 + 12.0 + self.status_text.size().y + notice
    }
}

fn status(state: &AppState) -> Status {
    let line = |glyph, filled, text: &str, action| Status {
        glyph,
        filled,
        text: text.to_owned(),
        action,
    };
    let retry = || Some(("Reconnect", Action::ReconnectRelay));
    match &state.link {
        LinkStatus::Failed(why) if !why.trim().is_empty() => {
            return line(icons::WARNING, false, why.trim(), retry());
        }
        LinkStatus::Failed(_) | LinkStatus::Offline | LinkStatus::Connecting => {
            return if state.my_id.is_some() {
                line(icons::WARNING, false, "Offline. Trying again.", retry())
            } else {
                line(icons::CIRCLE_DASHED, false, "Getting your ID", None)
            };
        }
        _ => {}
    }
    if mac_setup::reminder_visible(&state.permissions, &state.mac_setup) {
        return line(
            icons::WARNING,
            false,
            "This Mac can't be controlled yet.",
            Some(("Set it up", Action::ShowMacSetup)),
        );
    }
    match state.saved.accept_policy {
        AcceptPolicy::Always => line(
            icons::WARNING,
            false,
            "Ready. Accepts anyone who has this ID.",
            None,
        ),
        AcceptPolicy::PasswordOrPrompt if state.saved.unattended_enabled() => line(
            icons::CHECK_CIRCLE,
            true,
            "Ready. Asks you first, or takes your password.",
            None,
        ),
        _ => line(
            icons::CHECK_CIRCLE,
            true,
            "Ready. Remu asks you first.",
            None,
        ),
    }
}

/// What the user should know about the ID itself: the line, whether it is a
/// warning, and the whole story.
fn id_notice(state: &AppState) -> Option<(&'static str, bool, String)> {
    state.my_id?;
    if let Some(notice) = state.desk_id.notice() {
        let line = if state.desk_id.standing == IdStanding::InUseElsewhere {
            "Another running copy of Remu has this ID."
        } else {
            "This ID may change when Remu restarts."
        };
        return Some((line, true, notice.detail));
    }
    if state.id_seen {
        return None;
    }
    match (state.desk_id.standing, &state.desk_id.key) {
        (IdStanding::Moved { from }, _) => Some((
            "Your old ID was not available. This is your new one; tell people who use it.",
            true,
            format!("It was {}.", from.grouped()),
        )),
        (IdStanding::Own, KeyStatus::Created) => Some((
            "This ID is yours now. It won't change.",
            false,
            String::new(),
        )),
        _ => None,
    }
}

fn mine(
    ui: &mut egui::Ui,
    state: &AppState,
    shape: &Shape,
    rect: Rect,
    lines: &Lines,
    out: &mut Vec<Action>,
) {
    let p = &state.palette;
    let ctx = ui.ctx().clone();
    let mut ui = ui.new_child(UiBuilder::new().id_salt("mine").max_rect(rect));
    let ui = &mut ui;
    ui.spacing_mut().item_spacing = egui::Vec2::ZERO;

    let (top, _) = ui.allocate_exact_size(vec2(rect.width(), 22.0), Sense::hover());
    my_name(ui, state, top.with_max_x(rect.left() + lines.width), out);
    ui.add_space(4.0);

    let online = !matches!(
        state.link,
        LinkStatus::Failed(_) | LinkStatus::Offline | LinkStatus::Connecting
    );
    let ink = if online && state.my_id.is_some() {
        Color32::WHITE
    } else {
        Color32::WHITE.gamma_multiply(0.6)
    };
    let id = state
        .my_id
        .map_or_else(|| NO_ID.to_owned(), |id| id.grouped());
    ui.add(egui::Label::new(shape.id.rich(&ctx, id, ink)).selectable(state.my_id.is_some()));
    ui.add_space(12.0);
    if Button::white("Copy ID")
        .icon(icons::COPY)
        .enabled(state.my_id.is_some(), "This desk has no ID yet")
        .show(ui, p)
        .clicked()
    {
        out.push(Action::CopyMyId);
    }
    ui.add_space(12.0);

    let (row, _) = ui.allocate_exact_size(
        vec2(rect.width(), lines.status_text.size().y),
        Sense::hover(),
    );
    let at = pos2(row.left() + 9.0, row.top() + 9.0);
    let draw = if lines.status.filled { icon_fill } else { icon };
    draw(ui.painter(), at, lines.status.glyph, 18.0, p.hero_text_2);
    let text_at = row.min + vec2(26.0, 0.0);
    let status_rect = Rect::from_min_size(text_at, lines.status_text.size());
    ui.put(
        status_rect,
        egui::Label::new(std::sync::Arc::clone(&lines.status_text)).selectable(false),
    );
    if let Some((label, action)) = &lines.status.action {
        let mut beside = ui.new_child(UiBuilder::new().id_salt("status").max_rect(
            Rect::from_min_size(
                pos2(status_rect.right() + 10.0, row.top()),
                vec2(120.0, 18.0),
            ),
        ));
        if link(&mut beside, Face::SmallStrong, label, Color32::WHITE).clicked() {
            out.push(action.clone());
        }
    }
    if let Some((galley, warns, more)) = &lines.notice {
        ui.add_space(4.0);
        let (row, _) = ui.allocate_exact_size(vec2(rect.width(), galley.size().y), Sense::hover());
        let glyph = if *warns { icons::WARNING } else { icons::KEY };
        icon(
            ui.painter(),
            pos2(row.left() + 9.0, row.top() + 9.0),
            glyph,
            18.0,
            p.hero_text_2,
        );
        let at = Rect::from_min_size(row.min + vec2(26.0, 0.0), galley.size());
        let response = ui.put(
            at,
            egui::Label::new(std::sync::Arc::clone(galley)).selectable(false),
        );
        tip(response, more);
    }
}

fn name_field() -> Id {
    Id::new("my-name")
}

/// "Your desk" and what it is called, which is changed where it stands.
fn my_name(ui: &mut egui::Ui, state: &AppState, row: Rect, out: &mut Vec<Action>) {
    let p = &state.palette;
    let ctx = ui.ctx().clone();
    let mut line = ui.new_child(
        UiBuilder::new()
            .id_salt("my-name-row")
            .max_rect(row.expand2(vec2(0.0, 4.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    let ui = &mut line;
    ui.spacing_mut().item_spacing.x = 8.0;
    text(ui, Face::Heading, Color32::WHITE, "Your desk");

    if let Some(draft) = &state.name_draft {
        const SAVE: f32 = 44.0;
        let mut typed = draft.clone();
        let hint = state.computer_name.as_deref().unwrap_or("Name");
        let output = Field::new(name_field(), "This desk's name")
            .hint(hint)
            .height(30.0)
            .width((ui.available_width() - SAVE).clamp(80.0, 260.0))
            .show(ui, p, &mut typed);
        if appeared(&ctx, name_field()) {
            output.response.request_focus();
            let all = CCursorRange::two(CCursor::new(0), CCursor::new(typed.chars().count()));
            let mut kept = output.state;
            kept.cursor.set_char_range(Some(all));
            kept.store(&ctx, name_field());
        }
        if output.response.changed() {
            let short = typed.chars().take(MAX_NAME_CHARS).collect();
            out.push(Action::Edit(Edit::MyName(short)));
        }
        let save = link(ui, Face::SmallStrong, "Save", Color32::WHITE);
        if output.response.lost_focus() {
            // Leaving the field keeps what was typed, as Enter does.
            out.push(if ui.input(|i| i.key_pressed(Key::Escape)) {
                Action::KeepMyName
            } else {
                Action::SaveMyName
            });
        } else if save.clicked() {
            out.push(Action::SaveMyName);
        }
        return;
    }

    let (words, about) = match state.my_name() {
        Some(name) => (name, "What other desks see. Click to change it."),
        None => (
            "Name this desk",
            "So that other desks can tell who this is.",
        ),
    };
    let room = (ui.available_width() - 24.0).max(40.0);
    let galley = Face::Body.line_galley(&ctx, words, Color32::PLACEHOLDER, room);
    let size = vec2(galley.size().x + 22.0, 24.0);
    let response = ui.allocate_response(size, Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Rename this desk")
    });
    let ink = if response.hovered() || response.has_focus() {
        Color32::WHITE
    } else {
        p.hero_text_2
    };
    let at = response.rect;
    let baseline = at.center().y - galley.size().y / 2.0;
    ui.painter().galley(pos2(at.left(), baseline), galley, ink);
    let pencil = pos2(at.right() - 8.0, at.center().y);
    icon(ui.painter(), pencil, icons::PENCIL_SIMPLE, 16.0, ink);
    focus_ring(ui, &response, at, 4, Color32::WHITE);
    let response = tip(response, format!("{words}\n{about}"));
    if response.on_hover_cursor(egui::CursorIcon::Text).clicked() {
        out.push(Action::EditMyName);
    }
}

/// The line under the two fields: advice until there is an answer to give.
struct Answer {
    text: String,
    refused: Option<RefusedField>,
}

impl Answer {
    fn ink(&self, p: &Palette) -> Color32 {
        if self.refused.is_some() {
            p.bad
        } else {
            p.text_3
        }
    }
}

fn answer(state: &AppState) -> Answer {
    match &state.refused {
        Some(refused) => Answer {
            text: refused.text.clone(),
            refused: Some(refused.field),
        },
        None => Answer {
            text: "With no password, someone at that desk has to accept.".into(),
            refused: None,
        },
    }
}

fn connect(
    ui: &mut egui::Ui,
    state: &AppState,
    answer: &Answer,
    hint: std::sync::Arc<egui::Galley>,
    out: &mut Vec<Action>,
) {
    let p = &state.palette;
    let ctx = ui.ctx().clone();
    text(ui, Face::Title, p.text, "Connect to a desk");
    ui.add_space(2.0);
    text_line(
        ui,
        Face::Body,
        p.text_2,
        "Type the nine digits shown on the other computer.",
    );
    ui.add_space(14.0);

    let ready = widgets::parse_desk_id(&state.connect_id).is_some();
    let mut go = false;
    // Not a repeat: Enter may still be held from the button that led here.
    let enter = ui.input(|i| {
        let pressed = |event: &egui::Event| {
            matches!(
                event,
                egui::Event::Key {
                    key: Key::Enter,
                    pressed: true,
                    repeat: false,
                    ..
                }
            )
        };
        i.events.iter().any(pressed)
    });
    ui.horizontal(|ui| {
        let button = 130.0;
        let mut id = state.connect_id.clone();
        let mut output = Field::new(connect_field(), "Desk ID")
            .hint("000 000 000")
            .face(Face::IdEntry)
            .height(56.0)
            .width(ui.available_width() - button - 10.0)
            .error(answer.refused == Some(RefusedField::Id))
            .show(ui, p, &mut id);
        if output.response.changed() {
            let caret = output.cursor_range.map_or(0, |range| range.primary.index.0);
            let (grouped, caret) = regroup(&id, caret);
            let caret = CCursorRange::one(CCursor::new(caret));
            output.state.cursor.set_char_range(Some(caret));
            output.state.store(&ctx, connect_field());
            out.push(Action::Edit(Edit::ConnectId(grouped)));
        }
        if output.response.lost_focus() {
            let given_up = ui.input(|i| i.key_pressed(Key::Escape));
            if enter && ready {
                go = true;
            } else if !state.connect_id.trim().is_empty() && !ready && !given_up {
                out.push(Action::BadDeskId);
            }
        }
        ui.add_space(10.0);
        if Button::primary("Connect")
            .large()
            .height(56.0)
            .width(button)
            .enabled(ready, "Type the nine digits of a desk ID first")
            .show(ui, p)
            .clicked()
        {
            go = true;
        }
    });
    ui.add_space(10.0);

    let mut password = state.connect_password.clone();
    let output = Field::new(password_field(), "Password")
        .hint("Password, only if you were given one")
        .icon(icons::LOCK_KEY)
        .height(40.0)
        .password()
        .error(answer.refused == Some(RefusedField::Password))
        .show(ui, p, &mut password);
    if output.response.changed() {
        out.push(Action::Edit(Edit::ConnectPassword(password)));
    }
    if output.response.lost_focus() && enter {
        if ready {
            go = true;
        } else {
            out.push(Action::BadDeskId);
        }
    }
    ui.add_space(8.0);
    ui.add(egui::Label::new(hint).selectable(false));

    if go {
        out.push(Action::Connect {
            peer: state.connect_id.clone(),
            password: state.connect_password.clone(),
        });
    }

    // The keyboard starts in the ID field each time Home comes up.
    let just_opened = appeared(&ctx, connect_field());
    if let Some(Some(field)) = ctx.data_mut(|d| d.remove_temp::<Option<Id>>(wanted())) {
        ctx.memory_mut(|m| m.request_focus(field));
    } else if just_opened && ctx.memory(|m| m.focused().is_none()) && state.incoming.is_none() {
        ctx.memory_mut(|m| m.request_focus(connect_field()));
    }
}

/// The digits of an ID in threes, and where the caret belongs in them.
fn regroup(raw: &str, caret: usize) -> (String, usize) {
    let digits: String = raw.chars().filter(char::is_ascii_digit).take(9).collect();
    let before = raw
        .chars()
        .take(caret)
        .filter(char::is_ascii_digit)
        .count()
        .min(digits.len());
    let caret = before + before.saturating_sub(1) / 3;
    (widgets::grouped_digits(&digits), caret)
}

fn ringing(ui: &mut egui::Ui, state: &AppState, call: CallingUi, out: &mut Vec<Action>) {
    let p = &state.palette;
    let name = state.called(call.peer);
    let height = ui.available_height();
    ui.horizontal(|ui| {
        ui.set_height(height);
        desk_screen(ui, Some(call.peer), name.unwrap_or_default(), 112.0);
        ui.add_space(18.0);
        ui.vertical(|ui| {
            ui.add_space((height - 128.0).max(0.0) / 2.0);
            match name {
                Some(name) => {
                    text_line(ui, Face::Title, p.text, format!("Calling {name}"));
                    ui.add_space(2.0);
                    text(ui, Face::Mono, p.text_2, call.peer.grouped());
                }
                None => {
                    text(ui, Face::Title, p.text, "Calling");
                    ui.add_space(2.0);
                    text(ui, Face::Mono, p.text_2, call.peer.grouped());
                }
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                text(ui, Face::Body, p.text_2, progress(&state.link, call));
                ui.add_space(10.0);
                dots(ui, p);
            });
            ui.add_space(18.0);
            if Button::secondary("Cancel").show(ui, p).clicked() {
                out.push(Action::EndSession);
            }
        });
    });
    if ui.input(|i| i.key_pressed(Key::Escape)) && state.incoming.is_none() {
        out.push(Action::EndSession);
    }
}

/// How far a call has got, as far as this desk can tell.
fn progress(link: &LinkStatus, call: CallingUi) -> &'static str {
    match link {
        LinkStatus::Asking => "Waiting for someone there to accept",
        LinkStatus::Negotiating if call.with_password => "Checking the password and connecting",
        LinkStatus::Negotiating | LinkStatus::Connected => "Connecting",
        _ => "Reaching that desk",
    }
}

/// The one thing in the app that keeps moving by itself: something is
/// happening on another computer, and this one cannot say how long it takes.
fn dots(ui: &mut egui::Ui, p: &Palette) {
    let (rect, _) = ui.allocate_exact_size(vec2(26.0, 20.0), Sense::hover());
    let time = ui.input(|i| i.time);
    for n in 0..3 {
        let phase = ((time * 1.1 - f64::from(n) * 0.18).fract() * std::f64::consts::TAU).cos();
        let strength = 0.35 + 0.65 * (phase as f32 * 0.5 + 0.5);
        ui.painter().circle_filled(
            pos2(rect.left() + 4.0 + n as f32 * 9.0, rect.center().y + 1.0),
            2.5,
            p.link.gamma_multiply(strength),
        );
    }
    ui.ctx()
        .request_repaint_after(std::time::Duration::from_millis(33));
}

fn desks(ui: &mut egui::Ui, state: &AppState, out: &mut Vec<Action>) {
    let p = &state.palette;
    let now = now_ms();
    if state.history.is_empty() {
        text(
            ui,
            Face::Body,
            p.text_2,
            "Desks you connect to appear here.",
        );
        ui.add_space(28.0);
        return;
    }
    let mut known: Vec<_> = state.history.iter().collect();
    known.sort_by_key(|r| std::cmp::Reverse(r.last_connected_at));
    let (favourites, recent): (Vec<_>, Vec<_>) = known.into_iter().partition(|r| r.favorite);
    if !favourites.is_empty() {
        text(ui, Face::Heading, p.text, "Favourites");
        ui.add_space(12.0);
        desk_card::grid(ui, state, favourites.into_iter(), now, out);
        ui.add_space(28.0);
    }
    if !recent.is_empty() {
        text(ui, Face::Heading, p.text, "Recent");
        ui.add_space(12.0);
        let more = recent.len() > RECENT;
        desk_card::grid(ui, state, recent.into_iter().take(RECENT), now, out);
        if more {
            ui.add_space(16.0);
            if link(ui, Face::Strong, "See all desks", p.link).clicked() {
                out.push(Action::Navigate(Route::Desks));
            }
        }
        ui.add_space(28.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::RefusedUi;
    use crate::views::test_support::{click_in, peer, populated};
    use egui_kittest::kittest::Queryable;
    use egui_kittest::Harness;
    use remu_proto::ConnectionRecord;

    const WINDOW: egui::Vec2 = vec2(1096.0, 760.0);

    fn harness(state: AppState) -> Harness<'static, (AppState, Vec<Action>)> {
        Harness::builder().with_size(WINDOW).build_ui_state(
            |ui, (state, out): &mut (AppState, Vec<Action>)| {
                let from = out.len();
                show(ui, state, out);
                for action in &out[from..] {
                    match action {
                        Action::Edit(edit) => state.apply_edit(edit.clone()),
                        Action::SaveMyName | Action::KeepMyName => state.name_draft = None,
                        _ => {}
                    }
                }
            },
            (state, Vec::new()),
        )
    }

    fn naming(draft: &str) -> AppState {
        AppState {
            computer_name: Some("WIN-7F3K".into()),
            name_draft: Some(draft.into()),
            ..AppState::default()
        }
    }

    #[test]
    fn this_desks_name_is_changed_where_it_stands() {
        let state = AppState {
            computer_name: Some("WIN-7F3K".into()),
            ..AppState::default()
        };
        let out = click_in(WINDOW, state, show, |h| {
            h.get_by_label("Rename this desk").click();
        });
        assert!(out.contains(&Action::EditMyName), "{out:?}");

        let out = click_in(WINDOW, naming("IT-1"), show, |h| {
            h.key_press(Key::End);
            h.event(egui::Event::Text("2".into()));
        });
        assert!(
            out.contains(&Action::Edit(Edit::MyName("IT-12".into()))),
            "the keyboard is already in the field: {out:?}"
        );
    }

    #[test]
    fn enter_saves_a_name_and_escape_keeps_the_old_one() {
        for (key, expected) in [
            (Key::Enter, Action::SaveMyName),
            (Key::Escape, Action::KeepMyName),
        ] {
            let mut h = harness(naming("IT-1"));
            h.run_steps(2);
            h.key_press(key);
            h.run_steps(2);
            assert_eq!(h.state().1, [expected]);
        }
    }

    #[test]
    fn draws_against_a_default_and_a_populated_state() {
        for state in [AppState::default(), populated()] {
            for width in [560.0, 700.0, 900.0, 1096.0, 1800.0] {
                let mut out = Vec::new();
                let mut h = Harness::builder()
                    .with_size(vec2(width, 700.0))
                    .build_ui(|ui| show(ui, &state, &mut out));
                h.step();
            }
        }
    }

    #[test]
    fn an_incomplete_id_cannot_be_connected_to() {
        let state = AppState {
            connect_id: "123 4".into(),
            ..AppState::default()
        };
        let mut h = harness(state);
        h.run_steps(2);
        h.key_press(Key::Enter);
        h.run_steps(2);
        let out = &h.state().1;
        assert!(
            !out.iter().any(|a| matches!(a, Action::Connect { .. })),
            "a four-digit id must not reach the relay: {out:?}"
        );
        assert!(out.contains(&Action::BadDeskId), "and it says why: {out:?}");
    }

    #[test]
    fn typing_an_id_groups_it_and_enter_connects() {
        let mut h = harness(AppState::default());
        h.run_steps(2);
        for digit in "987654321".chars() {
            h.event(egui::Event::Text(digit.to_string()));
            h.run_steps(2);
        }
        assert_eq!(h.state().0.connect_id, "987 654 321");
        h.key_press(Key::Enter);
        h.run_steps(1);
        assert!(h.state().1.contains(&Action::Connect {
            peer: "987 654 321".into(),
            password: String::new(),
        }));
    }

    #[test]
    fn the_caret_stays_after_the_digit_just_typed() {
        assert_eq!(regroup("1234", 4), ("123 4".into(), 5));
        assert_eq!(regroup("1293 4", 3), ("129 34".into(), 3));
        assert_eq!(regroup("987-654-321", 11), ("987 654 321".into(), 11));
        assert_eq!(regroup("123", 3), ("123".into(), 3));
        assert_eq!(regroup("", 0), (String::new(), 0));
        assert_eq!(regroup("987654321999", 12), ("987 654 321".into(), 11));
    }

    #[test]
    fn an_answer_goes_when_what_it_was_about_changes() {
        let mut state = AppState {
            refused: Some(RefusedUi {
                text: "That password was not accepted.".into(),
                field: RefusedField::Password,
            }),
            ..AppState::default()
        };
        assert!(answer(&state).refused.is_some());
        state.apply_edit(Edit::ConnectPassword("x".into()));
        assert!(answer(&state).refused.is_none());
    }

    #[test]
    fn a_password_that_was_wiped_cannot_be_brought_back_with_undo() {
        let mut h = harness(AppState::default());
        h.run_steps(2);
        h.get_by_label("Password").focus();
        h.run_steps(2);
        for letter in ["hun", "ter2"] {
            h.event(egui::Event::Text(letter.into()));
            // Long enough at rest for Undo to have kept it.
            h.run_steps(130);
        }
        assert_eq!(h.state().0.connect_password, "hunter2");

        h.state_mut().0.connect_password.clear();
        h.run_steps(130);
        for _ in 0..3 {
            h.key_press_modifiers(egui::Modifiers::COMMAND, Key::Z);
            h.run_steps(2);
            assert_eq!(h.state().0.connect_password, "");
        }
    }

    #[test]
    fn a_call_can_be_cancelled_while_it_rings() {
        let state = AppState {
            link: LinkStatus::Asking,
            calling: Some(CallingUi {
                peer: peer(987_654_321),
                with_password: false,
            }),
            ..AppState::default()
        };
        let out = click_in(WINDOW, state, show, |h| {
            assert!(h
                .query_by_label("Waiting for someone there to accept")
                .is_some());
            h.get_by_label("Cancel").click();
        });
        assert_eq!(out, vec![Action::EndSession]);
    }

    #[test]
    fn a_mac_that_cannot_be_controlled_is_not_called_ready() {
        use remu_input::permissions::PermissionState;
        let mut state = AppState {
            my_id: Some(peer(482_100_337)),
            link: LinkStatus::Ready,
            ..AppState::default()
        };
        assert!(status(&state).text.starts_with("Ready"));
        state.permissions.screen_recording = PermissionState::Denied;
        state.mac_setup.hidden = true;
        let line = status(&state);
        assert_eq!(line.action.unwrap().1, Action::ShowMacSetup);
        assert!(!line.text.contains("Ready"));
    }

    #[test]
    fn a_new_id_is_announced_until_it_is_copied() {
        let mut state = AppState {
            my_id: Some(peer(482_100_337)),
            ..AppState::default()
        };
        assert!(id_notice(&state).is_none());
        state.desk_id.standing = IdStanding::Moved {
            from: peer(111_111_111),
        };
        assert!(id_notice(&state).is_some());
        state.id_seen = true;
        assert!(id_notice(&state).is_none());
        state.desk_id.standing = IdStanding::Temporary;
        assert!(id_notice(&state).is_some(), "that one stays true");
    }

    #[test]
    fn the_recent_list_is_capped_and_leads_to_the_rest() {
        let state = AppState {
            history: (0..20)
                .map(|i| ConnectionRecord {
                    peer_id: peer(100_000_000 + i),
                    alias: None,
                    last_connected_at: 1,
                    favorite: false,
                    announced_name: None,
                })
                .collect(),
            ..AppState::default()
        };
        let mut h = Harness::builder()
            .with_size(vec2(1096.0, 1400.0))
            .build_ui_state(
                move |ui, out: &mut Vec<Action>| show(ui, &state, out),
                Vec::new(),
            );
        h.run_steps(2);
        let cards = h.query_all_by_label_contains("Connect to 1").count();
        assert_eq!(cards, RECENT);
        assert!(h.query_by_label("See all desks").is_some());
    }
}
