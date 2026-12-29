//! The desk being controlled. Nothing here hides itself: whoever sits at it
//! must see at a glance that somebody is in, who, and how to end it.

use egui::{Id, Rect, Ui};
use egui_phosphor::regular as icons;

use crate::controls::{button_row, note, text, Button};
use crate::mac_setup::{needs_granting, Permission};
use crate::screens::screen_pair;
use crate::state::{Action, AppState, SessionUi, SidePanel};
use crate::theme::Face;
use crate::views::session::{end_session, stage_in};
use crate::views::session_toolbar::display_name;
use crate::views::{centred, session_panels};

pub(super) fn show(ui: &mut Ui, state: &AppState, session: &SessionUi, out: &mut Vec<Action>) {
    let p = &state.palette;
    let window = ui.max_rect();
    let panel = session.panel != SidePanel::None;
    let area = stage_in(window, state, panel);
    if panel && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
        out.push(Action::SetPanel(SidePanel::None));
    }

    centred(ui, Id::new("remu-sharing"), area, 520.0, |ui| {
        let saved = session.remote_alias.as_deref().unwrap_or_default();
        screen_pair(ui, p, p.bg, Some(session.remote), saved, 0.0);
        ui.add_space(24.0);
        let remote = session.remote_label();
        let title = if session.channels_open {
            format!("{remote} is connected to this desk")
        } else {
            format!("{remote} is connecting to this desk")
        };
        text(ui, Face::Title, p.text, title);
        let claim = session.claims.as_deref().map(str::trim).unwrap_or_default();
        if session.remote_alias.is_none() && !claim.is_empty() {
            ui.add_space(2.0);
            let words = format!("It calls itself \u{201c}{claim}\u{201d}. Not in your desks.");
            text(ui, Face::Body, p.warn, words);
        }
        ui.add_space(8.0);
        let blocked = state.platform == "macos" && needs_granting(state.permissions.accessibility);
        for line in facts(session, blocked) {
            text(ui, Face::Body, p.text_2, line);
        }
        if blocked && session.permissions.input {
            ui.add_space(16.0);
            note(ui, p, |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                text(
                    ui,
                    Face::Body,
                    p.text,
                    "macOS does not let Remu use the mouse and keyboard yet.",
                );
                if Button::secondary("Allow accessibility")
                    .show(ui, p)
                    .clicked()
                {
                    out.push(Action::Allow(Permission::Accessibility));
                }
            });
        }
        ui.add_space(24.0);

        let offers = session.pending_offers();
        let (chat, files) = (
            match session.unread {
                0 => "Chat".to_owned(),
                n => format!("Chat ({n})"),
            },
            match offers {
                0 => "Files".to_owned(),
                n => format!("Files ({n})"),
            },
        );
        let pressed = button_row(
            ui,
            p,
            [
                Button::secondary(&chat).icon(icons::CHAT_CIRCLE).large(),
                Button::secondary(&files).icon(icons::FILE).large(),
                Button::end("End session").large(),
            ],
        );
        for (button, side) in pressed.iter().zip([SidePanel::Chat, SidePanel::Files]) {
            if button.clicked() {
                out.push(Action::SetPanel(if session.panel == side {
                    SidePanel::None
                } else {
                    side
                }));
            }
        }
        if pressed[2].clicked() {
            end_session(session, out);
        }
    });

    if panel {
        if area.right() < window.right() {
            let side = Rect::from_min_max(egui::pos2(area.right(), window.top()), window.max);
            session_panels::show(ui, p, session, side, out);
        } else {
            session_panels::float(ui.ctx(), p, session, window, out);
        }
    }
}

/// What the other desk can do right now, in sentences.
fn facts(session: &SessionUi, no_input_yet: bool) -> [String; 2] {
    let allowed = session.permissions;
    let shown = session.active_display_info().map_or_else(
        || "this screen".to_owned(),
        |d| display_name(&session.displays, d),
    );
    let mut first = if allowed.input && !no_input_yet {
        format!("They can see {shown} and use the mouse and keyboard.")
    } else {
        format!("They can only see {shown}.")
    };
    if allowed.display_switch && session.displays.len() > 1 {
        first.push_str(" They can switch to another display.");
    }
    let second = match (allowed.clipboard, allowed.files) {
        (true, true) => "The clipboard is shared, and they can send files.",
        (true, false) => "The clipboard is shared. They cannot send files.",
        (false, true) => "They can send files. The clipboard is not shared.",
        (false, false) => "The clipboard is not shared, and they cannot send files.",
    };
    [first, second.to_owned()]
}

#[cfg(test)]
mod tests {
    use egui_kittest::kittest::Queryable;
    use remu_input::permissions::PermissionState;

    use super::*;
    use crate::views::session;
    use crate::views::test_support::{click_in, peer};

    fn controlled(change: impl FnOnce(&mut SessionUi)) -> AppState {
        let mut session = SessionUi::new(peer(555_666_777), false);
        session.channels_open = true;
        change(&mut session);
        AppState {
            session: Some(session),
            ..AppState::default()
        }
    }

    const SIZE: egui::Vec2 = egui::vec2(1100.0, 700.0);

    #[test]
    fn a_stranger_is_called_by_its_number_and_its_own_name_is_a_claim() {
        let state = controlled(|s| s.claims = Some("Reception PC".into()));
        click_in(SIZE, state, session::show, |h| {
            assert!(h
                .query_by_label("555 666 777 is connected to this desk")
                .is_some());
            assert!(h
                .query_by_label("It calls itself \u{201c}Reception PC\u{201d}. Not in your desks.")
                .is_some());
        });
    }

    #[test]
    fn what_they_can_do_follows_the_settings_and_what_macos_allows() {
        let mut session = SessionUi::new(peer(555_666_777), false);
        assert_eq!(
            facts(&session, false)[0],
            "They can see this screen and use the mouse and keyboard."
        );
        assert_eq!(facts(&session, true)[0], "They can only see this screen.");
        session.permissions.input = false;
        session.permissions.files = false;
        let said = facts(&session, false);
        assert_eq!(said[0], "They can only see this screen.");
        assert!(said[1].contains("cannot send files"), "{said:?}");
    }

    #[test]
    fn a_mac_that_cannot_be_typed_on_yet_offers_the_way_out() {
        let mut state = controlled(|_| {});
        state.platform = "macos".into();
        state.permissions.accessibility = PermissionState::Denied;
        let out = click_in(SIZE, state, session::show, |h| {
            h.get_by_label("Allow accessibility").click();
        });
        assert_eq!(out, [Action::Allow(Permission::Accessibility)]);
    }

    #[test]
    fn ending_it_takes_one_click() {
        let out = click_in(SIZE, controlled(|_| {}), session::show, |h| {
            h.get_by_label("End session").click();
        });
        assert_eq!(out, [Action::EndSession]);
    }
}
