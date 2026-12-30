//! Notices about something that finished elsewhere, newest lowest.
//!
//! An answer about a field stands beside the field instead. These are drawn
//! in an [`egui::Area`] of their own, over whatever screen is showing and over
//! a request to connect: an error about the session you are being asked to
//! accept has to be visible while you decide.

use std::time::Instant;

use egui::{vec2, Align2, Frame, Margin, Order};
use egui_phosphor::regular as icons;

use crate::controls::{inline_icon, link, IconButton};
use crate::state::{Action, AppState, SidePanel, Toast, ToastKind};
use crate::theme::{radius, Face, Palette};
use crate::views::{session, settings};

/// As many as can be read at once. Older ones are still counting down.
const SHOWN: usize = 3;
const WIDTH: f32 = 380.0;

pub fn show(ui: &mut egui::Ui, state: &AppState, out: &mut Vec<Action>) {
    let now = Instant::now();
    let live: Vec<_> = state.live_toasts(now).collect();
    if live.is_empty() {
        return;
    }
    // The session is dark whatever the theme, and so is what floats on it.
    let p = if state.controlling() {
        Palette::DARK
    } else {
        state.palette
    };
    let panel = state
        .session
        .as_ref()
        .filter(|s| state.in_session() && s.panel != SidePanel::None)
        .map_or(0.0, |_| session::PANEL_WIDTH);

    // Never over Save and Discard, whose clicks they would take.
    let up = settings::save_bar_room(ui.ctx(), state).max(24.0);

    egui::Area::new(egui::Id::new("remu-toasts"))
        .order(Order::Tooltip)
        .anchor(Align2::RIGHT_BOTTOM, vec2(-24.0 - panel, -up))
        .show(ui.ctx(), |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            ui.with_layout(egui::Layout::top_down(egui::Align::Max), |ui| {
                for toast in live.iter().rev().take(SHOWN).rev() {
                    one(ui, &p, toast, out);
                }
            });
        });
}

fn one(ui: &mut egui::Ui, p: &Palette, toast: &Toast, out: &mut Vec<Action>) {
    let (glyph, ink) = match toast.kind {
        ToastKind::Ok => (icons::CHECK_CIRCLE, p.ok),
        ToastKind::Info => (icons::INFO, p.link),
        ToastKind::Error => (icons::WARNING_CIRCLE, p.bad),
    };
    let closes = toast.kind == ToastKind::Error;
    let aside = toast.action.as_ref().map_or(0.0, |(label, _)| {
        Face::Strong
            .line_galley(ui.ctx(), label, p.link, f32::INFINITY)
            .size()
            .x
            + 10.0
    }) + if closes { 34.0 } else { 0.0 };
    let room = WIDTH - 32.0 - 28.0 - aside;
    let words = Face::Body.wrapped_galley(ui.ctx(), &toast.text, p.text, room);
    let size = egui::vec2(28.0 + words.size().x + aside, words.size().y.max(20.0));
    let response = Frame::new()
        .fill(p.raised)
        .corner_radius(radius::CARD)
        .inner_margin(Margin::symmetric(16, 12))
        .shadow(p.float())
        .show(ui, |ui| {
            let across = egui::Layout::left_to_right(egui::Align::Min);
            ui.allocate_ui_with_layout(size, across, |ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                inline_icon(ui, glyph, 18.0, ink, true);
                ui.add(egui::Label::new(words).selectable(false));
                if let Some((label, action)) = &toast.action {
                    if link(ui, Face::Strong, label, p.link).clicked() {
                        out.push((**action).clone());
                        out.push(Action::DismissToast(toast.id));
                    }
                }
                if closes {
                    let close = ui
                        .push_id(toast.id, |ui| {
                            IconButton::new(icons::X, "Dismiss").size(24.0).show(ui, p)
                        })
                        .inner;
                    if close.clicked() {
                        out.push(Action::DismissToast(toast.id));
                    }
                }
            });
        })
        .response;
    if response.contains_pointer() {
        out.push(Action::HoldToast(toast.id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Route;
    use crate::views;
    use crate::views::test_support::{click_in, peer, populated};
    use egui_kittest::kittest::Queryable;
    use std::time::Duration;

    fn toast(id: u64, kind: ToastKind, words: &str) -> Toast {
        Toast {
            id,
            kind,
            text: words.into(),
            expires_at: Instant::now() + Duration::from_secs(60),
            action: None,
        }
    }

    #[test]
    fn draws_against_a_default_and_a_populated_state() {
        for state in [AppState::default(), populated()] {
            click_in(vec2(900.0, 600.0), state, show, |_| {});
        }
    }

    #[test]
    fn an_expired_toast_is_not_drawn() {
        // The populated fixture deliberately carries one already-expired toast.
        click_in(vec2(900.0, 600.0), populated(), show, |h| {
            assert!(h.query_by_label("expired, must not be drawn").is_none());
            assert!(h.query_by_label("Saved").is_some());
        });
    }

    #[test]
    fn undo_puts_things_back_and_takes_the_toast_away() {
        let undo = Action::SetFavorite(peer(987_654_321), true);
        let mut removed = toast(7, ToastKind::Info, "Removed Site office");
        removed.action = Some(("Undo", Box::new(undo.clone())));
        let state = AppState {
            toasts: vec![removed],
            ..AppState::default()
        };
        let out = click_in(vec2(900.0, 600.0), state, show, |h| {
            h.get_by_label("Undo").click();
        });
        let out: Vec<_> = out
            .into_iter()
            .filter(|a| !matches!(a, Action::HoldToast(_)))
            .collect();
        assert_eq!(out, vec![undo, Action::DismissToast(7)]);
    }

    #[test]
    fn save_and_discard_can_be_pressed_with_a_toast_up() {
        let long = "Could not save: the disk this computer keeps its settings on is full";
        for (width, words) in [(700.0, "ID copied"), (1180.0, long)] {
            for (label, action) in [
                ("Save", Action::SaveSettings),
                ("Discard", Action::DiscardSettings),
            ] {
                let mut state = AppState {
                    route: Route::Settings,
                    toasts: vec![toast(1, ToastKind::Error, words)],
                    ..AppState::default()
                };
                state.settings.alias = "Front office".into();
                let out = click_in(vec2(width, 760.0), state, views::window, |h| {
                    h.run_steps(30);
                    assert!(h.query_by_label(words).is_some());
                    h.get_by_label(label).click();
                });
                assert!(out.contains(&action), "{width} {label}: {out:?}");
            }
        }
    }

    #[test]
    fn only_the_newest_three_are_on_screen() {
        let state = AppState {
            toasts: (1..=5)
                .map(|n| toast(n, ToastKind::Ok, &format!("toast {n}")))
                .collect(),
            ..AppState::default()
        };
        click_in(vec2(900.0, 600.0), state, show, |h| {
            assert!(h.query_by_label("toast 2").is_none());
            for n in 3..=5 {
                assert!(h.query_by_label(&format!("toast {n}")).is_some());
            }
        });
    }
}
