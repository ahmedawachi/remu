//! What came in while it was not being looked at, over the picture: who, the
//! first words of it, and one click to the rest.
//!
//! In an [`egui::Area`] of its own, so that a click on a notice is not also a
//! click on the other desk, and one beside it still is. It never asks for the
//! keyboard: whoever is typing on the other desk goes on typing there. And it
//! comes up by itself, under a pointer that was on its way to something else,
//! so for a moment it only stands there.

use egui::{pos2, vec2, Align, CursorIcon, Id, Order, Pos2, Rect, Sense, Stroke, StrokeKind, Ui};
use egui::{CornerRadius, UiBuilder, WidgetInfo, WidgetType};
use egui_phosphor::regular as icons;

use crate::attention::Banner;
use crate::controls::{focus_ring, icon_fill, Button, IconButton};
use crate::state::{Action, AppState, SidePanel};
use crate::theme::{ease, motion, radius, Face, Palette};
use crate::views::{settling_beside, Settling};

const WIDTH: f32 = 340.0;
const PAD: f32 = 14.0;
/// The icon, and the room beside it.
const LEAD: f32 = 32.0;
const CLOSE: f32 = 28.0;
const GAP: f32 = 10.0;
/// Lines of a message that are shown. The rest is one click away.
const LINES: usize = 3;

/// The notices in the top right corner of `area`, from `top` down.
pub(super) fn show(
    ctx: &egui::Context,
    p: &Palette,
    state: &AppState,
    area: Rect,
    top: f32,
    out: &mut Vec<Action>,
) {
    let open = state.session.as_ref().map(|s| s.panel);
    let width = WIDTH.min(area.width() - 24.0);
    if width < 160.0 {
        return;
    }
    let mut at = pos2(area.right() - 12.0 - width, top);
    let news = state.banners.iter().filter(|b| Some(b.panel) != open);
    for banner in news {
        let height = one(ctx, p, banner, at, width, out);
        at.y += height + GAP;
    }
}

/// Draws one and returns how tall it is.
fn one(
    ctx: &egui::Context,
    p: &Palette,
    banner: &Banner,
    at: Pos2,
    width: f32,
    out: &mut Vec<Action>,
) -> f32 {
    let id = Id::new(("remu-banner", banner.panel as u8));
    let place = at.round();
    let offers = Id::new((&banner.offer, &banner.saved, place.x as i32, place.y as i32));
    let Settling { fresh, settled } = settling_beside(ctx, id, offers);
    let t = ease(ctx, id.with("in"), !fresh, motion::DIALOG);

    let room = width - 2.0 * PAD - LEAD;
    let wrapped = |words: &str, face: Face, ink, rows| {
        let mut layout =
            egui::text::LayoutJob::simple(words.to_owned(), face.font(ctx), ink, room - CLOSE);
        layout.wrap.max_rows = rows;
        ctx.fonts_mut(|f| f.layout_job(layout))
    };
    let title = wrapped(&banner.title, Face::Strong, p.text, 2);
    let body = wrapped(&banner.body, Face::Body, p.text_2, LINES);
    let more = (banner.more > 0).then(|| {
        let words = match banner.more {
            1 => "and 1 more".to_owned(),
            n => format!("and {n} more"),
        };
        Face::Small.line_galley(ctx, &words, p.text_3, room)
    });
    let buttons = if banner.offer.is_some() || banner.saved.is_some() {
        46.0
    } else {
        0.0
    };
    let words = title.size().y
        + 2.0
        + body.size().y
        + more.as_ref().map_or(0.0, |m| m.size().y + 2.0)
        + buttons;
    let size = vec2(width, words + 2.0 * PAD);

    egui::Area::new(id)
        .order(Order::Foreground)
        .fixed_pos((at - vec2(0.0, 8.0 * (1.0 - t))).round())
        .constrain(false)
        .show(ctx, |ui| {
            ui.set_opacity(t);
            let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
            let response = ui.interact(rect, id.with("open"), Sense::click());
            let name = match banner.panel {
                SidePanel::Files => format!("Open files: {}, {}", banner.title, banner.body),
                _ => format!("Open chat: {}, {}", banner.title, banner.body),
            };
            response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, &name));

            let corner = CornerRadius::same(radius::CARD);
            let fill = if response.hovered() {
                p.raised
            } else {
                p.surface
            };
            ui.painter().add(p.float().as_shape(rect, corner));
            ui.painter().rect_filled(rect, corner, fill);
            // The picture behind can be any colour, this one among them.
            ui.painter()
                .rect_stroke(rect, corner, Stroke::new(1.0, p.line), StrokeKind::Inside);
            focus_ring(ui, &response, rect, radius::CARD, p.link);

            let (glyph, ink) = match (banner.failed, banner.panel) {
                (true, _) => (icons::WARNING_CIRCLE, p.bad),
                (false, SidePanel::Files) => (icons::FILE_ARROW_DOWN, p.link),
                (false, _) => (icons::CHAT_CIRCLE, p.link),
            };
            let inside = rect.shrink(PAD);
            icon_fill(
                ui.painter(),
                inside.min + vec2(10.0, 10.0),
                glyph,
                20.0,
                ink,
            );
            let mut y = inside.top();
            let left = inside.left() + LEAD;
            for galley in [Some(title), Some(body), more].into_iter().flatten() {
                let height = galley.size().y + 2.0;
                ui.painter().galley(pos2(left, y), galley, p.text);
                y += height;
            }

            let row = Rect::from_min_max(pos2(left, y + 8.0), inside.max);
            let mut row = ui.new_child(
                UiBuilder::new()
                    .max_rect(row)
                    .layout(egui::Layout::left_to_right(Align::Center)),
            );
            row.spacing_mut().item_spacing.x = 8.0;
            let mut pressed = Vec::new();
            if let Some(offer) = banner.offer {
                if Button::primary("Accept").show(&mut row, p).clicked() {
                    pressed.push(Action::AcceptFile(offer));
                }
                if Button::secondary("Decline").show(&mut row, p).clicked() {
                    pressed.push(Action::DeclineFile(offer));
                }
            } else if let Some(path) = &banner.saved {
                if Button::secondary("Show in folder")
                    .show(&mut row, p)
                    .clicked()
                {
                    pressed.push(Action::ShowInFolder(path.clone()));
                    pressed.push(Action::DismissBanner(banner.panel));
                }
            }
            let close = IconButton::new(icons::X, "Dismiss").size(24.0).show_at(
                ui,
                p,
                pos2(rect.right() - 20.0, rect.top() + 20.0),
                id.with("close"),
            );
            if close.clicked() {
                pressed.push(Action::DismissBanner(banner.panel));
            }
            if response.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                pressed.push(Action::SetPanel(banner.panel));
            }
            if settled {
                out.append(&mut pressed);
            }
        });
    size.y
}

/// The same on the page of the desk that is being controlled.
pub(super) fn on_page(ui: &Ui, state: &AppState, page: Rect, out: &mut Vec<Action>) {
    show(
        ui.ctx(),
        &state.palette,
        state,
        page,
        page.top() + 16.0,
        out,
    );
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::time::{Duration, Instant};

    use egui_kittest::kittest::Queryable;
    use remu_proto::InputEvent;
    use uuid::Uuid;

    use super::*;
    use crate::state::SessionUi;
    use crate::views::session;
    use crate::views::test_support::{click_in, peer, settle};

    const SIZE: egui::Vec2 = vec2(1100.0, 700.0);

    fn told(controller: bool, panel: SidePanel, offer: Option<Uuid>) -> AppState {
        let mut session = SessionUi::new(peer(987_654_321), controller);
        session.channels_open = true;
        AppState {
            session: Some(session),
            fullscreen: controller,
            banners: vec![Banner {
                panel,
                title: "Reception PC".into(),
                body: "are you there?".into(),
                more: 2,
                offer,
                saved: None,
                failed: false,
                until: Instant::now() + Duration::from_secs(60),
            }],
            ..AppState::default()
        }
    }

    #[test]
    fn a_click_on_a_notice_opens_what_it_is_about_on_both_desks() {
        for controller in [true, false] {
            for (panel, name) in [
                (SidePanel::Chat, "Open chat: Reception PC, are you there?"),
                (SidePanel::Files, "Open files: Reception PC, are you there?"),
            ] {
                let state = told(controller, panel, None);
                let out = click_in(SIZE, state, session::show, |h| {
                    settle(h);
                    h.get_by_label(name).click();
                });
                assert!(out.contains(&Action::SetPanel(panel)), "{out:?}");
                let pressed = out
                    .iter()
                    .any(|a| matches!(a, Action::RemoteInput(InputEvent::MouseDown { .. })));
                assert!(!pressed, "the other desk was clicked as well: {out:?}");
            }
        }
    }

    #[test]
    fn a_file_is_answered_from_its_notice() {
        let offer = Uuid::from_u128(7);
        for (label, action) in [
            ("Accept", Action::AcceptFile(offer)),
            ("Decline", Action::DeclineFile(offer)),
            ("Dismiss", Action::DismissBanner(SidePanel::Files)),
        ] {
            let state = told(true, SidePanel::Files, Some(offer));
            let out = click_in(SIZE, state, session::show, |h| {
                settle(h);
                h.get_by_label(label).click();
            });
            assert!(out.contains(&action), "{label}: {out:?}");
            assert!(!out.contains(&Action::SetPanel(SidePanel::Files)));
        }
    }

    #[test]
    fn a_file_that_arrived_is_shown_in_its_folder_from_its_notice() {
        let path = std::path::PathBuf::from("/tmp/budget.xlsx");
        let mut state = told(true, SidePanel::Files, None);
        state.banners[0].saved = Some(path.clone());
        let out = click_in(SIZE, state, session::show, |h| {
            settle(h);
            h.get_by_label("Show in folder").click();
        });
        assert!(out.contains(&Action::ShowInFolder(path)), "{out:?}");
        assert!(
            !out.contains(&Action::SetPanel(SidePanel::Files)),
            "{out:?}"
        );
    }

    /// What was done to a notice, or to the other desk through it.
    fn done(out: &[Action]) -> Vec<&Action> {
        let moved = |a: &&Action| {
            matches!(a, Action::RemoteInput(event)
                if !matches!(event, InputEvent::MouseDown { .. }))
        };
        out.iter().filter(|a| !moved(a)).collect()
    }

    #[test]
    fn a_click_on_a_notice_that_has_only_just_come_up_does_nothing() {
        for controller in [true, false] {
            for label in [
                "Accept",
                "Decline",
                "Dismiss",
                "Open files: Reception PC, are you there?",
            ] {
                let state = told(controller, SidePanel::Files, Some(Uuid::from_u128(7)));
                let out = click_in(SIZE, state, session::show, |h| {
                    h.get_by_label(label).click();
                });
                assert_eq!(done(&out), Vec::<&Action>::new(), "{label}");
            }
        }
    }

    /// Draws a session whose notices `change` once `before` is done with it,
    /// and says what came out of `after`.
    fn as_it_changes(
        state: AppState,
        change: impl FnOnce(&mut AppState),
        before: impl Fn(&mut Harness),
        after: impl Fn(&mut Harness),
    ) -> Vec<Action> {
        let shared = Rc::new(RefCell::new(state));
        let shown = Rc::clone(&shared);
        let view = move |ui: &mut Ui, _: &AppState, out: &mut Vec<Action>| {
            session::show(ui, &shown.borrow(), out);
        };
        click_in(SIZE, AppState::default(), view, |h| {
            settle(h);
            before(h);
            change(&mut shared.borrow_mut());
            h.run_steps(2);
            after(h);
        })
    }

    type Harness = egui_kittest::Harness<'static, Vec<Action>>;

    #[test]
    fn a_press_meant_for_one_file_does_not_accept_the_next() {
        let offer = Uuid::from_u128(7);
        let arrived = || {
            let mut state = told(true, SidePanel::Files, None);
            state.banners[0].saved = Some("/tmp/budget.xlsx".into());
            state
        };
        let next = |state: &mut AppState| {
            state.banners[0].saved = None;
            state.banners[0].offer = Some(offer);
        };
        let press = |h: &mut Harness| {
            let there = h.get_by_label("Show in folder").rect().center();
            h.hover_at(there);
            h.step();
            h.drag_at(there);
            h.step();
        };
        let release = |h: &mut Harness| {
            settle(h);
            let there = h.get_by_label("Accept").rect().center();
            h.drop_at(there);
            h.step();
        };
        let out = as_it_changes(arrived(), next, press, release);
        assert_eq!(done(&out), Vec::<&Action>::new());

        let accept = |h: &mut Harness| h.get_by_label("Accept").click();
        let out = as_it_changes(arrived(), next, |_| {}, accept);
        assert_eq!(done(&out), Vec::<&Action>::new(), "it was not there before");
        let once_read = |h: &mut Harness| {
            settle(h);
            accept(h);
        };
        let out = as_it_changes(arrived(), next, |_| {}, once_read);
        assert_eq!(done(&out), [&Action::AcceptFile(offer)]);
    }

    #[test]
    fn a_notice_that_moves_up_under_the_pointer_has_to_settle_again() {
        let mut state = told(true, SidePanel::Chat, None);
        let below = told(true, SidePanel::Files, Some(Uuid::from_u128(7)));
        state.banners.extend(below.banners);
        let gone = |state: &mut AppState| {
            state.banners.remove(0);
        };
        let accept = |h: &mut Harness| h.get_by_label("Accept").click();
        let out = as_it_changes(state, gone, |_| {}, accept);
        assert_eq!(done(&out), Vec::<&Action>::new());
    }

    #[test]
    fn somebody_who_goes_on_typing_can_still_answer_a_notice() {
        let offer = Uuid::from_u128(7);
        let state = told(true, SidePanel::Files, Some(offer));
        let out = click_in(SIZE, state, session::show, |h| {
            for _ in 0..20 {
                h.key_press(egui::Key::A);
                h.run_steps(2);
            }
            h.get_by_label("Accept").click();
        });
        assert!(out.contains(&Action::AcceptFile(offer)), "{out:?}");
    }

    #[test]
    fn typing_and_clicks_beside_a_notice_still_go_to_the_other_desk() {
        let state = told(true, SidePanel::Chat, None);
        let out = click_in(SIZE, state, session::show, |h| {
            h.key_press(egui::Key::A);
            h.run_steps(2);
            let beside = pos2(400.0, 400.0);
            h.hover_at(beside);
            h.step();
            h.drag_at(beside);
            h.step();
            h.drop_at(beside);
        });
        let sent = |wanted: fn(&InputEvent) -> bool| {
            out.iter()
                .any(|a| matches!(a, Action::RemoteInput(event) if wanted(event)))
        };
        assert!(sent(|e| matches!(e, InputEvent::KeyDown { .. })), "{out:?}");
        assert!(
            sent(|e| matches!(e, InputEvent::MouseDown { .. })),
            "{out:?}"
        );
    }

    #[test]
    fn nothing_is_said_over_a_panel_that_is_open() {
        let mut state = told(true, SidePanel::Chat, None);
        state.session.as_mut().unwrap().panel = SidePanel::Chat;
        click_in(SIZE, state, session::show, |h| {
            assert!(h.query_by_label_contains("Open chat").is_none());
        });
    }
}
