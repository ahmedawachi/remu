//! That there is a newer Remu: the card on Home, and what Settings says.

use egui::{vec2, Align, Frame, Layout, Margin, WidgetInfo, WidgetType};
use egui_phosphor::regular as icons;

use crate::controls::{inline_icon, link, note, text, Button};
use crate::state::{Action, AppState};
use crate::theme::{radius, Face, Palette};
use crate::updates::{Ask, Checking, How, Offer, Step, UpdateUi};
use crate::widgets::format_bytes;

/// The line under the button on a Mac whose copy macOS knows by its content.
pub const FORGETS: &str = "Afterwards macOS asks for screen recording and accessibility again. \
     Until somebody at this Mac allows them, nobody can see or control it.";

/// Draws the card on the home screen, when there is a newer version.
pub fn card(ui: &mut egui::Ui, state: &AppState, out: &mut Vec<Action>) {
    let Some(offer) = state.update.on_home() else {
        return;
    };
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
                let title = format!("Remu {} is available", offer.version);
                text(ui, Face::Heading, p.text, title);
                if !state.update.busy() {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if link(ui, Face::Strong, "Not now", p.link).clicked() {
                            out.push(Action::Update(Ask::NotNow));
                        }
                    });
                }
            });
            for line in &offer.notes {
                ui.add_space(6.0);
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    inline_icon(ui, icons::CHECK, 16.0, p.link, false);
                    text(ui, Face::Body, p.text_2, line);
                });
            }
            ui.add_space(16.0);
            step(ui, state, offer, out);
        });
    ui.add_space(28.0);
}

fn step(ui: &mut egui::Ui, state: &AppState, offer: &Offer, out: &mut Vec<Action>) {
    let p = &state.palette;
    let mut ask = |ask| out.push(Action::Update(ask));
    match (&state.update.step, &offer.how) {
        (Step::Offered, How::Remu { forgets }) => {
            if *forgets {
                note(ui, p, |ui| {
                    text(ui, Face::Body, p.text, FORGETS);
                });
                ui.add_space(16.0);
            }
            if Button::primary("Update now").show(ui, p).clicked() {
                ask(Ask::Update);
            }
        }
        (Step::Offered, How::ByHand(why)) => {
            if let Some(why) = why {
                text(ui, Face::Body, p.text_2, *why);
                ui.add_space(16.0);
            }
            if Button::primary("Open the download page")
                .show(ui, p)
                .clicked()
            {
                ask(Ask::DownloadPage);
            }
        }
        (Step::Downloading { got, size }, _) => {
            bar(ui, p, *got, *size);
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                // The button's, so that the words stand beside its label.
                ui.set_height(36.0);
                let words = if *size == 0 {
                    "Downloading".to_owned()
                } else {
                    format!(
                        "Downloading {} of {}",
                        format_bytes(*got),
                        format_bytes(*size)
                    )
                };
                text(ui, Face::Body, p.text_2, words);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if Button::secondary("Cancel").show(ui, p).clicked() {
                        ask(Ask::Cancel);
                    }
                });
            });
        }
        (Step::Ready, _) => {
            text(
                ui,
                Face::Body,
                p.text_2,
                "Downloaded. Remu puts it in place when the session is over.",
            );
        }
        (Step::Installing, _) => {
            let words = if state.platform == "windows" {
                "Installing. Windows may ask for permission. Remu closes and opens again by itself."
            } else {
                "Installing. Remu closes and opens again by itself."
            };
            text(ui, Face::Body, p.text_2, words);
        }
        (Step::Failed(why), _) => {
            text(ui, Face::Body, p.bad, why);
            ui.add_space(16.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                if Button::primary("Try again").show(ui, p).clicked() {
                    ask(Ask::Update);
                }
                if Button::secondary("Open the download page")
                    .show(ui, p)
                    .clicked()
                {
                    ask(Ask::DownloadPage);
                }
            });
        }
    }
}

fn bar(ui: &mut egui::Ui, p: &Palette, got: u64, size: u64) {
    let part = if size == 0 {
        0.0
    } else {
        (got as f64 / size as f64).clamp(0.0, 1.0)
    };
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), 4.0), egui::Sense::hover());
    response.widget_info(|| {
        let mut info = WidgetInfo::new(WidgetType::ProgressIndicator);
        info.value = Some(part);
        info
    });
    ui.painter().rect_filled(rect, 2.0, p.raised);
    let mut done = rect;
    done.set_width(rect.width() * part as f32);
    ui.painter().rect_filled(done, 2.0, p.blue);
}

/// What the row in Settings says and offers.
pub struct Line {
    pub words: String,
    pub warns: bool,
    /// The button's label, what it asks for, and why it cannot be pressed.
    pub button: (&'static str, Ask, Option<&'static str>),
}

pub fn line(update: &UpdateUi, now: u64) -> Line {
    let said = |words: String, button| Line {
        words,
        warns: false,
        button,
    };
    if let Some(offer) = &update.offer {
        let words = format!("Remu {} is available.", offer.version);
        let button = match &offer.how {
            How::Remu { .. } => {
                let busy = update.busy().then_some("It is on its way");
                ("Update now", Ask::Update, busy)
            }
            How::ByHand(_) => ("Download", Ask::DownloadPage, None),
        };
        return match &update.step {
            Step::Failed(why) => Line {
                warns: true,
                ..said(why.clone(), button)
            },
            _ => said(words, button),
        };
    }
    let check = ("Check now", Ask::CheckNow, None);
    match &update.checking {
        Checking::NotYet => said("Not checked for a newer version yet.".to_owned(), check),
        Checking::Now => said(
            "Looking for a newer version\u{2026}".to_owned(),
            ("Check now", Ask::CheckNow, Some("It is looking right now")),
        ),
        Checking::Done(at) => said(format!("Up to date. Checked {}.", ago(now, *at)), check),
        Checking::Failed(why) => Line {
            warns: true,
            ..said(format!("Could not check. {why}"), check)
        },
    }
}

fn ago(now: u64, then: u64) -> String {
    let minutes = now.saturating_sub(then) / 60_000;
    match (minutes, minutes / 60) {
        (0, _) => "just now".to_owned(),
        (1, _) => "a minute ago".to_owned(),
        (_, 0) => format!("{minutes} minutes ago"),
        (_, 1) => "an hour ago".to_owned(),
        (_, hours) => format!("{hours} hours ago"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::test_support::click_in;
    use egui_kittest::kittest::Queryable;
    use remu_update::Version;

    const SIZE: egui::Vec2 = vec2(900.0, 500.0);

    fn offered(how: How, step: Step) -> AppState {
        AppState {
            update: UpdateUi {
                offer: Some(Offer {
                    version: Version::new(0, 4, 0),
                    notes: vec!["Sound from the other desk".into()],
                    how,
                }),
                step,
                ..UpdateUi::default()
            },
            ..AppState::default()
        }
    }

    const BY_REMU: How = How::Remu { forgets: false };

    #[test]
    fn one_click_updates_a_copy_that_can_replace_itself() {
        let out = click_in(SIZE, offered(BY_REMU, Step::Offered), card, |h| {
            assert!(h.query_by_label("Remu 0.4.0 is available").is_some());
            assert!(h.query_by_label("Sound from the other desk").is_some());
            assert!(h.query_by_label(FORGETS).is_none());
            h.get_by_label("Update now").click();
        });
        assert_eq!(out, vec![Action::Update(Ask::Update)]);
    }

    #[test]
    fn a_copy_that_cannot_replace_itself_never_offers_to() {
        for why in [None, Some("It came out of the zip.")] {
            let out = click_in(SIZE, offered(How::ByHand(why), Step::Offered), card, |h| {
                assert!(h.query_by_label("Update now").is_none());
                h.get_by_label("Open the download page").click();
            });
            assert_eq!(out, vec![Action::Update(Ask::DownloadPage)]);
        }
    }

    #[test]
    fn losing_the_permissions_is_said_before_and_not_after() {
        let state = offered(How::Remu { forgets: true }, Step::Offered);
        click_in(SIZE, state, card, |h| {
            assert!(h.query_by_label(FORGETS).is_some());
        });
    }

    #[test]
    fn a_download_can_be_stopped_and_an_installation_cannot() {
        let downloading = Step::Downloading {
            got: 5_000_000,
            size: 20_000_000,
        };
        let out = click_in(SIZE, offered(BY_REMU, downloading), card, |h| {
            assert!(h.query_by_label("Not now").is_none());
            h.get_by_label("Cancel").click();
        });
        assert_eq!(out, vec![Action::Update(Ask::Cancel)]);
        for step in [Step::Ready, Step::Installing] {
            click_in(SIZE, offered(BY_REMU, step), card, |h| {
                for button in ["Cancel", "Not now", "Update now"] {
                    assert!(h.query_by_label(button).is_none(), "{button}");
                }
            });
        }
    }

    #[test]
    fn a_failure_says_why_and_leaves_two_ways_on() {
        let failed = || offered(BY_REMU, Step::Failed("The disk is full.".into()));
        let out = click_in(SIZE, failed(), card, |h| {
            assert!(h.query_by_label("The disk is full.").is_some());
            h.get_by_label("Try again").click();
        });
        assert_eq!(out, vec![Action::Update(Ask::Update)]);
        let out = click_in(SIZE, failed(), card, |h| {
            h.get_by_label("Open the download page").click();
        });
        assert_eq!(out, vec![Action::Update(Ask::DownloadPage)]);
    }

    #[test]
    fn not_now_clears_home_but_not_settings() {
        let mut state = offered(BY_REMU, Step::Offered);
        state.update.put_off = true;
        click_in(SIZE, state, card, |h| {
            assert!(h.query_by_label("Update now").is_none());
        });
        let state = offered(BY_REMU, Step::Offered);
        assert_eq!(line(&state.update, 0).button.1, Ask::Update);
    }

    #[test]
    fn settings_says_how_the_last_look_went() {
        let mut update = UpdateUi::default();
        assert!(!line(&update, 0).warns);
        update.checking = Checking::Done(60_000);
        for (now, expected) in [
            (60_000, "just now"),
            (0, "just now"),
            (120_000, "a minute ago"),
            (1_860_000, "30 minutes ago"),
            (3_660_000, "an hour ago"),
            (36_060_000, "10 hours ago"),
        ] {
            assert!(line(&update, now).words.contains(expected), "{expected}");
        }
        update.checking = Checking::Failed("remu.guardyn.dev does not answer.".into());
        let failed = line(&update, 0);
        assert!(failed.warns && failed.words.contains("does not answer"));
        assert_eq!(failed.button.1, Ask::CheckNow);
    }
}
