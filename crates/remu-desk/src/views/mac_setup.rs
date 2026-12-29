//! "Let others control this Mac": the card on Home, and the permission rows
//! Settings shares with it.
//!
//! Whether the card shows, and whether to offer a move or a reopen, is decided
//! in [`crate::mac_setup`]; this only draws it.

use egui::{vec2, Align, Frame, Layout, Margin};
use egui_phosphor::regular as icons;
use remu_input::permissions::PermissionState;

use crate::controls::{inline_icon, link, note, text, Button};
use crate::mac_setup::{self, Permission, Reopen};
use crate::state::{Action, AppState};
use crate::theme::{radius, Face, Palette};

pub const TITLE: &str = "Let others control this Mac";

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

/// Below this the two permissions stand one under the other.
const SIDE_BY_SIDE: f32 = 620.0;

/// Draws the card on the home screen, when there is anything to switch on.
pub fn card(ui: &mut egui::Ui, state: &AppState, out: &mut Vec<Action>) {
    if !mac_setup::card_visible(&state.permissions, &state.mac_setup) {
        return;
    }
    let p = &state.palette;
    Frame::new()
        .fill(p.surface)
        .corner_radius(radius::CARD)
        .inner_margin(Margin::symmetric(24, 22))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
            ui.horizontal(|ui| {
                ui.set_height(22.0);
                text(ui, Face::Heading, p.text, TITLE);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if link(ui, Face::Strong, "Not now", p.link).clicked() {
                        out.push(Action::HideMacSetup);
                    }
                });
            });
            ui.add_space(2.0);
            text(
                ui,
                Face::Body,
                p.text_2,
                "Only needed if someone will connect to this Mac. macOS asks you to switch on \
                 two things.",
            );
            if !state.saved.mac_setup_auto_open {
                ui.add_space(4.0);
                text(ui, Face::Small, p.text_3, NO_AUTO_OPEN);
            }
            if mac_setup::offers_move(&state.mac_setup) {
                ui.add_space(16.0);
                move_notice(ui, state, out);
            }
            ui.add_space(20.0);

            let width = ui.available_width();
            if width < SIDE_BY_SIDE {
                for (n, permission) in Permission::ALL.into_iter().enumerate() {
                    if n > 0 {
                        ui.add_space(24.0);
                    }
                    row(ui, state, permission, out);
                }
                return;
            }
            let gutter = 36.0;
            let column = (width - gutter) / 2.0;
            ui.horizontal_top(|ui| {
                for (n, permission) in Permission::ALL.into_iter().enumerate() {
                    if n > 0 {
                        ui.add_space(gutter);
                    }
                    ui.allocate_ui_with_layout(
                        vec2(column, 0.0),
                        Layout::top_down(Align::Min),
                        |ui| {
                            ui.set_width(column);
                            row(ui, state, permission, out);
                        },
                    );
                }
            });
        });
    ui.add_space(28.0);
}

pub fn move_notice(ui: &mut egui::Ui, state: &AppState, out: &mut Vec<Action>) {
    let p = &state.palette;
    note(ui, p, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        text(ui, Face::Body, p.text, MOVE_FIRST);
        ui.add_space(8.0);
        if state.mac_setup.move_failed {
            text(ui, Face::Body, p.text, MOVE_BY_HAND);
        } else if Button::primary("Move to Applications")
            .show(ui, p)
            .clicked()
        {
            out.push(Action::MoveToApplications);
        }
    });
}

/// One permission: its name and state, and while it is missing, the steps for
/// the pane that opens and the button that opens it.
pub fn row(ui: &mut egui::Ui, state: &AppState, permission: Permission, out: &mut Vec<Action>) {
    let p = &state.palette;
    let value = state.permissions.state(permission);
    let (name, what_for, button, steps) = match permission {
        Permission::ScreenRecording => (
            "Screen recording",
            "People you accept can see this screen.",
            "Allow screen recording",
            SCREEN_RECORDING_STEPS,
        ),
        Permission::Accessibility => (
            "Accessibility",
            "People you accept can use the mouse and keyboard.",
            "Allow accessibility",
            ACCESSIBILITY_STEPS,
        ),
    };

    ui.push_id(name, |ui| {
        ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
        ui.horizontal(|ui| {
            ui.set_height(20.0);
            text(ui, Face::Strong, p.text, name);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let (glyph, ink) = mark(value, p);
                text(ui, Face::Small, ink, label(value));
                ui.add_space(6.0);
                inline_icon(ui, glyph, 18.0, ink, true);
            });
        });
        ui.add_space(6.0);
        if !mac_setup::needs_granting(value) {
            text(ui, Face::Small, p.text_2, what_for);
            return;
        }
        text(ui, Face::Small, p.text_2, steps);
        ui.add_space(12.0);

        let reopen = match permission {
            Permission::ScreenRecording => mac_setup::reopen(&state.permissions, &state.mac_setup),
            Permission::Accessibility => Reopen::NotNeeded,
        };
        let allow = |ui: &mut egui::Ui, out: &mut Vec<Action>, first: bool| {
            let button = if first {
                Button::primary(button)
            } else {
                Button::secondary(button)
            };
            if button.show(ui, p).clicked() {
                out.push(Action::Allow(permission));
            }
        };
        match reopen {
            Reopen::NotNeeded => allow(ui, out, true),
            // Once screen recording has been asked for, reopening is the step
            // left, so asking again steps back.
            Reopen::Button => {
                text(
                    ui,
                    Face::Small,
                    p.text,
                    "Switched it on? macOS applies it when Remu reopens.",
                );
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                    if Button::primary("Reopen Remu").show(ui, p).clicked() {
                        out.push(Action::ReopenRemu);
                    }
                    allow(ui, out, false);
                });
            }
            Reopen::ByHand => {
                allow(ui, out, true);
                ui.add_space(8.0);
                text(
                    ui,
                    Face::Small,
                    p.text,
                    "Switched it on? Quit Remu and open it again: macOS applies it on the next \
                     launch.",
                );
            }
        }
    });
}

/// The word for a permission's state.
pub fn label(state: PermissionState) -> &'static str {
    match state {
        PermissionState::Granted => "Allowed",
        PermissionState::Denied => "Not allowed",
        PermissionState::NotRequired => "Not required",
        PermissionState::Unknown => "Unknown",
    }
}

fn mark(state: PermissionState, p: &Palette) -> (&'static str, egui::Color32) {
    match state {
        PermissionState::Granted | PermissionState::NotRequired => (icons::CHECK_CIRCLE, p.ok),
        PermissionState::Denied | PermissionState::Unknown => (icons::WARNING_CIRCLE, p.warn),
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
            state.saved.mac_setup_auto_open = auto_open;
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
    fn a_permission_is_only_called_allowed_when_it_is() {
        let p = Palette::DARK;
        for fine in [PermissionState::Granted, PermissionState::NotRequired] {
            assert_eq!(mark(fine, &p).1, p.ok);
        }
        for missing in [PermissionState::Denied, PermissionState::Unknown] {
            assert_eq!(mark(missing, &p).1, p.warn);
        }
        assert_eq!(label(PermissionState::NotRequired), "Not required");
    }
}
