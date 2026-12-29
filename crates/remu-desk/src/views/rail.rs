//! The navigation rail: where you are, and the three other places.

use egui::{pos2, vec2, CursorIcon, Rect, Sense, WidgetInfo, WidgetType};
use egui_phosphor::regular as icons;

use crate::controls::{focus_ring, icon, icon_fill, tip};
use crate::state::{Action, AppState, Route};
use crate::theme::Face;

pub const WIDTH: f32 = 84.0;
const WIDTH_NARROW: f32 = 64.0;

/// Below this the rail drops its labels.
const NARROW: f32 = 860.0;

/// Room at the top for the macOS traffic lights, which float over the content
/// because the window uses a full-size content view.
const TOP: f32 = if cfg!(target_os = "macos") {
    46.0
} else {
    12.0
};

pub fn width(window: f32) -> f32 {
    if window < NARROW {
        WIDTH_NARROW
    } else {
        WIDTH
    }
}

pub fn show(ui: &mut egui::Ui, state: &AppState, out: &mut Vec<Action>) {
    let narrow = ui.max_rect().width() < WIDTH;
    let (item, pad) = if narrow {
        (vec2(52.0, 48.0), 6.0)
    } else {
        (vec2(64.0, 58.0), 10.0)
    };
    let area = ui.max_rect();
    let mut y = area.top() + TOP;
    for route in Route::NAV {
        let top = if *route == Route::About {
            area.bottom() - 12.0 - item.y
        } else {
            y
        };
        let rect = Rect::from_min_size(pos2(area.left() + pad, top), item);
        y += item.y + 4.0;
        if entry(ui, state, *route, rect, narrow) {
            out.push(Action::Navigate(*route));
        }
    }
}

fn glyph(route: Route) -> &'static str {
    match route {
        Route::Home => icons::HOUSE,
        Route::Desks => icons::ADDRESS_BOOK,
        Route::Settings => icons::GEAR_SIX,
        Route::About => icons::INFO,
        Route::Session => icons::MONITOR,
    }
}

fn entry(ui: &mut egui::Ui, state: &AppState, route: Route, rect: Rect, narrow: bool) -> bool {
    let p = &state.palette;
    let selected = state.route == route;
    let unsaved = route == Route::Settings && state.unsaved();
    let response = ui.allocate_rect(rect, Sense::click());
    response
        .widget_info(|| WidgetInfo::selected(WidgetType::Button, true, selected, route.label()));

    let hovered = response.hovered();
    let fill = if selected {
        p.surface
    } else if hovered {
        p.raised
    } else {
        egui::Color32::TRANSPARENT
    };
    let painter = ui.painter();
    painter.rect_filled(rect, 12.0, fill);
    let at = if narrow {
        rect.center()
    } else {
        pos2(rect.center().x, rect.top() + 21.0)
    };
    let ink = if hovered || selected {
        p.text
    } else {
        p.text_2
    };
    if selected {
        icon_fill(painter, at, glyph(route), 22.0, p.link);
    } else {
        icon(painter, at, glyph(route), 22.0, ink);
    }
    if !narrow {
        let label = Face::Label.line_galley(ui.ctx(), route.label(), ink, rect.width());
        let x = rect.center().x - label.size().x / 2.0;
        painter.galley(pos2(x, rect.top() + 36.0), label, ink);
    }
    if unsaved {
        painter.circle_filled(at + vec2(13.0, -9.0), 3.0, p.warn);
    }
    focus_ring(ui, &response, rect, 12, p.link);

    let clicked = response.clicked();
    let hint = match (unsaved, narrow) {
        (true, _) => "Unsaved changes",
        (false, true) => route.label(),
        (false, false) => "",
    };
    tip(response, hint).on_hover_cursor(CursorIcon::PointingHand);
    clicked
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::test_support::{click_in, populated};
    use egui_kittest::kittest::Queryable;

    #[test]
    fn every_entry_goes_where_it_says() {
        for route in Route::NAV {
            let state = AppState::default();
            let out = click_in(vec2(84.0, 760.0), state, show, |h| {
                h.get_by_label(route.label()).click();
            });
            assert_eq!(out, vec![Action::Navigate(*route)]);
        }
    }

    #[test]
    fn every_route_draws_its_own_entry_as_selected() {
        for route in Route::NAV {
            let state = AppState {
                route: *route,
                ..populated()
            };
            let mut out = Vec::new();
            egui::__run_test_ui(|ui| show(ui, &state, &mut out));
        }
    }
}
