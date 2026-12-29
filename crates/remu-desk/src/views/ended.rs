//! What a lost session leaves on the screen: why, and the way back.

use std::time::Instant;

use egui::FontId;

use crate::reconnect::{Reconnect, ATTEMPTS};
use crate::state::{Action, Edit, EndedUi, Route};
use crate::theme::{space, Palette};
use crate::widgets;

pub fn show(ui: &mut egui::Ui, palette: &Palette, ended: &EndedUi, out: &mut Vec<Action>) {
    ui.add_space(ui.available_height() * 0.22);
    ui.vertical_centered(|ui| {
        ui.label(
            egui::RichText::new(format!(
                "The session with {} was lost",
                ended.remote_label()
            ))
            .font(FontId::proportional(18.0))
            .color(palette.text),
        );
        ui.add_space(space::XS);
        widgets::hint(ui, palette, &ended.why);
        ui.add_space(space::LG);
        match ended.reconnect.as_ref().unwrap_or(&Reconnect::Calling) {
            Reconnect::Waiting { attempt, until } => {
                ui.label(waiting(*attempt, *until, Instant::now()));
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(250));
            }
            Reconnect::Calling => {
                ui.label("Reconnecting…");
            }
            Reconnect::Offered { note, .. } => {
                if let Some(note) = note {
                    ui.label(note);
                }
            }
        }
        ui.add_space(space::MD);
        buttons(ui, palette, ended, out);
    });
}

fn waiting(attempt: u32, until: Instant, now: Instant) -> String {
    let left = until.saturating_duration_since(now).as_secs_f32().ceil() as u64;
    match left {
        0 => format!("Reconnecting (attempt {attempt} of {ATTEMPTS})…"),
        s => format!("Reconnecting in {s} s (attempt {attempt} of {ATTEMPTS})"),
    }
}

fn buttons(ui: &mut egui::Ui, palette: &Palette, ended: &EndedUi, out: &mut Vec<Action>) {
    // Stacked, because a row of buttons cannot be centred without knowing
    // their widths first.
    match ended.reconnect.as_ref().unwrap_or(&Reconnect::Calling) {
        Reconnect::Offered {
            password_gone: true,
            ..
        } => {
            if widgets::primary_button(ui, palette, "Enter the password again…", true).clicked() {
                out.push(Action::Edit(Edit::ConnectId(ended.remote.grouped())));
                out.push(Action::Navigate(Route::Home));
            }
        }
        Reconnect::Offered { .. } => {
            if widgets::primary_button(ui, palette, "Reconnect", true).clicked() {
                out.push(Action::Reconnect);
            }
        }
        Reconnect::Waiting { .. } => {
            if widgets::primary_button(ui, palette, "Reconnect now", true).clicked() {
                out.push(Action::Reconnect);
            }
            ui.add_space(space::XS);
            if widgets::ghost_button(ui, palette, "Stop trying", false, true).clicked() {
                out.push(Action::StopReconnecting);
            }
        }
        Reconnect::Calling => {
            if widgets::ghost_button(ui, palette, "Stop trying", false, true).clicked() {
                out.push(Action::StopReconnecting);
            }
        }
    }
    ui.add_space(space::XS);
    if widgets::ghost_button(ui, palette, "Close", false, true).clicked() {
        out.push(Action::Navigate(Route::Home));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stage_view::ViewMode;
    use crate::views::test_support::peer;
    use egui_kittest::kittest::Queryable;
    use egui_kittest::Harness;
    use std::time::Duration;

    fn click(reconnect: Reconnect, label: &str) -> Vec<Action> {
        let ended = EndedUi {
            remote: peer(987_654_321),
            alias: None,
            why: "The other desk went offline.".into(),
            reconnect: Some(reconnect),
            controller: true,
            by: crate::runtime::EndedBy::Nobody,
            lasted: Duration::ZERO,
            pinned: false,
            frame: None,
            view_only: false,
            view_mode: ViewMode::Fit,
        };
        let mut harness = Harness::builder()
            .with_size(egui::vec2(700.0, 500.0))
            .build_ui_state(
                move |ui, out: &mut Vec<Action>| show(ui, &Palette::DARK, &ended, out),
                Vec::new(),
            );
        assert!(harness
            .query_by_label("The other desk went offline.")
            .is_some());
        harness.get_by_label(label).click();
        // One step: a countdown on the screen never stops asking for frames.
        harness.step();
        harness.step();
        harness.state().clone()
    }

    #[test]
    fn every_state_offers_the_buttons_that_do_something_in_it() {
        let offered = |password_gone| Reconnect::Offered {
            note: None,
            password_gone,
        };
        let waiting = Reconnect::Waiting {
            attempt: 2,
            until: Instant::now() + Duration::from_secs(9),
        };
        assert_eq!(click(offered(false), "Reconnect"), vec![Action::Reconnect]);
        assert_eq!(
            click(offered(true), "Enter the password again…"),
            vec![
                Action::Edit(Edit::ConnectId("987 654 321".into())),
                Action::Navigate(Route::Home)
            ]
        );
        assert_eq!(
            click(waiting.clone(), "Reconnect now"),
            vec![Action::Reconnect]
        );
        assert_eq!(
            click(waiting, "Stop trying"),
            vec![Action::StopReconnecting]
        );
        assert_eq!(
            click(Reconnect::Calling, "Stop trying"),
            vec![Action::StopReconnecting]
        );
        assert_eq!(
            click(offered(false), "Close"),
            vec![Action::Navigate(Route::Home)]
        );
    }

    #[test]
    fn the_countdown_rounds_up_and_never_goes_below_zero() {
        let now = Instant::now();
        let at = |ms| waiting(1, now + Duration::from_millis(ms), now);
        assert_eq!(at(1200), "Reconnecting in 2 s (attempt 1 of 7)");
        assert_eq!(at(0), "Reconnecting (attempt 1 of 7)…");
        assert_eq!(waiting(1, now, now + Duration::from_secs(3)), at(0));
    }
}
