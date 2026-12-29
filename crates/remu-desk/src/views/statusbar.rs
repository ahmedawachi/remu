//! The one-line footer: build, relay, status, platform.

use egui::{Align, Layout, Stroke};

use crate::state::{Action, AppState};
use crate::theme::{space, text};

pub fn show(ui: &mut egui::Ui, state: &AppState, out: &mut Vec<Action>) {
    let palette = &state.palette;
    let line = ui.available_rect_before_wrap();
    ui.painter()
        .hline(line.x_range(), line.min.y, Stroke::new(1.0, palette.border));

    ui.horizontal(|ui| {
        ui.add_space(space::XS);
        cell(ui, state, &format!("Remu · v{}", state.version));
        cell(
            ui,
            state,
            &format!("Relay: {}", state.settings.effective_relay_url()),
        );
        cell(ui, state, &format!("Status: {}", state.link.label()));
        if !state.secret_backend_is_keychain {
            // Said out loud rather than downgrading silently: the password is
            // sitting in a file, not in the OS keychain.
            ui.label(
                egui::RichText::new("Secrets: file (no OS keychain)")
                    .size(text::SECTION)
                    .color(palette.warning),
            )
            .on_hover_text(
                "No OS keychain was reachable, so secrets are kept in a 0600 file \
                 beside the settings.",
            );
        }
        if let Some(notice) = state.desk_id.notice() {
            ui.label(
                egui::RichText::new(notice.short)
                    .size(text::SECTION)
                    .color(palette.warning),
            )
            .on_hover_text(notice.detail);
        }
        if crate::mac_setup::reminder_visible(&state.permissions, &state.mac_setup) {
            // What is left of the setup card after "Not now": small, but one
            // click from bringing it back.
            let reminder = ui.add(
                egui::Label::new(
                    egui::RichText::new("Permissions needed")
                        .size(text::SECTION)
                        .color(palette.warning)
                        .underline(),
                )
                .sense(egui::Sense::click()),
            );
            if reminder
                .on_hover_text("This Mac cannot be controlled until Remu is allowed to.")
                .clicked()
            {
                out.push(Action::ShowMacSetup);
            }
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            cell(ui, state, &state.platform);
        });
    });
}

fn cell(ui: &mut egui::Ui, state: &AppState, body: &str) {
    ui.label(
        egui::RichText::new(body)
            .size(text::SECTION)
            .color(state.palette.fg_muted),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::test_support::populated;

    #[test]
    fn draws_against_a_default_and_a_populated_state() {
        for state in [AppState::default(), populated()] {
            let mut out = Vec::new();
            egui::__run_test_ui(|ui| show(ui, &state, &mut out));
            assert!(out.is_empty(), "drawing alone asks for nothing");
        }
    }

    #[test]
    fn a_desk_that_could_not_read_its_identity_says_so() {
        use egui_kittest::kittest::Queryable;

        let mut state = AppState::default();
        state.desk_id.key = crate::vault::KeyStatus::Unreadable("denied".into());
        let mut harness = egui_kittest::Harness::builder()
            .with_size(egui::vec2(1180.0, 28.0))
            .build_ui(|ui| show(ui, &state, &mut Vec::new()));
        harness.run();
        harness.get_by_label("Temporary ID");
    }

    #[test]
    fn the_permissions_reminder_brings_the_setup_card_back() {
        use egui_kittest::kittest::Queryable;
        use remu_input::permissions::PermissionState;

        let mut state = AppState::default();
        state.permissions.screen_recording = PermissionState::Denied;
        state.mac_setup.hidden = true;
        let mut harness = egui_kittest::Harness::builder()
            .with_size(egui::vec2(1180.0, 28.0))
            .build_ui_state(
                |ui, (state, out): &mut (AppState, Vec<Action>)| show(ui, state, out),
                (state, Vec::new()),
            );
        harness.run();
        harness.get_by_label("Permissions needed").click();
        harness.run();
        assert_eq!(harness.state().1, vec![Action::ShowMacSetup]);
    }
}
