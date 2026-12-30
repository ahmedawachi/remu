//! The picture the interface is made of: a desk is a screen.
//!
//! Remu's icon is one screen drawn as an outline and a solid one in front of
//! it. The outline is always this desk and the solid one always the other,
//! and how far apart they are is the state of the connection: overlapping
//! while connected or asking, apart once it has ended.

use egui::{
    pos2, vec2, Color32, CornerRadius, FontId, Painter, Pos2, Rect, Response, Sense, Stroke,
    StrokeKind, Ui, Vec2,
};
use egui_phosphor::regular as icons;
use remu_proto::PeerId;

use crate::controls::{blend, icon};
use crate::fonts::{self, Family};
use crate::theme::{tint, Palette};

/// How tall a screen is for its width.
const ASPECT: f32 = 0.728;

pub const PAIR: Vec2 = vec2(150.0, 100.0);
const PAIR_SCREEN: Vec2 = vec2(96.0, 70.0);
const PAIR_OFFSET: Vec2 = vec2(54.0, 30.0);
const PAIR_TRAVEL: f32 = 86.0;

/// The first letters of the first two words.
pub fn initials(name: &str) -> String {
    name.split_whitespace()
        .filter_map(|word| word.chars().find(|c| c.is_alphanumeric()))
        .take(2)
        .flat_map(char::to_uppercase)
        .collect()
}

pub fn screen_size(width: f32) -> Vec2 {
    vec2(width, width * ASPECT)
}

/// Paints a desk's screen into `rect`. Without a name there are no initials to
/// show, and the number is written out beside it anyway.
pub fn paint_screen(painter: &Painter, rect: Rect, id: Option<PeerId>, name: &str) {
    let width = rect.width();
    let fill = id.map_or(Color32::from_rgb(0x4b, 0x5a, 0x70), tint);
    painter.rect_filled(rect, width * 0.13, fill);
    let initials = initials(name);
    if initials.is_empty() {
        icon(
            painter,
            rect.center(),
            icons::MONITOR,
            width * 0.42,
            Color32::WHITE,
        );
    } else {
        let font = FontId::new(width * 0.31, fonts::family(painter.ctx(), Family::Semibold));
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            initials,
            font,
            Color32::WHITE,
        );
    }
}

pub fn desk_screen(ui: &mut Ui, id: Option<PeerId>, name: &str, width: f32) -> Response {
    let (rect, response) = ui.allocate_exact_size(screen_size(width), Sense::hover());
    paint_screen(ui.painter(), rect, id, name);
    response
}

/// Both screens. `gap` is 0 while the two desks are connected and 1 once they
/// are not; `ground` is what they stand on, so the solid one can cut the
/// outline.
pub fn screen_pair(
    ui: &mut Ui,
    p: &Palette,
    ground: Color32,
    id: Option<PeerId>,
    name: &str,
    gap: f32,
) -> Response {
    let gap = gap.clamp(0.0, 1.0);
    let size = PAIR + vec2(PAIR_TRAVEL * gap, 0.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    paint_pair(ui.painter(), p, ground, rect.min, id, name, gap);
    response
}

pub fn paint_pair(
    painter: &Painter,
    p: &Palette,
    ground: Color32,
    at: Pos2,
    id: Option<PeerId>,
    name: &str,
    gap: f32,
) {
    let outline = Rect::from_min_size(at, PAIR_SCREEN);
    painter.rect_stroke(
        outline,
        CornerRadius::same(13),
        Stroke::new(7.0, blend(p.link, p.edge, gap)),
        StrokeKind::Inside,
    );
    let solid = Rect::from_min_size(
        pos2(
            at.x + PAIR_OFFSET.x + PAIR_TRAVEL * gap,
            at.y + PAIR_OFFSET.y,
        ),
        PAIR_SCREEN,
    );
    painter.rect_filled(solid.expand(5.0), 15.0, ground);
    paint_screen(painter, solid, id, name);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initials_come_from_the_first_two_words() {
        assert_eq!(initials("Reception PC"), "RP");
        assert_eq!(initials("site office two"), "SO");
        assert_eq!(initials("Laptop"), "L");
        assert_eq!(initials("(old) server"), "OS");
        assert_eq!(initials("  "), "");
        assert_eq!(initials("- !"), "");
    }
}
