//! "Get this Mac ready to be controlled": the home-screen card, and the
//! permission rows Settings shares with it.
//!
//! The decisions — whether the card shows, whether to offer a move or a
//! reopen — live in [`crate::mac_setup`]; this only draws them.

use egui::{Align, Layout, RichText};
use remu_input::permissions::PermissionState;

use crate::mac_setup::{self, Permission, Reopen};
use crate::state::{Action, AppState};
use crate::theme::{space, StatusTone};
use crate::widgets;

pub const TITLE: &str = "Get this Mac ready to be controlled";

/// The steps for macOS 15 and later, where the pane has two lists and Remu
/// can land in the lower one, which does nothing for the picture.
pub const SCREEN_RECORDING_STEPS: &str = "Switch on Remu in the top list, Screen & System Audio \
     Recording, not 'System Audio Recording Only'. If Remu isn't in the top list, click + under \
     it and choose Remu in Applications.";

/// Newer macOS titles the Accessibility list "Device Control and Data Access",
/// so both names are given: the pane that opens may carry either.
pub const ACCESSIBILITY_STEPS: &str = "Switch on Remu in the list (on newer macOS it is called \
     Device Control and Data Access). If it isn't there, click + and choose Remu in Applications.";

pub const MOVE_FIRST: &str =
    "Move Remu to Applications first. Permissions given to a copy on the disk image don't stick.";

/// Under "Not now" once it has turned automatic opening off.
pub const NO_AUTO_OPEN: &str = "Remu won't open System Settings by itself any more. You can \
     still allow these here or in Settings.";

pub const AUTO_OPEN_SETTING: &str = "Open System Settings by itself when a permission is missing";

pub const MOVE_BY_HAND: &str = "Remu could not copy itself. In Finder, drag Remu into the \
     Applications folder, then open it from there.";

/// Draws the card on the home screen, when there is anything to switch on.
pub fn card(ui: &mut egui::Ui, state: &AppState, out: &mut Vec<Action>) {
    if !mac_setup::card_visible(&state.permissions, &state.mac_setup) {
        return;
    }
    let palette = &state.palette;
    widgets::card(palette).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(TITLE)
                    .size(15.0)
                    .strong()
                    .color(palette.fg_primary),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.link("Not now").clicked() {
                    out.push(Action::HideMacSetup);
                }
            });
        });
        widgets::hint(
            ui,
            palette,
            "Only needed if someone will control this Mac. To control others, choose Not now.",
        );
        if !state.settings.mac_setup_auto_open {
            widgets::hint(ui, palette, NO_AUTO_OPEN);
        }

        if mac_setup::offers_move(&state.mac_setup) {
            ui.add_space(space::SM);
            move_notice(ui, state, out);
        }

        ui.add_space(space::MD);
        // Side by side, with a real gutter: `ui.columns` leaves only the item
        // spacing between them, and the first row's pill and steps ran
        // straight into the second row's name.
        let gutter = space::XL;
        // The layout puts its own item spacing after the first row as well.
        let spacing = ui.spacing().item_spacing.x;
        let width = ((ui.available_width() - gutter - spacing) / 2.0).max(0.0);
        ui.horizontal_top(|ui| {
            for (n, permission) in Permission::ALL.into_iter().enumerate() {
                if n > 0 {
                    ui.add_space(gutter);
                }
                ui.allocate_ui_with_layout(
                    egui::vec2(width, 0.0),
                    Layout::top_down(Align::Min),
                    |ui| {
                        ui.set_width(width);
                        row(ui, state, permission, out);
                    },
                );
            }
        });
    });
    ui.add_space(space::LG);
}

fn move_notice(ui: &mut egui::Ui, state: &AppState, out: &mut Vec<Action>) {
    let palette = &state.palette;
    widgets::subtle_card(palette).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new(MOVE_FIRST).color(palette.warning));
        ui.add_space(space::XS);
        if state.mac_setup.move_failed {
            widgets::hint(ui, palette, MOVE_BY_HAND);
        } else if widgets::secondary_button(ui, palette, "Move to Applications", true).clicked() {
            out.push(Action::MoveToApplications);
        }
    });
}

/// One permission: its name and state, and while it is missing, the button
/// that asks for it and the steps for the pane that opens.
pub fn row(ui: &mut egui::Ui, state: &AppState, permission: Permission, out: &mut Vec<Action>) {
    let palette = &state.palette;
    let value = state.permissions.state(permission);
    let (name, button, steps) = match permission {
        Permission::ScreenRecording => (
            "Screen recording",
            "Allow screen recording",
            SCREEN_RECORDING_STEPS,
        ),
        Permission::Accessibility => (
            "Accessibility (remote input)",
            "Allow accessibility",
            ACCESSIBILITY_STEPS,
        ),
    };

    ui.horizontal(|ui| {
        ui.label(RichText::new(name).color(palette.fg_secondary));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            widgets::pill(ui, palette, tone(value), label(value));
        });
    });
    if !mac_setup::needs_granting(value) {
        return;
    }

    let reopen = match permission {
        Permission::ScreenRecording => mac_setup::reopen(&state.permissions, &state.mac_setup),
        Permission::Accessibility => Reopen::NotNeeded,
    };
    ui.add_space(space::XS);
    // Once screen recording has been asked for, reopening is the step left,
    // so that becomes the blue button and asking again steps back.
    let allow = if reopen == Reopen::Button {
        widgets::secondary_button(ui, palette, button, true)
    } else {
        widgets::primary_button(ui, palette, button, true)
    };
    if allow.clicked() {
        out.push(Action::Allow(permission));
    }
    widgets::hint(ui, palette, steps);

    match reopen {
        Reopen::NotNeeded => {}
        Reopen::Button => {
            ui.add_space(space::XS);
            widgets::hint(
                ui,
                palette,
                "Switched it on? macOS applies it when Remu reopens.",
            );
            if widgets::primary_button(ui, palette, "Reopen Remu", true).clicked() {
                out.push(Action::ReopenRemu);
            }
        }
        Reopen::ByHand => {
            ui.add_space(space::XS);
            widgets::hint(
                ui,
                palette,
                "Switched it on? Quit Remu and open it again: macOS applies it on the next launch.",
            );
        }
    }
    ui.add_space(space::SM);
}

/// The word in a permission's pill.
pub fn label(state: PermissionState) -> &'static str {
    match state {
        PermissionState::Granted => "allowed",
        PermissionState::Denied => "not allowed",
        PermissionState::NotRequired => "not required",
        PermissionState::Unknown => "unknown",
    }
}

pub fn tone(state: PermissionState) -> StatusTone {
    match state {
        PermissionState::Granted | PermissionState::NotRequired => StatusTone::Good,
        PermissionState::Denied => StatusTone::Bad,
        PermissionState::Unknown => StatusTone::Warn,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mac_setup::{AppLocation, MacSetup};
    use crate::state::PermissionsUi;
    use egui_kittest::kittest::Queryable;

    fn mac(screen: PermissionState, accessibility: PermissionState, setup: MacSetup) -> AppState {
        AppState {
            permissions: PermissionsUi {
                screen_recording: screen,
                accessibility,
            },
            mac_setup: setup,
            ..AppState::default()
        }
    }

    fn installed() -> MacSetup {
        MacSetup {
            location: AppLocation::Installed("/Applications/Remu.app".into()),
            ..MacSetup::default()
        }
    }

    fn harness(state: AppState) -> egui_kittest::Harness<'static, (AppState, Vec<Action>)> {
        egui_kittest::Harness::builder()
            .with_size(egui::vec2(940.0, 700.0))
            .build_ui_state(
                |ui, (state, out): &mut (AppState, Vec<Action>)| card(ui, state, out),
                (state, Vec::new()),
            )
    }

    fn click(state: AppState, label: &str) -> Vec<Action> {
        let mut harness = harness(state);
        harness.run();
        harness.state_mut().1.clear();
        harness.get_by_label(label).click();
        harness.run();
        harness.state().1.clone()
    }

    #[test]
    fn each_allow_button_asks_for_its_own_permission_in_one_click() {
        let state = || {
            mac(
                PermissionState::Denied,
                PermissionState::Denied,
                installed(),
            )
        };
        assert_eq!(
            click(state(), "Allow screen recording"),
            vec![Action::Allow(Permission::ScreenRecording)]
        );
        assert_eq!(
            click(state(), "Allow accessibility"),
            vec![Action::Allow(Permission::Accessibility)]
        );
    }

    #[test]
    fn not_now_hides_the_card() {
        let state = mac(
            PermissionState::Denied,
            PermissionState::Granted,
            installed(),
        );
        assert_eq!(click(state, "Not now"), vec![Action::HideMacSetup]);
    }

    #[test]
    fn a_granted_permission_has_no_button_left_to_press() {
        let mut harness = harness(mac(
            PermissionState::Denied,
            PermissionState::Granted,
            installed(),
        ));
        harness.run();
        assert!(harness.query_by_label("Allow accessibility").is_none());
        assert!(harness.query_by_label("Allow screen recording").is_some());
    }

    #[test]
    fn reopen_appears_after_screen_recording_was_asked_for() {
        let setup = MacSetup {
            screen_recording_requested: true,
            ..installed()
        };
        let state = mac(PermissionState::Denied, PermissionState::Granted, setup);
        assert_eq!(click(state, "Reopen Remu"), vec![Action::ReopenRemu]);
    }

    #[test]
    fn a_copy_on_the_disk_image_is_offered_the_move_first() {
        let setup = MacSetup {
            location: AppLocation::Transient("/Volumes/Remu/Remu.app".into()),
            ..MacSetup::default()
        };
        let state = mac(PermissionState::Denied, PermissionState::Denied, setup);
        assert_eq!(
            click(state, "Move to Applications"),
            vec![Action::MoveToApplications]
        );
    }

    #[test]
    fn a_failed_move_shows_the_steps_instead_of_a_button_that_failed() {
        let setup = MacSetup {
            location: AppLocation::Transient("/Volumes/Remu/Remu.app".into()),
            move_failed: true,
            ..MacSetup::default()
        };
        let mut harness = harness(mac(PermissionState::Denied, PermissionState::Denied, setup));
        harness.run();
        assert!(harness.query_by_label("Move to Applications").is_none());
        assert!(harness.query_by_label(MOVE_BY_HAND).is_some());
    }

    #[test]
    fn nothing_is_drawn_where_no_permission_is_required() {
        let mut harness = harness(mac(
            PermissionState::NotRequired,
            PermissionState::NotRequired,
            MacSetup::default(),
        ));
        harness.run();
        assert!(harness.query_by_label(TITLE).is_none());
        assert!(harness.state().1.is_empty());
    }

    #[test]
    fn the_card_says_so_once_not_now_has_turned_automatic_opening_off() {
        for auto_open in [true, false] {
            let mut state = mac(
                PermissionState::Denied,
                PermissionState::Denied,
                installed(),
            );
            state.settings.mac_setup_auto_open = auto_open;
            let mut harness = harness(state);
            harness.run();
            assert_eq!(
                harness.query_by_label(NO_AUTO_OPEN).is_some(),
                !auto_open,
                "the line is there exactly when automatic opening is off"
            );
        }
    }

    #[test]
    fn permission_states_map_to_the_colour_they_deserve() {
        assert_eq!(tone(PermissionState::Granted), StatusTone::Good);
        assert_eq!(tone(PermissionState::NotRequired), StatusTone::Good);
        assert_eq!(tone(PermissionState::Denied), StatusTone::Bad);
        assert_eq!(tone(PermissionState::Unknown), StatusTone::Warn);
        assert_eq!(label(PermissionState::NotRequired), "not required");
    }
}
