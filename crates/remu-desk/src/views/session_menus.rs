//! The menus on the session toolbar.

use crate::special_keys;
use crate::stage_view::ViewMode;
use crate::state::{Action, SessionUi};
use crate::theme::Palette;
use crate::widgets;

/// Wide enough for the longest entry, so a menu does not change width with
/// the host's system.
const MENU_WIDTH: f32 = 230.0;

/// Combinations this computer keeps for itself, for the host to be sent.
pub fn keys(ui: &mut egui::Ui, palette: &Palette, session: &SessionUi, out: &mut Vec<Action>) {
    let button = widgets::ghost_button(ui, palette, "Keys", false, session.input_reaches_host())
        .on_hover_text("Send shortcuts this computer would act on itself")
        .on_disabled_hover_text(session.why_no_input());
    egui::Popup::menu(&button).show(|ui| {
        ui.set_min_width(MENU_WIDTH);
        let sections = special_keys::menu(session.host_os);
        if session.host_os.is_none() {
            widgets::hint(
                ui,
                palette,
                "The other desk runs an older Remu\nthat does not say which system it is on.",
            );
        }
        for section in sections {
            if let Some(title) = section.title {
                ui.add_space(crate::theme::space::XS);
                widgets::section_title(ui, palette, title);
            }
            for key in section.keys {
                let entry = ui
                    .add_enabled(key.send.is_some(), egui::Button::new(key.label))
                    .on_hover_text(key.about)
                    .on_disabled_hover_text(key.about);
                if let (true, Some(send)) = (entry.clicked(), key.send) {
                    out.push(Action::SendSpecialKey(send));
                }
                if key.send.is_none() {
                    // Said outright: a greyed entry alone reads as broken.
                    widgets::hint(
                        ui,
                        palette,
                        "Windows refuses it from any app;\nuse Task Manager.",
                    );
                }
            }
        }
    });
}

/// How the remote picture is shown.
pub fn view(ui: &mut egui::Ui, palette: &Palette, session: &SessionUi, out: &mut Vec<Action>) {
    let button = widgets::ghost_button(ui, palette, "View", false, true)
        .on_hover_text("How the other screen is shown here");
    egui::Popup::menu(&button).show(|ui| {
        ui.set_min_width(MENU_WIDTH);
        for (mode, label, about) in [
            (
                ViewMode::Fit,
                "Fit to window",
                "The whole screen, as large as fits",
            ),
            (
                ViewMode::Original,
                "Original size",
                "One pixel of the picture per pixel of this screen.\n\
                 Move the pointer to an edge to see the rest;\n\
                 while only viewing, drag or scroll.",
            ),
        ] {
            let chosen = session.view_mode == mode;
            if ui
                .add(egui::Button::selectable(chosen, label))
                .on_hover_text(about)
                .clicked()
                && !chosen
            {
                out.push(Action::SetViewMode(mode));
            }
        }
        ui.separator();
        if ui
            .button("Fullscreen")
            .on_hover_text("Rest the pointer on the top edge for the toolbar")
            .clicked()
        {
            out.push(Action::ToggleFullscreen);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::test_support::peer;
    use egui_kittest::kittest::Queryable;
    use egui_kittest::Harness;
    use remu_proto::DeskOs;

    fn controlling(host_os: Option<DeskOs>) -> SessionUi {
        let mut session = SessionUi::new(peer(987_654_321), true);
        session.channels_open = true;
        session.host_os = host_os;
        session
    }

    type Menu = fn(&mut egui::Ui, &Palette, &SessionUi, &mut Vec<Action>);

    fn harness(menu: Menu, session: SessionUi) -> Harness<'static, (SessionUi, Vec<Action>)> {
        Harness::builder()
            .with_size(egui::vec2(700.0, 900.0))
            .build_ui_state(
                move |ui, (session, out): &mut (SessionUi, Vec<Action>)| {
                    menu(ui, &Palette::DARK, session, out);
                },
                (session, Vec::new()),
            )
    }

    #[test]
    fn the_view_menu_changes_the_size_and_choosing_the_current_one_does_nothing() {
        let mut harness = harness(view, controlling(None));
        for label in ["Fit to window", "Original size"] {
            harness.get_by_label("View").click();
            harness.run();
            harness.get_by_label(label).click();
            harness.run();
        }
        assert_eq!(
            harness.state().1,
            vec![Action::SetViewMode(ViewMode::Original)]
        );
    }

    #[test]
    fn choosing_task_manager_sends_its_chord_once() {
        let mut harness = harness(keys, controlling(Some(DeskOs::Windows)));
        harness.get_by_label("Keys").click();
        harness.run();
        harness
            .get_by_label("Task Manager (Ctrl+Shift+Esc)")
            .click();
        harness.run();
        let sent = &harness.state().1;
        assert!(
            matches!(
                sent.as_slice(),
                [Action::SendSpecialKey(special_keys::Send::Keys(_))]
            ),
            "{sent:?}"
        );
    }

    #[test]
    fn ctrl_alt_del_on_windows_sends_nothing_when_clicked() {
        let mut harness = harness(keys, controlling(Some(DeskOs::Windows)));
        harness.get_by_label("Keys").click();
        harness.run();
        harness.get_by_label("Ctrl+Alt+Del").click();
        harness.run();
        assert!(harness.state().1.is_empty(), "{:?}", harness.state().1);
    }

    #[test]
    fn the_keys_menu_does_not_open_while_the_host_refuses_input() {
        let mut session = controlling(Some(DeskOs::Macos));
        session.permissions.input = false;
        let mut harness = harness(keys, session);
        harness.get_by_label("Keys").click();
        harness.run();
        assert!(harness.query_by_label("Cmd+Tab").is_none());
    }
}
