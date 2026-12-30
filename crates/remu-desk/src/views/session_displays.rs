//! Choosing which of the other desk's screens to look at: drawn in the toolbar
//! the way they stand there, and one click or one shortcut away.

use egui::{
    pos2, vec2, Align2, Color32, CursorIcon, Id, Rect, Response, Sense, Stroke, StrokeKind, Ui,
    Vec2, WidgetInfo, WidgetType,
};
use egui_phosphor::regular as icons;
use remu_proto::DisplayInfo;

use crate::arrangement::{self, Drawing, Push, Room};
use crate::controls::{focus_ring, tip, MenuRow, MENU_WIDTH};
use crate::hold::Hold;
use crate::state::{Action, SessionUi};
use crate::theme::{ease, motion, radius, Face, Palette};
use crate::views::session::let_go;
use crate::views::session_toolbar::{menu, shortcut, summoned_by, Row, Tool};

/// The least a drawn screen may be and still be easy to hit. Displays that
/// stand on top of each other come out smaller than this, and go in a row.
const LEAST: Vec2 = vec2(30.0, 20.0);
const WIDEST: f32 = 190.0;

/// Only shown when there is a choice to make: one monitor needs no picker.
pub(super) fn has_choice(session: &SessionUi) -> bool {
    session.displays.len() >= 2
}

/// Whether `display` can be chosen now, and if not, why not.
fn display_choice(session: &SessionUi, display: &DisplayInfo) -> Result<(), &'static str> {
    if session.pending_display.is_some() {
        return Err("A switch is already under way");
    }
    if !session.permissions.display_switch {
        return Err("The other desk does not let you choose its display");
    }
    if !crate::displays::fits_encoder(display.width, display.height) {
        return Err("Too large for the other desk to stream");
    }
    Ok(())
}

/// Asks for `display`, releasing the host first: the next click after a
/// switch lands on another screen, and a button still down would drag
/// across to it.
fn choose_display(
    ctx: &egui::Context,
    session: &SessionUi,
    display: &DisplayInfo,
    out: &mut Vec<Action>,
) {
    if display.id == session.active_display || display_choice(session, display).is_err() {
        return;
    }
    let_go(ctx, session, out);
    out.push(Action::SwitchDisplay(display.id.clone()));
}

/// The name of a display, if it has one for a person to read. A Windows host
/// before 0.4 gives the device path instead, `\\.\DISPLAY1`.
fn own_name(display: &DisplayInfo) -> Option<&str> {
    let name = display.name.trim();
    (!name.is_empty() && !name.starts_with(r"\\.\")).then_some(name)
}

/// What to call a display: by its number, if it has no name.
pub(super) fn display_name(all: &[DisplayInfo], display: &DisplayInfo) -> String {
    own_name(display).map_or_else(
        || {
            let index = all.iter().position(|d| d.id == display.id).unwrap_or(0);
            format!("Display {}", index + 1)
        },
        str::to_owned,
    )
}

fn display_details(session: &SessionUi, display: &DisplayInfo) -> String {
    let mut details = format!(
        "{}\n{} by {}",
        display_name(&session.displays, display),
        display.width,
        display.height
    );
    if !display.accepts_input {
        details.push('\n');
        details.push_str(Hold::Unplaceable(display.input_block).sentence());
    }
    if let Err(why) = display_choice(session, display) {
        details.push('\n');
        details.push_str(why);
    }
    details
}

/// The displays as they are drawn in a toolbar `height` tall, if they can be.
pub(super) fn drawing(session: &SessionUi, height: f32) -> Option<Drawing> {
    let room = Room {
        size: vec2(WIDEST, height - 20.0),
        tallest: 27.0,
        least: LEAST,
    };
    has_choice(session)
        .then(|| arrangement::draw(&session.displays, room))
        .flatten()
}

/// The display the pending switch is on its way to.
fn wanted(session: &SessionUi) -> Option<&DisplayInfo> {
    let pending = session.pending_display.as_ref()?;
    session.displays.iter().find(|d| d.id == pending.display_id)
}

/// One of the displays, in `rect`: solid while it is the one shown, and lit up
/// from the click on while it is the one asked for.
fn screen(
    ui: &Ui,
    p: &Palette,
    session: &SessionUi,
    index: usize,
    rect: Rect,
    id: Id,
) -> (Response, bool) {
    let display = &session.displays[index];
    let active = display.id == session.active_display;
    let pending = wanted(session).is_some_and(|w| w.id == display.id);
    let usable = display_choice(session, display).is_ok();
    let sense = if usable {
        Sense::click()
    } else {
        Sense::hover()
    };
    // A little more than is drawn, being small.
    let response = ui.interact(rect.expand(1.5), id, sense);
    let number = index + 1;
    let name = match own_name(display) {
        Some(name) => format!("Display {number}: {name}"),
        None => format!("Display {number}"),
    };
    response.widget_info(|| WidgetInfo::selected(WidgetType::RadioButton, usable, active, &name));

    let pulse = if pending {
        ui.ctx().request_repaint();
        let time = ui.input(|i| i.time) as f32;
        0.75 + 0.25 * (time * 6.0).sin()
    } else {
        1.0
    };
    let moving = session.pending_display.is_some();
    let (fill, line, ink) = if pending {
        (p.blue.gamma_multiply(pulse), Color32::WHITE, Color32::WHITE)
    } else if active && moving {
        // Still what is on the screen, and on its way out.
        (p.text_3, p.text_3, p.surface)
    } else if active {
        (Color32::WHITE, Color32::WHITE, p.blue_pressed)
    } else if usable && response.hovered() {
        (p.hover, Color32::WHITE, p.text)
    } else if usable {
        (Color32::TRANSPARENT, p.text_3, p.text_2)
    } else {
        (Color32::TRANSPARENT, p.line, p.text_3)
    };
    let painter = ui.painter();
    let corner = if rect.height() < 20.0 { 3 } else { 5 };
    painter.rect(
        rect,
        f32::from(corner),
        fill,
        Stroke::new(1.5, line),
        StrokeKind::Inside,
    );
    let face = if rect.height() < 16.0 {
        Face::Label
    } else {
        Face::SmallStrong
    };
    let font = face.font(ui.ctx());
    painter.text(rect.center(), Align2::CENTER_CENTER, number, font, ink);
    focus_ring(ui, &response, rect, corner, p.link);
    let response = if usable && !active {
        response.on_hover_cursor(CursorIcon::PointingHand)
    } else {
        response
    };
    (response, usable)
}

/// The displays in the toolbar.
pub(super) fn draw(
    row: &mut Row<'_>,
    session: &SessionUi,
    drawing: &Drawing,
    platform: &str,
    out: &mut Vec<Action>,
) {
    row.x += 4.0;
    let corner = pos2(row.x, (row.rect.center().y - drawing.size.y / 2.0).round());
    for (index, place) in drawing.screens.iter().enumerate() {
        let display = &session.displays[index];
        let rect = place.translate(corner.to_vec2());
        let id = row.ui.id().with(("display", index));
        let (response, usable) = screen(row.ui, row.p, session, index, rect, id);
        row.note(&response, usable);
        let mut about = display_details(session, display);
        if display_choice(session, display).is_ok() {
            about.push_str(&format!(
                "\n{} shows the next one",
                shortcut(platform, NEXT)
            ));
        }
        if tip(response, about).clicked() {
            choose_display(row.ui.ctx(), session, display, out);
        }
    }
    row.x += drawing.size.x + 4.0;
}

pub(super) fn display_count(session: &SessionUi) -> String {
    let active = session
        .displays
        .iter()
        .position(|d| d.id == session.active_display);
    match active {
        Some(index) => format!("{} of {}", index + 1, session.displays.len()),
        None => format!("{} displays", session.displays.len()),
    }
}

/// The same choice where there is no room to draw them in the toolbar.
pub(super) fn button(
    row: &mut Row<'_>,
    session: &SessionUi,
    platform: &str,
    out: &mut Vec<Action>,
) {
    let count = display_count(session);
    let tool = Tool::new(icons::MONITOR, &count, "The other desk's displays")
        .named(format!("Display {count}"));
    let button = row.tool_as("displays", &count, tool);
    let p = row.p;
    menu(&button, p, |ui| {
        let room = Room {
            size: vec2(MENU_WIDTH - 24.0, 110.0),
            tallest: 56.0,
            least: vec2(24.0, 16.0),
        };
        let before = out.len();
        if let Some(drawing) = arrangement::draw(&session.displays, room) {
            let size = vec2(ui.available_width(), drawing.size.y + 24.0);
            let (area, _) = ui.allocate_exact_size(size, Sense::hover());
            let corner = area.center() - drawing.size / 2.0;
            for (index, place) in drawing.screens.iter().enumerate() {
                let display = &session.displays[index];
                let rect = place.translate(corner.to_vec2());
                let id = ui.id().with(("display", index));
                let (response, _) = screen(ui, p, session, index, rect, id);
                if tip(response, display_details(session, display)).clicked() {
                    choose_display(ui.ctx(), session, display, out);
                }
            }
        }
        for (index, display) in session.displays.iter().enumerate() {
            let active = display.id == session.active_display;
            let choice = display_choice(session, display);
            let name = display_name(&session.displays, display);
            let label = match own_name(display) {
                Some(name) => format!("{}  {name}", index + 1),
                None => name.clone(),
            };
            let entry = MenuRow::new(&label)
                .name(&name)
                .ticked(active)
                .shortcut(if display.accepts_input {
                    ""
                } else {
                    "Watch only"
                })
                .enabled(active || choice.is_ok(), choice.err().unwrap_or_default())
                .show(ui, p);
            if entry.clicked() {
                choose_display(ui.ctx(), session, display, out);
            }
        }
        crate::controls::menu_divider(ui, p);
        let next = MenuRow::new("Next display")
            .shortcut(&shortcut(platform, NEXT))
            .enabled(next(session).is_some(), "")
            .show(ui, p);
        if next.clicked() {
            go_to_next(ui.ctx(), session, out);
        }
        if out.len() > before {
            ui.close();
        }
    });
}

/// The letter that goes to the next display, with the modifiers the toolbar's
/// own shortcut has.
const NEXT: &str = "N";

/// The display after the one shown that can be chosen, round and round.
fn next(session: &SessionUi) -> Option<&DisplayInfo> {
    let all = &session.displays;
    let here = all.iter().position(|d| d.id == session.active_display);
    let from = here.map_or(0, |n| n + 1);
    (0..all.len())
        .map(|n| &all[(from + n) % all.len()])
        .find(|d| d.id != session.active_display && display_choice(session, d).is_ok())
}

fn go_to_next(ctx: &egui::Context, session: &SessionUi, out: &mut Vec<Action>) {
    if let Some(display) = next(session) {
        choose_display(ctx, session, display, out);
    }
}

/// Goes to the next display when its shortcut is pressed. With one display
/// there is nowhere to go, and the keys are the other desk's like any other.
pub(super) fn on_shortcut(ctx: &egui::Context, session: &SessionUi, out: &mut Vec<Action>) {
    if has_choice(session) && summoned_by(ctx, egui::Key::N) {
        go_to_next(ctx, session, out);
    }
}

/// Moves on to the display that stands past the edge the pointer is pushed
/// against, for somebody who asked for that.
pub(super) fn follow(
    ui: &Ui,
    session: &SessionUi,
    picture: Rect,
    stage: &Response,
    out: &mut Vec<Action>,
) {
    let id = Id::new("remu-display-push");
    let mut push: Push = ui.data(|d| d.get_temp(id)).unwrap_or_default();
    if let Some(Hold::Switching | Hold::PersonThere(_)) = Hold::of(session) {
        push.pause();
        ui.data_mut(|d| d.insert_temp(id, push));
        return;
    }
    let (pointer, down, now) = ui.input(|i| (i.pointer.hover_pos(), i.pointer.any_down(), i.time));
    let at = pointer
        .filter(|_| stage.contains_pointer() && !down && session.input_reaches_host())
        .and_then(|at| arrangement::against(picture, at));
    let there = at.and_then(|(side, along)| {
        let past = arrangement::beyond(&session.displays, &session.active_display, side, along)?;
        Some((side, past))
    });
    // An edge with nothing past it is still one, so that the pointer waiting
    // on it after a switch is not taken for a new push.
    let pushed = push.step(at.map(|(side, _)| side), now);
    if let (Some(_), Some((_, display))) = (pushed, there) {
        choose_display(ui.ctx(), session, display, out);
    } else if push.waiting() && there.is_some() {
        ui.ctx().request_repaint();
    }
    ui.data_mut(|d| d.insert_temp(id, push));
}

/// Over the old picture until the new one is there: what is being waited for.
pub(super) fn switching(ui: &Ui, p: &Palette, session: &SessionUi, stage: Rect, picture: Rect) {
    let id = Id::new("remu-switching");
    let t = ease(ui.ctx(), id, session.switching(), motion::SWITCH);
    if t <= 0.0 {
        return;
    }
    let painter = ui.painter_at(stage);
    painter.rect_filled(picture, 0.0, Color32::from_black_alpha((110.0 * t) as u8));
    let name = wanted(session)
        .or_else(|| session.active_display_info())
        .map(|d| display_name(&session.displays, d));
    let words = name.map_or_else(
        || "Switching display".to_owned(),
        |name| format!("Switching to {name}"),
    );
    let ink = p.text.gamma_multiply(t);
    let words = Face::Strong.line_galley(ui.ctx(), &words, ink, stage.width() - 80.0);
    let size = words.size() + vec2(40.0, 20.0);
    let pill = Rect::from_center_size(stage.center(), size);
    painter.rect_filled(pill, radius::CARD, p.surface.gamma_multiply(t));
    painter.galley(pill.center() - words.size() / 2.0, words, ink);
}

#[cfg(test)]
mod tests {
    use egui_kittest::kittest::Queryable;
    use remu_proto::{DisplayBounds, InputEvent};

    use super::*;
    use crate::state::{AppState, PendingSwitch};
    use crate::views::session;
    use crate::views::test_support::{click_in, with_displays};

    fn switching_to(display: &str) -> Option<PendingSwitch> {
        Some(PendingSwitch {
            display_id: display.into(),
            since: std::time::Instant::now(),
        })
    }

    #[test]
    fn choosing_another_display_releases_the_host_before_asking_to_switch() {
        let session = with_displays();
        let mut out = Vec::new();
        choose_display(
            &egui::Context::default(),
            &session,
            &session.displays[1],
            &mut out,
        );
        assert_eq!(
            out,
            vec![
                Action::RemoteInput(InputEvent::ReleaseAll),
                Action::SwitchDisplay("display:2".into())
            ]
        );
    }

    #[test]
    fn choosing_the_display_already_shown_asks_for_nothing() {
        let session = with_displays();
        let mut out = Vec::new();
        choose_display(
            &egui::Context::default(),
            &session,
            &session.displays[0],
            &mut out,
        );
        assert!(out.is_empty(), "{out:?}");
    }

    #[test]
    fn nothing_is_asked_while_a_switch_is_pending() {
        let mut session = with_displays();
        session.pending_display = switching_to("display:2");
        let mut out = Vec::new();
        choose_display(
            &egui::Context::default(),
            &session,
            &session.displays[1],
            &mut out,
        );
        assert!(out.is_empty(), "{out:?}");
        assert!(display_choice(&session, &session.displays[1]).is_err());
    }

    #[test]
    fn nothing_is_asked_when_the_host_forbids_choosing_a_display() {
        let mut session = with_displays();
        session.permissions.display_switch = false;
        let mut out = Vec::new();
        choose_display(
            &egui::Context::default(),
            &session,
            &session.displays[1],
            &mut out,
        );
        assert!(out.is_empty(), "{out:?}");
    }

    #[test]
    fn a_display_too_large_to_stream_cannot_be_chosen() {
        let session = with_displays();
        assert_eq!(
            display_choice(&session, &session.displays[2]),
            Err("Too large for the other desk to stream")
        );
        let mut out = Vec::new();
        choose_display(
            &egui::Context::default(),
            &session,
            &session.displays[2],
            &mut out,
        );
        assert!(out.is_empty(), "{out:?}");
    }

    #[test]
    fn a_single_display_needs_no_picker() {
        let mut session = with_displays();
        assert!(has_choice(&session));
        session.displays.truncate(1);
        assert!(!has_choice(&session));
        session.displays.clear();
        assert!(!has_choice(&session));
    }

    #[test]
    fn an_unnamed_monitor_still_gets_a_label() {
        let mut displays = with_displays().displays;
        displays[0].name = String::new();
        displays[1].name = "  ".into();
        assert_eq!(display_name(&displays, &displays[0]), "Display 1");
        assert_eq!(display_name(&displays, &displays[1]), "Display 2");
        // As 0.3 on Windows says it, which numbers them its own way.
        displays[2].name = r"\\.\DISPLAY1".into();
        assert_eq!(display_name(&displays, &displays[2]), "Display 3");
    }

    /// The three of [`with_displays`], standing side by side with the last one
    /// on the left.
    fn standing() -> SessionUi {
        let mut session = with_displays();
        for (display, x) in session.displays.iter_mut().zip([0, 1512, -2560]) {
            display.bounds = Some(DisplayBounds {
                x,
                y: 0,
                width: if x < 0 { 2560 } else { 1920 },
                height: 1080,
            });
        }
        session.displays[0].bounds.as_mut().unwrap().width = 1512;
        session.displays[2].width = 2560;
        session.displays[2].height = 1440;
        session
    }

    fn shown(session: SessionUi) -> AppState {
        AppState {
            session: Some(SessionUi {
                pinned: true,
                ..session
            }),
            ..AppState::default()
        }
    }

    fn asked(out: &[Action]) -> Option<&str> {
        out.iter().find_map(|a| match a {
            Action::SwitchDisplay(id) => Some(id.as_str()),
            _ => None,
        })
    }

    #[test]
    fn the_screens_stand_in_the_toolbar_the_way_they_do_there_and_take_one_click() {
        let out = click_in(vec2(1200.0, 800.0), shown(standing()), session::show, |h| {
            let place = |n: &str| h.get_by_label_contains(n).rect();
            let (one, two, three) = (
                place("Display 1:"),
                place("Display 2:"),
                place("Display 3:"),
            );
            assert!(three.right() <= one.center().x && one.right() <= two.center().x);
            h.get_by_label("Display 3: LG UltraFine 5K").click();
        });
        assert_eq!(asked(&out), Some("display:3"));
    }

    /// The pointer that brought the next screen up is still against that edge
    /// when it comes, and when the person there lets go of the mouse.
    #[test]
    fn one_push_moves_on_by_one_screen_however_long_the_pointer_stays_there() {
        let ctx = egui::Context::default();
        let mut session = standing();
        session.active_display = "display:3".into();
        let picture = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 500.0));
        let frames = |session: &SessionUi, count: usize| {
            let mut out = Vec::new();
            for _ in 0..count {
                let input = egui::RawInput {
                    screen_rect: Some(picture),
                    events: vec![egui::Event::PointerMoved(pos2(799.0, 250.0))],
                    ..Default::default()
                };
                let _ = ctx.run_ui(input, |ui| {
                    let stage = ui.interact(picture, Id::new("stage"), Sense::click_and_drag());
                    follow(ui, session, picture, &stage, &mut out);
                });
            }
            out
        };
        assert_eq!(asked(&frames(&session, 60)), Some("display:1"));

        session.pending_display = switching_to("display:1");
        assert_eq!(asked(&frames(&session, 5)), None);
        session.pending_display = None;
        session.active_display = "display:1".into();
        assert_eq!(asked(&frames(&session, 60)), None, "that was one push");

        session.held_by_person = Some(remu_proto::InputDevice::Mouse);
        assert_eq!(asked(&frames(&session, 5)), None);
        session.held_by_person = None;
        assert_eq!(asked(&frames(&session, 60)), None, "nobody pushed again");
    }

    #[test]
    fn the_next_display_skips_what_cannot_be_shown_and_comes_round_again() {
        let mut session = with_displays();
        assert_eq!(next(&session).unwrap().id, "display:2");
        session.active_display = "display:2".into();
        // The third is too large to stream.
        assert_eq!(next(&session).unwrap().id, "display:1");
        session.pending_display = switching_to("display:1");
        assert_eq!(next(&session), None);
        session.pending_display = None;
        session.displays.truncate(1);
        session.active_display = "display:1".into();
        assert_eq!(next(&session), None);
    }
}
