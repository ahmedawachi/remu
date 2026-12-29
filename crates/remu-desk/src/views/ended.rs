//! What a session leaves on the screen: why it is over, and the way back.

use std::time::{Duration, Instant};

use egui::{pos2, vec2, Color32, Frame, Id, Margin, Rect, Ui};

use crate::controls::{button_row, text, Button};
use crate::reconnect::{Reconnect, ATTEMPTS};
use crate::runtime::EndedBy;
use crate::screens::screen_pair;
use crate::stage_view;
use crate::state::{Action, AppState, Edit, EndedUi, Route};
use crate::theme::{self, ease, motion, radius, Face, Palette};
use crate::views::session::stage_in;
use crate::views::{centred, settling, Settling};

pub fn show(ui: &mut Ui, state: &AppState, ended: &EndedUi, out: &mut Vec<Action>) {
    if ended.returning() {
        returning(ui, state, ended, out);
    } else {
        over(ui, state, ended, out);
    }
}

fn over(ui: &mut Ui, state: &AppState, ended: &EndedUi, out: &mut Vec<Action>) {
    let p = &state.palette;
    let area = ui.max_rect();
    let id = Id::new(("remu-ended", ended.remote));
    // It comes up under the hands of somebody still typing at the other desk.
    let Settling { fresh, settled } = settling(ui.ctx(), id);
    let gap = ease(ui.ctx(), id.with("gap"), !fresh, motion::SCREEN);
    let main = id.with("main");
    centred(ui, id.with("height"), area, 520.0, |ui| {
        let saved = ended.alias.as_deref().unwrap_or_default();
        screen_pair(ui, p, p.bg, Some(ended.remote), saved, gap);
        ui.add_space(26.0);
        let remote = ended.remote_label();
        text(
            ui,
            Face::Title,
            p.text,
            format!("Session with {remote} ended"),
        );
        ui.add_space(4.0);
        text(ui, Face::Body, p.text_2, reason(ended));
        if let Some(Reconnect::Offered {
            note: Some(note), ..
        }) = &ended.reconnect
        {
            ui.add_space(2.0);
            text(ui, Face::Body, p.text_2, note.as_str());
        }
        ui.add_space(24.0);

        // The one that was controlled has nobody to call back.
        if !ended.controller {
            let [home] = button_row(ui, p, [Button::primary("Back to Home").large().id(main)]);
            if settled && home.clicked() {
                go_home(out);
            }
            return;
        }
        let needs_password = ended.needs_password();
        let again = if needs_password {
            "Enter the password again\u{2026}"
        } else {
            "Reconnect"
        };
        // After a session somebody ended, calling again is never what a stray
        // key does.
        let (home, again) = (
            Button::secondary("Back to Home").large(),
            Button::primary(again).large(),
        );
        let buttons = match ended.by {
            EndedBy::You | EndedBy::Them => [home.id(main), again],
            EndedBy::Nobody => [home, again.id(main)],
        };
        let [home, back] = button_row(ui, p, buttons);
        if settled && home.clicked() {
            go_home(out);
        } else if settled && back.clicked() {
            if needs_password {
                out.push(Action::Navigate(Route::Home));
                out.push(Action::Edit(Edit::ConnectId(ended.remote.grouped())));
                out.push(Action::FocusPassword);
            } else if ended.reconnect.is_some() {
                out.push(Action::Reconnect);
            } else {
                // Somebody ended it, so nothing of it was kept: a new call,
                // which rings where calls ring.
                out.push(Action::Navigate(Route::Home));
                out.push(Action::ConnectTo(ended.remote));
            }
        }
    });
    if fresh {
        ui.memory_mut(|m| m.request_focus(main));
    }
    // With a request up, Escape is the answer to that.
    let mine = settled && state.incoming.is_none();
    if mine && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
        go_home(out);
    }
}

/// Back to Home with the keyboard in the ID field. Asked for outright, because
/// a button here still has the keyboard as Home first draws, and Home leaves
/// one that is in use alone.
fn go_home(out: &mut Vec<Action>) {
    out.push(Action::Navigate(Route::Home));
    out.push(Action::FocusConnect);
}

/// Who or what ended it, and how long it had been up.
fn reason(ended: &EndedUi) -> String {
    let after = lasted(ended.lasted).map_or_else(String::new, |time| format!(" after {time}"));
    match ended.by {
        EndedBy::You => format!("You ended it{after}."),
        EndedBy::Them => format!("They ended it{after}."),
        EndedBy::Nobody if ended.why.trim().is_empty() => {
            "The connection was lost and did not come back.".to_owned()
        }
        EndedBy::Nobody => ended.why.clone(),
    }
}

/// A session's length in words, or nothing for one too short to have one.
fn lasted(time: Duration) -> Option<String> {
    let count = |n: u64, unit: &str| match n {
        1 => format!("1 {unit}"),
        n => format!("{n} {unit}s"),
    };
    let minutes = time.as_secs() / 60;
    match (minutes / 60, minutes % 60) {
        (0, 0) => None,
        (0, m) => Some(count(m, "minute")),
        (h, 0) => Some(count(h, "hour")),
        (h, m) => Some(format!("{} {}", count(h, "hour"), count(m, "minute"))),
    }
}

/// The lost session, with its last picture still up, while Remu gets back
/// into it.
fn returning(ui: &mut Ui, state: &AppState, ended: &EndedUi, out: &mut Vec<Action>) {
    let p = Palette::DARK;
    if !state.palette.is_dark() {
        theme::restyle(ui.style_mut(), &p);
    }
    let window = ui.max_rect();
    let stage = stage_in(window, state, false);
    ui.painter().rect_filled(window, 0.0, p.stage);
    if let Some((texture, size)) = &ended.frame {
        let ppp = ui.ctx().pixels_per_point();
        let pan = ui
            .data(|d| d.get_temp(Id::new("remu-stage-pan")))
            .unwrap_or_default();
        let picture = stage_view::place(stage, *size, ppp, ended.view_mode, pan);
        ui.painter_at(stage).image(
            texture.id(),
            picture,
            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
            // Plainly not live any more.
            Color32::from_gray(89),
        );
    }

    let waiting = match ended.reconnect {
        Some(Reconnect::Waiting { attempt, until }) => Some((attempt, until)),
        _ => None,
    };
    centred(ui, Id::new("remu-returning"), stage, 420.0, |ui| {
        Frame::new()
            .fill(p.surface)
            .corner_radius(radius::DIALOG)
            .shadow(p.float())
            .inner_margin(Margin::symmetric(40, 30))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.vertical_centered(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8.0, 0.0);
                    let saved = ended.alias.as_deref().unwrap_or_default();
                    screen_pair(ui, &p, p.surface, Some(ended.remote), saved, 0.0);
                    ui.add_space(20.0);
                    text(ui, Face::Title, p.text, "Connection lost");
                    ui.add_space(2.0);
                    let now = Instant::now();
                    let what = progress(&ended.remote_label(), waiting, now);
                    text(ui, Face::Body, p.text_2, what);
                    if let Some((_, until)) = waiting {
                        ui.ctx().request_repaint_after(next_second(until, now));
                    }
                    ui.add_space(20.0);
                    let stop = Button::secondary("Stop trying");
                    if waiting.is_some() {
                        let now = Button::primary("Reconnect now");
                        let [stop, now] = button_row(ui, &p, [stop, now]);
                        if stop.clicked() {
                            out.push(Action::StopReconnecting);
                        }
                        if now.clicked() {
                            out.push(Action::Reconnect);
                        }
                    } else if button_row(ui, &p, [stop])[0].clicked() {
                        out.push(Action::StopReconnecting);
                    }
                });
            });
    });
}

fn progress(remote: &str, waiting: Option<(u32, Instant)>, now: Instant) -> String {
    let Some((attempt, until)) = waiting else {
        return format!("Reconnecting to {remote}");
    };
    let left = until.saturating_duration_since(now).as_secs_f32().ceil() as u64;
    match left {
        0 => format!("Reconnecting to {remote}, attempt {attempt} of {ATTEMPTS}"),
        s => format!("Reconnecting to {remote} in {s} s, attempt {attempt} of {ATTEMPTS}"),
    }
}

/// Until the countdown next reads differently.
fn next_second(until: Instant, now: Instant) -> Duration {
    let left = until.saturating_duration_since(now);
    let part = Duration::from_nanos(u64::from(left.subsec_nanos()));
    part.max(Duration::from_millis(20))
}

#[cfg(test)]
mod tests {
    use egui_kittest::kittest::Queryable;

    use super::*;
    use crate::stage_view::ViewMode;
    use crate::views::home;
    use crate::views::test_support::{click_in, peer, settle};

    const HOME: [Action; 2] = [Action::Navigate(Route::Home), Action::FocusConnect];

    fn left(by: EndedBy, reconnect: Option<Reconnect>) -> EndedUi {
        EndedUi {
            remote: peer(987_654_321),
            alias: None,
            why: "The other desk went offline.".into(),
            reconnect,
            controller: true,
            by,
            lasted: Duration::ZERO,
            with_password: false,
            pinned: false,
            frame: None,
            view_only: false,
            view_mode: ViewMode::Fit,
        }
    }

    fn click(ended: EndedUi, label: &str) -> Vec<Action> {
        let view = move |ui: &mut Ui, state: &AppState, out: &mut Vec<Action>| {
            show(ui, state, &ended, out);
        };
        click_in(egui::vec2(900.0, 640.0), AppState::default(), view, |h| {
            settle(h);
            h.get_by_label(label).click();
        })
    }

    fn lost(reconnect: Reconnect) -> EndedUi {
        left(EndedBy::Nobody, Some(reconnect))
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
        assert_eq!(
            click(lost(offered(false)), "Reconnect"),
            vec![Action::Reconnect]
        );
        assert_eq!(
            click(lost(offered(true)), "Enter the password again\u{2026}"),
            vec![
                Action::Navigate(Route::Home),
                Action::Edit(Edit::ConnectId("987 654 321".into())),
                Action::FocusPassword,
            ]
        );
        assert_eq!(
            click(lost(waiting.clone()), "Reconnect now"),
            vec![Action::Reconnect]
        );
        assert_eq!(
            click(lost(waiting), "Stop trying"),
            vec![Action::StopReconnecting]
        );
        assert_eq!(
            click(lost(Reconnect::Calling), "Stop trying"),
            vec![Action::StopReconnecting]
        );
        assert_eq!(click(lost(offered(false)), "Back to Home"), HOME);
    }

    #[test]
    fn a_session_somebody_ended_is_called_again_from_home() {
        assert_eq!(
            click(left(EndedBy::Them, None), "Reconnect"),
            vec![
                Action::Navigate(Route::Home),
                Action::ConnectTo(peer(987_654_321))
            ]
        );
    }

    /// What comes out of doing `press` to the screen as it comes up.
    fn at_once(
        ended: EndedUi,
        press: impl FnOnce(&mut egui_kittest::Harness<'static, Vec<Action>>),
    ) -> Vec<Action> {
        let view = move |ui: &mut Ui, state: &AppState, out: &mut Vec<Action>| {
            show(ui, state, &ended, out);
        };
        click_in(egui::vec2(900.0, 640.0), AppState::default(), view, press)
    }

    fn every_ending() -> [EndedUi; 3] {
        let offered = Reconnect::Offered {
            note: None,
            password_gone: false,
        };
        [
            left(EndedBy::You, None),
            left(EndedBy::Them, None),
            lost(offered),
        ]
    }

    #[test]
    fn typing_meant_for_the_other_desk_answers_nothing_here() {
        for ended in every_ending() {
            let out = at_once(ended, |h| {
                for key in [
                    egui::Key::Space,
                    egui::Key::H,
                    egui::Key::Enter,
                    egui::Key::Escape,
                ] {
                    h.key_press(key);
                    h.run_steps(15);
                }
            });
            assert!(out.is_empty(), "{out:?}");
        }
    }

    #[test]
    fn a_click_as_the_screen_comes_up_calls_nobody() {
        for ended in every_ending() {
            let out = at_once(ended, |h| h.get_by_label("Reconnect").click());
            assert!(out.is_empty(), "{out:?}");
        }
    }

    #[test]
    fn a_key_still_held_from_the_session_answers_nothing_until_it_is_let_go() {
        for ended in every_ending() {
            let out = at_once(ended, |h| {
                h.key_down(egui::Key::Enter);
                settle(h);
                // The system repeats it.
                h.key_down(egui::Key::Enter);
                settle(h);
                h.key_down(egui::Key::Enter);
                h.run_steps(2);
                h.key_up(egui::Key::Enter);
                h.run_steps(2);
            });
            assert!(out.is_empty(), "{out:?}");
        }
    }

    #[test]
    fn enter_calls_again_only_after_a_session_nobody_ended() {
        let entered = |ended| {
            at_once(ended, |h| {
                settle(h);
                h.key_press(egui::Key::Enter);
            })
        };
        let [you, them, lost] = every_ending();
        assert_eq!(entered(you), HOME);
        assert_eq!(entered(them), HOME);
        assert_eq!(entered(lost), [Action::Reconnect]);
    }

    /// The window as the app runs it, as far as leaving this screen goes.
    fn leaving(ended: EndedUi) -> egui_kittest::Harness<'static, AppState> {
        let state = AppState {
            route: Route::Session,
            ended: Some(ended),
            ..AppState::default()
        };
        let mut harness = egui_kittest::Harness::builder()
            .with_size(egui::vec2(1180.0, 760.0))
            .with_step_dt(1.0 / 60.0)
            .build_ui_state(
                |ui, state: &mut AppState| {
                    let mut out = Vec::new();
                    crate::views::window(ui, state, &mut out);
                    let focus = |field| home::give_keyboard(ui.ctx(), field);
                    for action in out {
                        match action {
                            Action::Navigate(route) => {
                                state.ended = None;
                                state.route = route;
                            }
                            Action::Edit(edit) => state.apply_edit(edit),
                            Action::FocusConnect => focus(home::connect_field()),
                            Action::FocusPassword => focus(home::password_field()),
                            other => panic!("not expected here: {other:?}"),
                        }
                    }
                },
                state,
            );
        harness.run_steps(3);
        settle(&mut harness);
        harness
    }

    #[test]
    fn a_desk_reached_by_password_asks_for_it_again_ready_to_type() {
        for by in [EndedBy::You, EndedBy::Them] {
            let mut h = leaving(EndedUi {
                with_password: true,
                ..left(by, None)
            });
            assert!(h.query_by_label("Reconnect").is_none());
            h.get_by_label("Enter the password again\u{2026}").click();
            h.run_steps(3);
            h.event(egui::Event::Text("hunter2".into()));
            h.run_steps(2);
            assert_eq!(h.state().connect_id, "987 654 321");
            assert_eq!(h.state().connect_password, "hunter2");
        }
    }

    #[test]
    fn going_home_leaves_the_keyboard_in_the_id_field() {
        for key in [egui::Key::Enter, egui::Key::Escape] {
            let mut h = leaving(left(EndedBy::You, None));
            h.key_down(key);
            h.run_steps(3);
            h.key_up(key);
            h.run_steps(3);
            h.event(egui::Event::Text("111".into()));
            h.run_steps(2);
            assert_eq!(h.state().connect_id, "111", "{key:?}");
        }
    }

    #[test]
    fn the_desk_that_was_controlled_is_not_offered_a_way_back_in() {
        let ended = EndedUi {
            controller: false,
            ..left(EndedBy::Them, None)
        };
        let view = move |ui: &mut Ui, state: &AppState, out: &mut Vec<Action>| {
            show(ui, state, &ended, out);
        };
        let out = click_in(egui::vec2(900.0, 640.0), AppState::default(), view, |h| {
            assert!(h.query_by_label("Reconnect").is_none());
            settle(h);
            h.key_press(egui::Key::Escape);
        });
        assert_eq!(out, HOME);
    }

    #[test]
    fn the_reason_says_who_ended_it_and_when() {
        let ended = |by, seconds| {
            reason(&EndedUi {
                lasted: Duration::from_secs(seconds),
                ..left(by, None)
            })
        };
        assert_eq!(ended(EndedBy::You, 40), "You ended it.");
        assert_eq!(ended(EndedBy::You, 65), "You ended it after 1 minute.");
        assert_eq!(
            ended(EndedBy::Them, 2 * 3600 + 300),
            "They ended it after 2 hours 5 minutes."
        );
        assert_eq!(ended(EndedBy::Nobody, 60), "The other desk went offline.");
    }

    #[test]
    fn the_countdown_rounds_up_and_never_goes_below_zero() {
        let now = Instant::now();
        let at = |ms| progress("X", Some((1, now + Duration::from_millis(ms))), now);
        assert_eq!(at(1200), "Reconnecting to X in 2 s, attempt 1 of 7");
        assert_eq!(at(0), "Reconnecting to X, attempt 1 of 7");
        let late = now + Duration::from_secs(3);
        assert_eq!(progress("X", Some((1, now)), late), at(0));
    }
}
