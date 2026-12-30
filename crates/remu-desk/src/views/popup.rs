//! The small window that comes forward by itself where the system shows no
//! notifications: what happened, and the way to it.

use egui::{pos2, vec2, CursorIcon, Id, Rect, Sense, Stroke, StrokeKind, Ui};
use egui::{WidgetInfo, WidgetType};
use egui_phosphor::regular as icons;

use crate::attention::Topic;
use crate::controls::{icon_fill, IconButton};
use crate::notices::Popup;
use crate::state::Action;
use crate::theme::{Face, Palette};

pub const SIZE: egui::Vec2 = vec2(360.0, 92.0);
const PAD: f32 = 16.0;
const LEAD: f32 = 36.0;

/// Fills the window. All of it is the button.
pub fn show(ui: &mut Ui, p: &Palette, popup: &Popup, out: &mut Vec<Action>) {
    let ctx = ui.ctx().clone();
    let rect = ui.max_rect();
    let response = ui.interact(rect, Id::new("remu-popup-open"), Sense::click());
    let name = format!("Open Remu: {}, {}", popup.title, popup.body);
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, &name));
    let fill = if response.hovered() {
        p.hover
    } else {
        p.raised
    };
    ui.painter().rect_filled(rect, 0.0, fill);
    // There is no frame around it to tell it from the window behind.
    ui.painter()
        .rect_stroke(rect, 0.0, Stroke::new(1.0, p.edge), StrokeKind::Inside);

    let glyph = match popup.topic {
        Topic::Chat => icons::CHAT_CIRCLE,
        Topic::Files => icons::FILE_ARROW_DOWN,
        Topic::Request => icons::MONITOR_ARROW_UP,
        Topic::Session => icons::MONITOR,
    };
    let inside = rect.shrink(PAD);
    icon_fill(
        ui.painter(),
        pos2(inside.left() + 12.0, inside.center().y),
        glyph,
        24.0,
        p.link,
    );
    let left = inside.left() + LEAD;
    let room = inside.right() - left - 24.0;
    let title = Face::Strong.line_galley(&ctx, &popup.title, p.text, room);
    let mut layout =
        egui::text::LayoutJob::simple(popup.body.clone(), Face::Small.font(&ctx), p.text_2, room);
    layout.wrap.max_rows = 2;
    let body = ctx.fonts_mut(|f| f.layout_job(layout));
    let height = title.size().y + 2.0 + body.size().y;
    let mut y = rect.center().y - height / 2.0;
    for galley in [title, body] {
        let tall = galley.size().y + 2.0;
        ui.painter().galley(pos2(left, y), galley, p.text);
        y += tall;
    }
    let close = IconButton::new(icons::X, "Dismiss").size(24.0).show_at(
        ui,
        p,
        pos2(rect.right() - 18.0, rect.top() + 18.0),
        Id::new("remu-popup-close"),
    );
    if close.clicked() {
        out.push(Action::DismissPopup);
    } else if response.on_hover_cursor(CursorIcon::PointingHand).clicked() {
        out.push(Action::OpenNotice(popup.topic));
    }
}

/// Where the window goes: at the top right of Remu's own, which is a place
/// known to be on one of the screens, or the corner every desktop has.
pub fn place(remu: Option<Rect>) -> egui::Pos2 {
    match remu {
        Some(window) if window.is_positive() && window.width() > SIZE.x + 48.0 => {
            window.right_top() + vec2(-SIZE.x - 24.0, 48.0)
        }
        _ => pos2(24.0, 48.0),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use egui_kittest::kittest::Queryable;

    use super::*;
    use crate::state::AppState;
    use crate::views::test_support::click_in;

    fn click(label: &'static str) -> Vec<Action> {
        let popup = Popup {
            topic: Topic::Chat,
            title: "Reception PC".into(),
            body: "are you there?".into(),
            until: Instant::now(),
        };
        click_in(
            SIZE,
            AppState::default(),
            move |ui, state, out| show(ui, &state.palette, &popup, out),
            move |h| h.get_by_label_contains(label).click(),
        )
    }

    #[test]
    fn a_click_anywhere_but_on_the_cross_opens_remu() {
        assert_eq!(click("Open Remu"), [Action::OpenNotice(Topic::Chat)]);
        assert_eq!(click("Dismiss"), [Action::DismissPopup]);
    }

    #[test]
    fn it_comes_up_where_there_is_a_screen() {
        let window = Rect::from_min_size(pos2(2_000.0, -300.0), vec2(1180.0, 760.0));
        assert!(window.contains(place(Some(window))));
        // Minimised on Windows, a window says it is far off every screen.
        let gone = Rect::from_min_size(pos2(-32_000.0, -32_000.0), vec2(160.0, 28.0));
        assert_eq!(place(Some(gone)), pos2(24.0, 48.0));
        assert_eq!(place(None), pos2(24.0, 48.0));
    }
}
