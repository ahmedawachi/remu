//! The other desk's sound, on the toolbar of the one that hears it; and this
//! desk's own, on the screen of the one that is heard.

use egui::{pos2, vec2, CursorIcon, Key, Response, Sense, Ui, WidgetInfo};
use egui_phosphor::regular as icons;

use crate::controls::{focus_ring, switch, text, MenuRow, MENU_WIDTH};
use crate::sound::SoundUi;
use crate::state::{Action, AppState, SessionUi};
use crate::theme::{Face, Palette};
use crate::views::session_toolbar::{aside, lasting_menu, Tool};

/// What one press of an arrow key is worth, in percent.
const NUDGE: u8 = 5;

/// Why the other desk is not heard, if it is not.
fn why_silent(session: &SessionUi) -> Option<String> {
    match &session.sound {
        SoundUi::On => None,
        SoundUi::Unknown => Some("Available once connected".into()),
        SoundUi::Off => Some("The other desk does not share its sound".into()),
        SoundUi::Older => Some("The other desk runs an older Remu that has no sound".into()),
        SoundUi::Failed(why) => Some(format!("The other desk cannot share its sound: {why}")),
        SoundUi::NoOutput(why) => Some(format!("This computer cannot play it: {why}")),
        SoundUi::SameComputer => {
            Some("Both desks are this one computer, and would hear themselves".into())
        }
    }
}

pub(super) fn tool(state: &AppState, session: &SessionUi) -> Tool<'static> {
    let silent = why_silent(session);
    let (glyph, label) = if state.saved.sound_muted {
        (icons::SPEAKER_X, "Muted")
    } else {
        (icons::SPEAKER_HIGH, "Sound")
    };
    let dim = silent.is_some();
    let about = silent.unwrap_or_else(|| "What the other computer plays, and how loud".into());
    Tool::new(glyph, label, about).dimmed(dim)
}

pub(super) fn menu(
    tool: &Response,
    p: &Palette,
    state: &AppState,
    session: &SessionUi,
    out: &mut Vec<Action>,
) {
    let (volume, muted) = (state.saved.sound_volume.min(100), state.saved.sound_muted);
    lasting_menu(tool, p, |ui| {
        if let Some(why) = why_silent(session) {
            aside(ui, p, &format!("{why}."));
            return;
        }
        if MenuRow::new("Mute").ticked(muted).show(ui, p).clicked() {
            out.push(Action::SetSound {
                volume,
                muted: !muted,
                keep: true,
            });
        }
        if let Some((volume, keep)) = slider(ui, p, volume, muted) {
            // Whoever reaches for the volume wants to hear something.
            out.push(Action::SetSound {
                volume,
                muted: false,
                keep,
            });
        }
    });
}

/// The volume in percent, dragged, clicked or nudged with the arrow keys.
/// Returns the new one, and whether the user is done with it.
fn slider(ui: &mut Ui, p: &Palette, volume: u8, muted: bool) -> Option<(u8, bool)> {
    const EDGE: f32 = 18.0;
    const NUMBER: f32 = 44.0;
    let size = vec2(ui.available_width().min(MENU_WIDTH), 36.0);
    let response = ui.allocate_response(size, Sense::click_and_drag());
    let rect = response.rect;
    let (left, right) = (rect.left() + EDGE, rect.right() - EDGE - NUMBER);

    let mut chosen = volume;
    if let Some(at) = response.interact_pointer_pos() {
        let part = ((at.x - left) / (right - left)).clamp(0.0, 1.0);
        chosen = (part * 100.0).round() as u8;
    }
    let mut done = response.drag_stopped() || response.clicked();
    if response.has_focus() {
        // Taken, so that they do not move the keyboard to another button.
        let arrows = egui::EventFilter {
            horizontal_arrows: true,
            ..Default::default()
        };
        ui.memory_mut(|m| m.set_focus_lock_filter(response.id, arrows));
        ui.input(|i| {
            let presses = |key| i.num_presses(key) as u8;
            let (more, less) = (presses(Key::ArrowRight), presses(Key::ArrowLeft));
            if more != less {
                chosen = chosen
                    .saturating_add(more.saturating_mul(NUDGE))
                    .min(100)
                    .saturating_sub(less.saturating_mul(NUDGE));
                done = true;
            }
        });
    }
    response.widget_info(|| WidgetInfo::slider(true, f64::from(chosen), "Volume"));

    let middle = rect.center().y;
    let x = egui::lerp(left..=right, f32::from(chosen) / 100.0);
    let ink = if muted { p.text_3 } else { p.blue };
    let painter = ui.painter();
    let groove = |from: f32, to: f32| {
        egui::Rect::from_min_max(pos2(from, middle - 2.0), pos2(to, middle + 2.0))
    };
    painter.rect_filled(groove(left, right), 2.0, p.edge);
    painter.rect_filled(groove(left, x), 2.0, ink);
    painter.circle_filled(pos2(x, middle), 8.0, egui::Color32::WHITE);
    let number = Face::Small.line_galley(ui.ctx(), &format!("{chosen}%"), p.text_2, NUMBER);
    let at = pos2(
        rect.right() - 10.0 - number.size().x,
        middle - number.size().y / 2.0,
    );
    ui.painter().galley(at, number, p.text_2);
    focus_ring(ui, &response, rect.shrink(2.0), 8, p.link);
    let changed = chosen != volume || done;
    response.on_hover_cursor(CursorIcon::PointingHand);
    changed.then_some((chosen, done))
}

/// Whether the desk that is in hears this computer, in a sentence.
pub(super) fn fact(session: &SessionUi) -> Option<String> {
    match &session.sound {
        SoundUi::On => Some("They can hear what this computer plays.".into()),
        SoundUi::Off => Some("They cannot hear this computer.".into()),
        SoundUi::Failed(why) => Some(format!("They cannot hear this computer: {why}.")),
        SoundUi::Older => {
            Some("They cannot hear this computer: their Remu is an older version.".into())
        }
        SoundUi::Unknown | SoundUi::NoOutput(_) | SoundUi::SameComputer => None,
    }
}

const SHARE: &str = "Share this computer's sound";

/// The host's switch. Left out where turning it would change nothing in this
/// session.
pub(super) fn share_switch(ui: &mut Ui, p: &Palette, session: &SessionUi, out: &mut Vec<Action>) {
    if !matches!(
        session.sound,
        SoundUi::On | SoundUi::Off | SoundUi::Failed(_)
    ) {
        return;
    }
    const GAP: f32 = 12.0;
    let words = Face::Body.line_galley(ui.ctx(), SHARE, p.text, f32::INFINITY);
    let size = vec2(40.0 + GAP + words.size().x, 24.0);
    ui.add_space(16.0);
    ui.allocate_ui_with_layout(
        size,
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = GAP;
            let mut on = session.permissions.sound;
            if switch(ui, p, SHARE, &mut on, true).changed() {
                out.push(Action::ShareSound(on));
            }
            text(ui, Face::Body, p.text, SHARE);
        },
    );
}

#[cfg(test)]
mod tests {
    use egui_kittest::kittest::{NodeT, Queryable};
    use remu_proto::SoundError;

    use super::*;
    use crate::views::session;
    use crate::views::test_support::{click_in, peer};

    const SIZE: egui::Vec2 = vec2(1200.0, 800.0);

    fn in_session(controller: bool, sound: SoundUi) -> AppState {
        let mut session = SessionUi::new(peer(987_654_321), controller);
        session.channels_open = true;
        session.pinned = true;
        session.sound = sound;
        AppState {
            session: Some(session),
            ..AppState::default()
        }
    }

    /// Only what was asked of the sound.
    fn asked(out: Vec<Action>) -> Vec<Action> {
        out.into_iter()
            .filter(|a| matches!(a, Action::SetSound { .. } | Action::ShareSound(_)))
            .collect()
    }

    #[test]
    fn muting_is_two_clicks_and_keeps_the_volume() {
        let at_60 = |muted| {
            let mut state = in_session(true, SoundUi::On);
            state.saved.sound_volume = 60;
            state.saved.sound_muted = muted;
            state
        };
        let out = click_in(SIZE, at_60(false), session::show, |h| {
            h.get_by_label("Sound").click();
            h.run_steps(3);
            h.get_by_label("Mute").click();
            h.run_steps(2);
            assert!(h.query_by_label("Mute").is_some(), "the menu stays");
        });
        let muted = Action::SetSound {
            volume: 60,
            muted: true,
            keep: true,
        };
        assert_eq!(asked(out), [muted]);

        let out = click_in(SIZE, at_60(true), session::show, |h| {
            h.get_by_label("Muted").click();
            h.run_steps(3);
            h.get_by_label("Mute").click();
        });
        let heard = Action::SetSound {
            volume: 60,
            muted: false,
            keep: true,
        };
        assert_eq!(asked(out), [heard]);
    }

    #[test]
    fn dragging_the_volume_is_heard_at_once_and_kept_when_let_go() {
        let state = in_session(true, SoundUi::On);
        let out = asked(click_in(SIZE, state, session::show, |h| {
            h.get_by_label("Sound").click();
            h.run_steps(3);
            let slider = h.get_by_label("Volume").rect();
            let at = |part: f32| pos2(egui::lerp(slider.x_range(), part), slider.center().y);
            h.drag_at(at(0.2));
            h.run_steps(2);
            h.hover_at(at(0.4));
            h.run_steps(2);
            h.drop_at(at(0.4));
            h.run_steps(2);
        }));
        let kept = |a: &Action| matches!(a, Action::SetSound { keep: true, .. });
        assert_eq!(out.iter().filter(|a| kept(a)).count(), 1, "{out:?}");
        assert!(kept(out.last().unwrap()));
        let volumes: Vec<u8> = out
            .iter()
            .filter_map(|a| match a {
                Action::SetSound { volume, .. } => Some(*volume),
                _ => None,
            })
            .collect();
        assert!(volumes.is_sorted() && volumes.len() > 2, "{volumes:?}");
        assert!((10..30).contains(&volumes[0]), "{volumes:?}");
        assert!((35..60).contains(volumes.last().unwrap()), "{volumes:?}");
    }

    #[test]
    fn a_desk_that_cannot_be_heard_says_why_and_offers_nothing() {
        for (sound, why) in [
            (SoundUi::Off, "does not share its sound"),
            (SoundUi::Older, "older Remu"),
            (
                SoundUi::Failed(SoundError::NoDevice),
                "there is no sound output device",
            ),
            (SoundUi::SameComputer, "this one computer"),
            (
                SoundUi::NoOutput("there is no sound output device".into()),
                "This computer cannot play it",
            ),
        ] {
            let out = click_in(SIZE, in_session(true, sound), session::show, |h| {
                h.get_by_label("Sound").click();
                h.run_steps(3);
                assert!(h.query_all_by_label_contains(why).count() > 0, "{why}");
                assert!(h.query_by_label("Mute").is_none());
                assert!(h.query_by_label("Volume").is_none());
            });
            assert_eq!(asked(out), []);
        }
    }

    #[test]
    fn whoever_is_being_controlled_sees_that_they_are_heard_and_can_stop_it() {
        let out = click_in(SIZE, in_session(false, SoundUi::On), session::show, |h| {
            assert!(h
                .query_by_label("They can hear what this computer plays.")
                .is_some());
            h.get_by_role_and_label(egui::accesskit::Role::CheckBox, SHARE)
                .click();
        });
        assert_eq!(asked(out), [Action::ShareSound(false)]);
    }

    #[test]
    fn a_switch_that_would_change_nothing_is_not_there() {
        click_in(
            SIZE,
            in_session(false, SoundUi::Older),
            session::show,
            |h| {
                assert!(h.query_by_label_contains("older version").is_some());
                assert!(h
                    .query_all_by_label(SHARE)
                    .all(|node| node.accesskit_node().role() != egui::accesskit::Role::CheckBox));
            },
        );
    }
}
