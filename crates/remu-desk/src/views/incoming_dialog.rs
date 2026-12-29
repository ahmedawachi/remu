//! The prompt that decides whether a stranger gets this desk.
//!
//! What identifies the caller is the ID, and what this user saved it as. The
//! name the caller gives itself is written as a claim and is never its title,
//! its initials or its colour, because a caller picks it to be believed.

use egui::{pos2, vec2, Frame, Id, Key, Label, Layout, Margin, Stroke, Ui};
use egui_phosphor::regular as icons;
use remu_input::permissions::PermissionState;

use crate::controls::{icon, note, text, Button};
use crate::screens::screen_pair;
use crate::state::{Action, AppState, IncomingRequest};
use crate::theme::{ease, motion, radius, Face, Palette};

const WIDTH: f32 = 500.0;
const PADDING: f32 = 28.0;

/// How long the dialog has to have been up before it can be answered. A click
/// or an Enter that was on its way to something else must not let anyone in.
const SETTLE: f64 = 0.5;

/// When the prompt came up, and whether a mouse button that went down too
/// early is still being held.
#[derive(Clone, Copy)]
struct Shown {
    since: f64,
    spoiled: bool,
}

pub fn show(ui: &mut Ui, state: &AppState, out: &mut Vec<Action>) {
    let Some(incoming) = state.incoming.as_ref() else {
        return;
    };
    let p = &state.palette;
    let ctx = ui.ctx().clone();
    let id = Id::new(("remu-incoming", &incoming.session_id));
    let decline = id.with("decline");

    let (now, held, released) =
        ctx.input(|i| (i.time, i.pointer.any_down(), i.pointer.any_released()));
    let fresh = ctx.data(|d| d.get_temp::<Shown>(id)).is_none();
    let mut shown = ctx.data(|d| d.get_temp(id)).unwrap_or(Shown {
        since: now,
        spoiled: false,
    });
    let early = now - shown.since < SETTLE;
    shown.spoiled = held && (early || shown.spoiled) || released && shown.spoiled;
    let settled = !early && !shown.spoiled;
    ctx.data_mut(|d| d.insert_temp(id, shown));

    let there = ease(&ctx, id.with("in"), !fresh, motion::DIALOG);
    let area = egui::Modal::default_area(id)
        .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 8.0 * (1.0 - there)));
    egui::Modal::new(id)
        .area(area)
        .backdrop_color(p.scrim)
        .frame(
            Frame::new()
                .fill(p.surface)
                .corner_radius(radius::DIALOG)
                .inner_margin(Margin::same(PADDING as i8))
                .shadow(p.float()),
        )
        .show(&ctx, |ui| {
            ui.set_width(WIDTH - 2.0 * PADDING);
            ui.spacing_mut().item_spacing.y = 0.0;
            caller(ui, state, incoming);
            ui.add_space(20.0);
            let line = ui.max_rect().x_range();
            ui.painter()
                .hline(line, ui.cursor().top(), Stroke::new(1.0, p.line));
            ui.add_space(17.0);
            abilities(ui, state);
            ui.add_space(24.0);
            note(ui, p, |ui| {
                ui.spacing_mut().item_spacing.y = 4.0;
                let advice = "Only accept if you know who this is and expect them now.";
                text(ui, Face::Body, p.text, advice);
                if incoming.needs_password {
                    text(ui, Face::Body, p.text, "They did not give your password.");
                }
            });
            ui.add_space(22.0);
            answers(ui, p, decline, settled, out);
        });

    if fresh {
        ctx.memory_mut(|m| m.request_focus(decline));
    }
    if settled && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape)) {
        out.push(Action::DeclineIncoming);
    }
}

fn answers(ui: &mut Ui, p: &Palette, decline: Id, settled: bool, out: &mut Vec<Action>) {
    ui.allocate_ui_with_layout(
        vec2(ui.available_width(), 48.0),
        Layout::right_to_left(egui::Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let accept = Button::primary("Accept").large().show(ui, p);
            let refuse = Button::secondary("Decline").large().id(decline).show(ui, p);
            if settled && accept.clicked() {
                out.push(Action::AcceptIncoming);
            } else if settled && refuse.clicked() {
                out.push(Action::DeclineIncoming);
            }
            ui.with_layout(Layout::left_to_right(egui::Align::Center), |ui| {
                text(ui, Face::Small, p.text_3, "Esc declines");
            });
        },
    );
}

/// Who is asking: the two screens, and beside them the number and what is
/// known about it.
fn caller(ui: &mut Ui, state: &AppState, incoming: &IncomingRequest) {
    let p = &state.palette;
    let saved = state.name_of(incoming.from);
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 24.0;
        let pair = screen_pair(
            ui,
            p,
            p.surface,
            Some(incoming.from),
            saved.unwrap_or_default(),
            0.0,
        );
        let claim = incoming
            .from_alias
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty());
        let (known, ink) = match (saved, claim) {
            (Some(name), _) => (format!("Saved in your desks as {name}"), p.text_2),
            (None, Some(name)) => (
                format!("Calls itself \u{201c}{name}\u{201d}. Not in your desks."),
                p.warn,
            ),
            (None, None) => ("Not in your desks.".to_owned(), p.warn),
        };
        let room = ui.available_width();
        let ctx = ui.ctx();
        let id = Face::TitleMono.line_galley(ctx, &incoming.from.grouped(), p.text, room);
        let asks = Face::Heading.wrapped_galley(ctx, "wants to connect to this desk", p.text, room);
        let known = Face::Body.wrapped_galley(ctx, &known, ink, room);
        let height = id.size().y + asks.size().y + 6.0 + known.size().y;
        ui.vertical(|ui| {
            ui.add_space(((pair.rect.height() - height) / 2.0).max(0.0));
            ui.add(Label::new(id).selectable(false));
            ui.add(Label::new(asks).selectable(false));
            ui.add_space(6.0);
            ui.add(Label::new(known).selectable(false));
        });
    });
}

/// What accepting hands over, in two columns.
fn abilities(ui: &mut Ui, state: &AppState) {
    const GAP: f32 = 20.0;
    const LEAD: f32 = 26.0;
    let p = &state.palette;
    let allowed = state.saved.host_permissions();
    let blocked =
        state.platform == "macos" && state.permissions.accessibility == PermissionState::Denied;
    let input = match (allowed.input, blocked) {
        (false, _) => Err("off in Settings"),
        (true, true) => Err("off until macOS allows it"),
        (true, false) => Ok(()),
    };
    let setting = |on: bool| if on { Ok(()) } else { Err("off in Settings") };
    let rows = [
        [
            (icons::MONITOR, "See your screen", Ok(())),
            (icons::CURSOR_CLICK, "Use your mouse and keyboard", input),
        ],
        [
            (
                icons::CLIPBOARD_TEXT,
                "Share the clipboard",
                setting(allowed.clipboard),
            ),
            (icons::FILE, "Send files", setting(allowed.files)),
        ],
    ];

    // The right column has the longer words.
    let half = (ui.available_width() - GAP) / 2.0;
    let columns = [half - 16.0, half + 16.0];
    ui.spacing_mut().item_spacing = vec2(GAP, 10.0);
    for row in rows {
        let cells = row
            .into_iter()
            .zip(columns)
            .map(|((glyph, what, on), width)| {
                let (glyph, words, ink) = match on {
                    Ok(()) => (glyph, what.to_owned(), p.text),
                    Err(why) => (icons::PROHIBIT, format!("{what}: {why}"), p.text_3),
                };
                let words = Face::Body.wrapped_galley(ui.ctx(), &words, ink, width - LEAD);
                (glyph, words, ink, width)
            })
            .collect::<Vec<_>>();
        let height = cells
            .iter()
            .map(|(_, words, ..)| words.size().y)
            .fold(20.0, f32::max);
        ui.horizontal(|ui| {
            for (glyph, words, ink, width) in cells {
                ui.allocate_ui_with_layout(
                    vec2(width, height),
                    Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.set_min_size(vec2(width, height));
                        ui.spacing_mut().item_spacing.x = 0.0;
                        let at = pos2(ui.cursor().left() + 9.0, ui.max_rect().center().y);
                        icon(ui.painter(), at, glyph, 17.0, ink);
                        ui.add_space(LEAD);
                        ui.add(Label::new(words).selectable(false));
                    },
                );
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use egui_kittest::kittest::Queryable;
    use egui_kittest::Harness;

    use super::*;
    use crate::views::test_support::{click_in, peer, populated};

    const SIZE: egui::Vec2 = egui::vec2(900.0, 700.0);

    fn asking() -> AppState {
        let mut state = populated();
        state.session = None;
        state
    }

    /// Lets the dialog be up for long enough to be answered.
    fn settle(harness: &mut Harness<'static, Vec<Action>>) {
        harness.run_steps((SETTLE * 60.0) as usize + 5);
    }

    #[test]
    fn draws_against_a_default_and_a_populated_state() {
        for state in [AppState::default(), populated()] {
            let mut out = Vec::new();
            egui::__run_test_ui(|ui| show(ui, &state, &mut out));
        }
    }

    #[test]
    fn nothing_is_drawn_and_nothing_is_decided_when_no_one_is_asking() {
        let state = AppState::default();
        assert!(state.incoming.is_none());
        let mut out = Vec::new();
        egui::__run_test_ui(|ui| show(ui, &state, &mut out));
        assert!(out.is_empty(), "an absent request must not be declined");
    }

    #[test]
    fn a_click_that_lands_as_the_prompt_comes_up_lets_nobody_in() {
        let out = click_in(SIZE, asking(), show, |harness| {
            harness.get_by_label("Accept").click();
        });
        assert!(out.is_empty(), "{out:?}");
    }

    #[test]
    fn a_button_pressed_too_early_and_let_go_later_lets_nobody_in() {
        let out = click_in(SIZE, asking(), show, |harness| {
            let at = harness.get_by_label("Accept").rect().center();
            harness.drag_at(at);
            settle(harness);
            harness.drop_at(at);
            harness.run_steps(2);
        });
        assert!(out.is_empty(), "{out:?}");
    }

    #[test]
    fn accept_and_decline_answer_once_the_prompt_has_settled() {
        for (label, action) in [
            ("Accept", Action::AcceptIncoming),
            ("Decline", Action::DeclineIncoming),
        ] {
            let out = click_in(SIZE, asking(), show, move |harness| {
                settle(harness);
                harness.get_by_label(label).click();
            });
            assert_eq!(out, [action]);
        }
    }

    #[test]
    fn enter_and_escape_both_decline() {
        for key in [Key::Enter, Key::Escape] {
            let out = click_in(SIZE, asking(), show, move |harness| {
                settle(harness);
                harness.key_press(key);
            });
            assert_eq!(out, [Action::DeclineIncoming], "{key:?}");
        }
    }

    #[test]
    fn a_click_outside_decides_nothing() {
        let out = click_in(SIZE, asking(), show, |harness| {
            settle(harness);
            harness.drag_at(egui::pos2(20.0, 20.0));
            harness.run_steps(1);
            harness.drop_at(egui::pos2(20.0, 20.0));
        });
        assert!(out.is_empty(), "{out:?}");
    }

    #[test]
    fn a_name_the_caller_gives_itself_is_never_shown_as_one_you_saved() {
        let mut state = asking();
        state.history.clear();
        assert_eq!(state.name_of(peer(555_666_777)), None);
        if let Some(incoming) = state.incoming.as_mut() {
            incoming.from_alias = Some("Reception PC".into());
        }
        let out = click_in(SIZE, state, show, |h| {
            assert!(h.query_by_label("555 666 777").is_some());
            assert!(h.query_by_label_contains("Saved in your desks").is_none());
            assert!(h
                .query_by_label("Calls itself \u{201c}Reception PC\u{201d}. Not in your desks.")
                .is_some());
        });
        assert!(out.is_empty());
    }
}
