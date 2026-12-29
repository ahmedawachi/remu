//! Identity, connection, security and OS permissions.
//!
//! Every control edits a clone of [`AppState::settings`] and the whole draft is
//! reported once, at the end, if anything moved. That keeps the view pure while
//! still letting a checkbox feel instant: the widget already drew the new value
//! this frame.

use egui::FontId;
use remu_proto::{AcceptPolicy, Quality, Theme};

use remu_autostart::State;

use crate::autostart::Autostart;
use crate::mac_setup::Permission;
use crate::state::{Action, AppState, Edit};
use crate::theme::space;
use crate::{views, widgets};

pub fn show(ui: &mut egui::Ui, state: &AppState, out: &mut Vec<Action>) {
    let palette = &state.palette;
    let mut draft = state.settings.clone();

    // The shell owns the scroll container; nesting a second one here made the
    // inner area claim the full viewport height and stretched every card.
    {
        // Clamped to what is actually available. A bare `set_max_width(980)`
        // forces the Ui wider than the panel on a default-sized window, which
        // pushed the right-hand column past the window edge and clipped every
        // hint and permission pill in it.
        ui.set_max_width(ui.available_width().min(980.0));
        ui.columns(2, |cols| {
            identity(&mut cols[0], state, &mut draft, out);
            connection(&mut cols[0], state, &mut draft, out);
            security(&mut cols[1], state, &mut draft, out);
            permissions(&mut cols[1], state, &mut draft, out);
        });

        ui.add_space(space::MD);
        ui.horizontal(|ui| {
            if widgets::primary_button(ui, palette, "Save settings", true).clicked() {
                out.push(Action::SaveSettings);
            }
            widgets::hint(
                ui,
                palette,
                "Quality changes apply to new sessions. Permission changes apply as soon as they are saved.",
            );
        });
    }

    if draft != state.settings {
        out.push(Action::Edit(Edit::Settings(Box::new(draft))));
    }
}

fn identity(
    ui: &mut egui::Ui,
    state: &AppState,
    draft: &mut remu_proto::Settings,
    out: &mut Vec<Action>,
) {
    let palette = &state.palette;
    widgets::card(palette).show(ui, |ui| {
        widgets::section_title(ui, palette, "Identity");
        field_label(ui, state, "Alias");
        ui.add(
            egui::TextEdit::singleline(&mut draft.alias)
                .id_salt("settings-alias")
                .hint_text("Shown to remote peers")
                .desired_width(f32::INFINITY),
        );

        ui.add_space(space::SM);
        field_label(ui, state, "Theme");
        ui.horizontal(|ui| {
            for (theme, label) in [
                (Theme::Dark, "Dark"),
                (Theme::Light, "Light"),
                (Theme::System, "System"),
            ] {
                ui.radio_value(&mut draft.theme, theme, label);
            }
        });

        ui.add_space(space::SM);
        field_label(ui, state, "Starting");
        autostart(ui, state, out);
        ui.checkbox(
            &mut draft.start_minimized,
            "Start with the window minimized",
        );
    });
    ui.add_space(space::MD);
}

/// Not part of the draft: the system keeps it, and the box shows what it says.
fn autostart(ui: &mut egui::Ui, state: &AppState, out: &mut Vec<Action>) {
    let palette = &state.palette;
    let mut on = state.autostart == Autostart::Known(State::On);
    let available = matches!(state.autostart, Autostart::Known(_));
    let label = "Start Remu when I sign in to this computer";
    if ui
        .add_enabled(available, egui::Checkbox::new(&mut on, label))
        .changed()
    {
        out.push(Action::SetAutostart(on));
    }
    let note = match &state.autostart {
        Autostart::Unavailable(why) => why.clone(),
        Autostart::Known(State::Elsewhere(what)) => {
            format!("Another copy is set to start instead: {what}. Tick this to start this one.")
        }
        Autostart::Known(State::SwitchedOff) => {
            "Switched off in this computer's own startup settings. Tick this to switch it back on."
                .to_owned()
        }
        Autostart::Known(State::On) if state.platform == "macos" => {
            "macOS can still switch it off, in System Settings › General › Login Items.".to_owned()
        }
        Autostart::Known(_) => return,
    };
    widgets::hint(ui, palette, &note);
}

fn connection(
    ui: &mut egui::Ui,
    state: &AppState,
    draft: &mut remu_proto::Settings,
    out: &mut Vec<Action>,
) {
    let palette = &state.palette;
    widgets::card(palette).show(ui, |ui| {
        widgets::section_title(ui, palette, "Connection");

        field_label(ui, state, "Relay server URL");
        ui.add(
            egui::TextEdit::singleline(&mut draft.relay_url)
                .id_salt("settings-relay-url")
                .hint_text(format!(
                    "{} (Remu's public server)",
                    remu_proto::settings::DEFAULT_RELAY_URL
                ))
                .desired_width(f32::INFINITY),
        );
        widgets::hint(
            ui,
            palette,
            "Desks find each other through this server; the screen, input and \
             files then flow directly between them. Leave it as \
             wss://remu.guardyn.dev (or empty) to use Remu's public server. \
             Running your own? Enter its address, for example \
             wss://relay.example.com.",
        );

        field_label(ui, state, "Relay token (optional)");
        ui.add(
            egui::TextEdit::singleline(&mut draft.relay_token)
                .id_salt("settings-relay-token")
                .password(true)
                .desired_width(f32::INFINITY),
        );
        widgets::hint(
            ui,
            palette,
            "Only for a private relay started with a token. Never sent to \
             Remu's public server.",
        );

        ui.add_space(space::SM);
        if widgets::secondary_button(ui, palette, "Reconnect relay", true).clicked() {
            out.push(Action::ReconnectRelay);
        }

        ui.add_space(space::MD);
        field_label(ui, state, "TURN relay URL (optional)");
        ui.add(
            egui::TextEdit::singleline(&mut draft.turn.url)
                .id_salt("settings-turn-url")
                .hint_text("turn:turn.example.com:3478")
                .desired_width(f32::INFINITY),
        );
        field_label(ui, state, "TURN username");
        ui.add(
            egui::TextEdit::singleline(&mut draft.turn.username)
                .id_salt("settings-turn-user")
                .desired_width(f32::INFINITY),
        );
        field_label(ui, state, "TURN credential");
        ui.add(
            egui::TextEdit::singleline(&mut draft.turn.credential)
                .id_salt("settings-turn-credential")
                .password(true)
                .desired_width(f32::INFINITY),
        );
        widgets::hint(
            ui,
            palette,
            "Configure a TURN server to connect across strict corporate NATs \
             and firewalls. Not needed on a local network.",
        );

        ui.add_space(space::MD);
        field_label(ui, state, "Quality");
        ui.horizontal(|ui| {
            for (quality, label) in [
                (Quality::Low, "Low"),
                (Quality::Balanced, "Balanced"),
                (Quality::Sharp, "Sharp"),
            ] {
                ui.radio_value(&mut draft.quality, quality, label);
            }
        });
        let (bitrate, fps) = draft.quality.targets();
        widgets::hint(
            ui,
            palette,
            &format!("Targets {bitrate} kbps at {fps} fps."),
        );
    });
    ui.add_space(space::MD);
}

fn security(
    ui: &mut egui::Ui,
    state: &AppState,
    draft: &mut remu_proto::Settings,
    out: &mut Vec<Action>,
) {
    let palette = &state.palette;
    widgets::card(palette).show(ui, |ui| {
        widgets::section_title(ui, palette, "Security");

        field_label(ui, state, "When someone asks to connect");
        for (policy, label) in [
            (AcceptPolicy::Prompt, "Always ask me"),
            (
                AcceptPolicy::PasswordOrPrompt,
                "Let the unattended password in, otherwise ask",
            ),
            (AcceptPolicy::Always, "Accept everything"),
        ] {
            ui.radio_value(&mut draft.accept_policy, policy, label);
        }
        if draft.accept_policy == AcceptPolicy::Always {
            ui.label(
                egui::RichText::new(
                    "Anyone who knows this desk's ID can take it over without being asked.",
                )
                .size(12.0)
                .color(palette.danger),
            );
        }

        ui.add_space(space::SM);
        ui.checkbox(&mut draft.allow_input, "Allow remote keyboard & mouse");
        ui.checkbox(&mut draft.allow_files, "Allow remote file transfer");
        ui.checkbox(&mut draft.allow_clipboard, "Sync clipboard during sessions");
        ui.checkbox(
            &mut draft.allow_display_switch,
            "Let the other desk choose which display it sees",
        );

        ui.add_space(space::SM);
        field_label(ui, state, "Unattended access password");
        ui.add(
            egui::TextEdit::singleline(&mut draft.unattended_password)
                .id_salt("settings-unattended")
                .password(true)
                .hint_text("Empty = ask on every connection")
                .desired_width(f32::INFINITY),
        );
        widgets::hint(
            ui,
            palette,
            "Peers who prove this password connect without a prompt. \
             Leave it empty to always ask.",
        );
        if !draft.unattended_password.is_empty() && !draft.unattended_enabled() {
            // Otherwise a user sets a password, sees it saved, and never learns
            // that the policy above is still refusing to honour it.
            ui.label(
                egui::RichText::new(
                    "This password is ignored while the policy is \"Always ask me\".",
                )
                .size(12.0)
                .color(palette.warning),
            );
        }

        ui.add_space(space::SM);
        field_label(ui, state, "Save received files to");
        ui.horizontal(|ui| {
            // Room kept for the button beside it, which sizes to its label.
            const CHOOSE_WIDTH: f32 = 84.0;
            ui.add(
                egui::TextEdit::singleline(&mut draft.download_dir)
                    .id_salt("settings-download-dir")
                    .hint_text("Empty = your Downloads folder")
                    .desired_width((ui.available_width() - CHOOSE_WIDTH).max(80.0)),
            );
            if widgets::secondary_button(ui, palette, "Choose…", true).clicked() {
                out.push(Action::ChooseDownloadDir);
            }
        });
        widgets::hint(
            ui,
            palette,
            "Files from the other desk are saved here once you accept them. A desk \
             that let a session in without asking takes its files without asking too.",
        );
    });
    ui.add_space(space::MD);
}

fn permissions(
    ui: &mut egui::Ui,
    state: &AppState,
    draft: &mut remu_proto::Settings,
    out: &mut Vec<Action>,
) {
    let palette = &state.palette;
    widgets::card(palette).show(ui, |ui| {
        widgets::section_title(ui, palette, "System permissions");
        // The same rows as the home screen's setup card, so the one-click
        // "Allow" and the steps are identical wherever someone looks.
        for permission in Permission::ALL {
            views::mac_setup::row(ui, state, permission, out);
        }
        if crate::mac_setup::has_mac_permissions(&state.permissions) {
            ui.checkbox(
                &mut draft.mac_setup_auto_open,
                views::mac_setup::AUTO_OPEN_SETTING,
            );
        }
        widgets::hint(
            ui,
            palette,
            "Only needed on the Mac whose screen is shared.",
        );
    });
}

fn field_label(ui: &mut egui::Ui, state: &AppState, label: &str) {
    ui.add_space(space::XS);
    ui.label(
        egui::RichText::new(label)
            .font(FontId::proportional(12.0))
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
        }
    }

    #[test]
    fn an_untouched_settings_screen_reports_no_edit() {
        // The draft-and-compare pattern must not report a change every frame,
        // or the runtime would save on every repaint.
        let state = AppState::default();
        let mut out = Vec::new();
        egui::__run_test_ui(|ui| show(ui, &state, &mut out));
        assert!(
            !out.iter().any(|a| matches!(a, Action::Edit(_))),
            "drawing alone must not look like an edit: {out:?}"
        );
    }

    fn settings_harness(
        state: AppState,
    ) -> egui_kittest::Harness<'static, (AppState, Vec<Action>)> {
        egui_kittest::Harness::builder()
            .with_size(egui::vec2(1100.0, 900.0))
            .build_ui_state(
                |ui, (state, out): &mut (AppState, Vec<Action>)| show(ui, state, out),
                (state, Vec::new()),
            )
    }

    #[test]
    fn settings_asks_for_a_missing_permission_in_one_click() {
        use egui_kittest::kittest::Queryable;
        use remu_input::permissions::PermissionState;
        let mut state = AppState::default();
        state.permissions.accessibility = PermissionState::Denied;
        let mut harness = settings_harness(state);
        harness.state_mut().1.clear();
        harness.get_by_label("Allow accessibility").click();
        harness.run();
        assert_eq!(
            harness.state().1,
            vec![Action::Allow(Permission::Accessibility)]
        );
    }

    const AUTOSTART: &str = "Start Remu when I sign in to this computer";

    #[test]
    fn the_sign_in_checkbox_shows_the_system_and_asks_it_to_change() {
        use egui_kittest::kittest::Queryable;
        for (state, asked) in [
            (State::Off, true),
            (State::On, false),
            (State::SwitchedOff, true),
            (State::Elsewhere("/old/remu".into()), true),
        ] {
            let mut harness = settings_harness(AppState {
                autostart: Autostart::Known(state),
                ..AppState::default()
            });
            harness.state_mut().1.clear();
            harness.get_by_label(AUTOSTART).click();
            harness.run();
            assert_eq!(harness.state().1, vec![Action::SetAutostart(asked)]);
        }
    }

    #[test]
    fn a_copy_that_cannot_start_at_sign_in_says_why_and_cannot_be_ticked() {
        use egui_kittest::kittest::Queryable;
        let mut harness = settings_harness(AppState {
            autostart: Autostart::Unavailable("Move Remu to Applications first.".into()),
            ..AppState::default()
        });
        harness.state_mut().1.clear();
        harness.get_by_label(AUTOSTART).click();
        harness.run();
        assert!(harness.state().1.is_empty());
        assert!(harness
            .query_by_label("Move Remu to Applications first.")
            .is_some());
    }

    #[test]
    fn the_automatic_opening_checkbox_edits_the_setting() {
        use egui_kittest::kittest::Queryable;
        use remu_input::permissions::PermissionState;
        let mut state = AppState::default();
        state.permissions.screen_recording = PermissionState::Denied;
        state.permissions.accessibility = PermissionState::Granted;
        let mut harness = settings_harness(state);
        harness.state_mut().1.clear();
        harness
            .get_by_label(views::mac_setup::AUTO_OPEN_SETTING)
            .click();
        harness.run();
        let edited = harness
            .state()
            .1
            .iter()
            .any(|a| matches!(a, Action::Edit(Edit::Settings(s)) if !s.mac_setup_auto_open));
        assert!(edited, "{:?}", harness.state().1);
    }

    #[test]
    fn a_machine_that_needs_no_permission_gets_no_button_for_one() {
        use egui_kittest::kittest::Queryable;
        use remu_input::permissions::PermissionState;
        let mut state = AppState::default();
        state.permissions.screen_recording = PermissionState::NotRequired;
        state.permissions.accessibility = PermissionState::NotRequired;
        let harness = settings_harness(state);
        assert!(harness.query_by_label("Allow screen recording").is_none());
        assert!(harness.query_by_label("Allow accessibility").is_none());
        assert!(
            harness
                .query_by_label(views::mac_setup::AUTO_OPEN_SETTING)
                .is_none(),
            "Windows and Linux keep the card as it was"
        );
    }

    #[test]
    fn choosing_a_download_folder_asks_the_shell_for_a_picker() {
        use egui_kittest::kittest::Queryable;
        let mut harness = settings_harness(AppState::default());
        harness.state_mut().1.clear();
        harness.get_by_label("Choose…").click();
        harness.run();
        let out = &harness.state().1;
        assert_eq!(
            out,
            &vec![Action::ChooseDownloadDir],
            "and no edit: {out:?}"
        );
    }
}
