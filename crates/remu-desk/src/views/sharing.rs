//! The desk being controlled. Nothing here hides itself: whoever sits at it
//! must see at a glance that somebody is in, who, and how to end it.

use egui::{pos2, vec2, Align, Id, Layout, Rect, Response, Stroke, Ui, UiBuilder};
use egui_phosphor::regular as icons;

use crate::controls::{button_row, note, text, text_line, Button};
use crate::mac_setup::{needs_granting, Permission};
use crate::screens::{desk_screen, screen_pair};
use crate::state::{Action, AppState, SessionUi, SidePanel};
use crate::theme::Face;
use crate::views::session::{end_session, stage_in, PANEL_WIDTH};
use crate::views::session_displays::display_name;
use crate::views::{banners, centred, session_panels, session_sound};

/// The height of what stays along the top while a panel takes the room.
const STRIP: f32 = 64.0;

pub(super) fn show(ui: &mut Ui, state: &AppState, session: &SessionUi, out: &mut Vec<Action>) {
    let p = &state.palette;
    let window = ui.max_rect();
    let panel = session.panel != SidePanel::None;
    if panel && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
        out.push(Action::SetPanel(SidePanel::None));
    }
    let stage = stage_in(window, state, panel);
    // Under the strip that says who is in, where there is one.
    let page = if panel && stage.right() >= window.right() {
        Rect::from_min_max(
            pos2(stage.left(), stage.top() + STRIP),
            pos2(stage.right() - PANEL_WIDTH, stage.bottom()),
        )
    } else {
        stage
    };
    banners::on_page(ui, state, page, out);
    if !panel {
        whole(ui, state, session, stage, out);
    } else if stage.right() < window.right() {
        whole(ui, state, session, stage, out);
        let side = Rect::from_min_max(pos2(stage.right(), window.top()), window.max);
        session_panels::show(ui, p, state, session, side, out);
    } else {
        // The other side can open the panel by offering a file, so it must
        // never be what hides who is in or the way to end it.
        let (top, below) = stage.split_top_bottom_at_y(stage.top() + STRIP);
        strip(ui, state, session, top, out);
        let (rest, side) = below.split_left_right_at_x(below.right() - PANEL_WIDTH);
        centred(ui, Id::new("remu-sharing-rest"), rest, 520.0, |ui| {
            for line in facts(session, blocked(state), yours_first(state)) {
                text(ui, Face::Body, p.text_2, line);
            }
            session_sound::share_switch(ui, p, session, out);
            ui.add_space(20.0);
            let (chat, files) = panel_labels(session);
            let buttons = button_row(ui, p, panel_buttons(&chat, &files));
            choose_panel(session, &buttons, out);
        });
        session_panels::show(ui, p, state, session, side, out);
    }
}

/// Whether macOS keeps the other desk's mouse and keyboard out for now.
fn blocked(state: &AppState) -> bool {
    state.platform == "macos" && needs_granting(state.permissions.accessibility)
}

/// Whether theirs waits while this computer's own mouse and keyboard are used.
fn yours_first(state: &AppState) -> bool {
    state.saved.pauses_for_local_input() && state.local_input_unseen.is_none()
}

/// Whether the name on this screen is only what the other desk calls itself,
/// which has to be said: a caller picks its name to be believed.
fn named_by_itself(session: &SessionUi) -> bool {
    session.remote_alias.is_none() && session.remote_name().is_some()
}

/// Who is in and the way to end it, for a window with no room for that beside
/// an open panel.
fn strip(ui: &mut Ui, state: &AppState, session: &SessionUi, rect: Rect, out: &mut Vec<Action>) {
    let p = &state.palette;
    ui.painter().rect_filled(rect, 0.0, p.surface);
    ui.painter().hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        Stroke::new(1.0, p.line),
    );
    let row = UiBuilder::new()
        .max_rect(rect.shrink2(vec2(16.0, 0.0)))
        .layout(Layout::right_to_left(Align::Center));
    ui.scope_builder(row, |ui| {
        ui.spacing_mut().item_spacing = vec2(12.0, 0.0);
        if Button::end("End session").show(ui, p).clicked() {
            end_session(session, out);
        }
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            let saved = session.remote_alias.as_deref().unwrap_or_default();
            desk_screen(ui, Some(session.remote), saved, 44.0);
            ui.vertical(|ui| {
                ui.add_space((STRIP - Face::Strong.line() - Face::Small.line()) / 2.0);
                text_line(ui, Face::Strong, p.text, session.remote_label());
                let id = session.remote.grouped();
                let (words, ink) = if named_by_itself(session) {
                    (format!("{id}. Named by itself, not in your desks."), p.warn)
                } else if session.channels_open {
                    (format!("{id}. Connected to this desk."), p.text_2)
                } else {
                    (format!("{id}. Connecting to this desk."), p.text_2)
                };
                text_line(ui, Face::Small, ink, words);
            });
        });
    });
}

fn panel_labels(session: &SessionUi) -> (String, String) {
    let count = |name: &str, n: usize| match n {
        0 => name.to_owned(),
        n => format!("{name} ({n})"),
    };
    (
        count("Chat", session.unread),
        count("Files", session.files_to_see()),
    )
}

fn panel_buttons<'a>(chat: &'a str, files: &'a str) -> [Button<'a>; 2] {
    [
        Button::secondary(chat).icon(icons::CHAT_CIRCLE).large(),
        Button::secondary(files).icon(icons::FILE).large(),
    ]
}

/// Each button opens its panel, and closes it again.
fn choose_panel(session: &SessionUi, buttons: &[Response], out: &mut Vec<Action>) {
    for (button, side) in buttons.iter().zip([SidePanel::Chat, SidePanel::Files]) {
        if button.clicked() {
            out.push(Action::SetPanel(if session.panel == side {
                SidePanel::None
            } else {
                side
            }));
        }
    }
}

/// Everything about the session, in the middle of `area`.
fn whole(ui: &mut Ui, state: &AppState, session: &SessionUi, area: Rect, out: &mut Vec<Action>) {
    let p = &state.palette;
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
        if session.remote_name().is_some() {
            ui.add_space(2.0);
            text(ui, Face::Mono, p.text_2, session.remote.grouped());
        }
        if named_by_itself(session) {
            ui.add_space(2.0);
            let warning = "That is the name it gives itself. It is not in your desks.";
            text(ui, Face::Body, p.warn, warning);
        }
        ui.add_space(8.0);
        let blocked = blocked(state);
        for line in facts(session, blocked, yours_first(state)) {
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
        session_sound::share_switch(ui, p, session, out);
        ui.add_space(24.0);

        let (chat, files) = panel_labels(session);
        let [chat, files] = panel_buttons(&chat, &files);
        let end = Button::end("End session").large();
        let pressed = button_row(ui, p, [chat, files, end]);
        choose_panel(session, &pressed[..2], out);
        if pressed[2].clicked() {
            end_session(session, out);
        }
    });
}

/// What the other desk can do right now, in sentences.
fn facts(session: &SessionUi, no_input_yet: bool, yours_first: bool) -> Vec<String> {
    let allowed = session.permissions;
    let shown = session.active_display_info().map_or_else(
        || "this screen".to_owned(),
        |d| display_name(&session.displays, d),
    );
    let controls = allowed.input && !no_input_yet;
    let mut first = if controls {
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
    let yours = "While you use this computer yourself, they have to wait.";
    std::iter::once(first)
        .chain((controls && yours_first).then(|| yours.to_owned()))
        .chain([second.to_owned()])
        .chain(session_sound::fact(session))
        .collect()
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
    fn a_strangers_own_name_stands_with_its_number_and_is_called_a_claim() {
        let claim = "That is the name it gives itself. It is not in your desks.";
        let state = controlled(|s| s.claims = Some("Reception PC".into()));
        click_in(SIZE, state, session::show, |h| {
            for words in [
                "Reception PC is connected to this desk",
                "555 666 777",
                claim,
            ] {
                assert!(h.query_by_label(words).is_some(), "{words}");
            }
        });
        let saved = controlled(|s| {
            s.claims = Some("Reception PC".into());
            s.remote_alias = Some("Site office".into());
        });
        click_in(SIZE, saved, session::show, |h| {
            let title = "Site office is connected to this desk";
            assert!(h.query_by_label(title).is_some());
            assert!(h.query_by_label("555 666 777").is_some());
            assert!(h.query_by_label(claim).is_none());
        });
    }

    #[test]
    fn what_they_can_do_follows_the_settings_and_what_macos_allows() {
        let mut session = SessionUi::new(peer(555_666_777), false);
        assert_eq!(
            facts(&session, false, false)[0],
            "They can see this screen and use the mouse and keyboard."
        );
        let waits = |said: &[String]| said.iter().any(|line| line.contains("have to wait"));
        assert!(waits(&facts(&session, false, true)));
        assert!(!waits(&facts(&session, false, false)));
        assert!(
            !waits(&facts(&session, true, true)),
            "nothing of theirs to wait"
        );
        assert_eq!(
            facts(&session, true, true)[0],
            "They can only see this screen."
        );
        session.permissions.input = false;
        session.permissions.files = false;
        let said = facts(&session, false, true);
        assert_eq!(said[0], "They can only see this screen.");
        assert!(said[1].contains("cannot send files"), "{said:?}");
        assert_eq!(said.len(), 2, "{said:?}");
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

    #[test]
    fn no_panel_ever_covers_the_way_to_end_it() {
        for panel in [SidePanel::None, SidePanel::Files, SidePanel::Chat] {
            for (width, height) in [
                (640.0, 520.0),
                (700.0, 760.0),
                (859.0, 520.0),
                (900.0, 600.0),
            ] {
                for platform in ["macos", "windows"] {
                    let mut state = controlled(|s| {
                        s.claims = Some("Reception PC".into());
                        s.panel = panel;
                    });
                    state.platform = platform.into();
                    let out = click_in(vec2(width, height), state, session::show, |h| {
                        assert!(h.query_all_by_label_contains("555 666 777").count() > 0);
                        h.get_by_label("End session").click();
                    });
                    assert_eq!(
                        out,
                        [Action::EndSession],
                        "{panel:?} at {width} by {height} on {platform}"
                    );
                }
            }
        }
    }

    #[test]
    fn the_other_panel_is_one_click_away_in_a_narrow_window() {
        let state = controlled(|s| {
            s.panel = SidePanel::Files;
            s.unread = 2;
        });
        let out = click_in(vec2(640.0, 520.0), state, session::show, |h| {
            h.get_by_label("Chat (2)").click();
        });
        assert_eq!(out, [Action::SetPanel(SidePanel::Chat)]);
    }
}
