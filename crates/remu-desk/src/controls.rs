//! The controls every screen is built from.
//!
//! They are painted here rather than styled `egui::Button`s because each one
//! has a fill of its own at rest, under the pointer and pressed, and a focus
//! ring, and egui offers one fill. Two things follow from painting by hand,
//! and every control below does both: it says what it is to screen readers
//! (which is also how the tests find it), and it draws its own focus.

use egui::text_edit::TextEditOutput;
use egui::{
    pos2, vec2, Align, Align2, Color32, Context, CornerRadius, CursorIcon, FontId, Frame, Id,
    Margin, Painter, Pos2, Rect, Response, Sense, Shape, Stroke, StrokeKind, TextEdit, Ui, Vec2,
    WidgetInfo, WidgetType,
};

use crate::fonts::{self, Family};
use crate::theme::{ease, motion, radius, Face, Palette};

/// The label on the one white button there is, on the blue field.
const ON_WHITE: Color32 = Color32::from_rgb(0x1a, 0x4f, 0xae);
const WHITE_HOVER: Color32 = Color32::from_rgb(0xea, 0xf1, 0xff);

pub const BUTTON_HEIGHT: f32 = 36.0;
pub const LARGE_HEIGHT: f32 = 48.0;

/// Draws one glyph of the icon font, centred on `center`.
pub fn icon(painter: &Painter, center: Pos2, glyph: &str, size: f32, color: Color32) -> Rect {
    glyph_in(painter, center, glyph, size, color, Family::Icons)
}

/// The filled drawing of the same icon: selected, or a status.
pub fn icon_fill(painter: &Painter, center: Pos2, glyph: &str, size: f32, color: Color32) -> Rect {
    glyph_in(painter, center, glyph, size, color, Family::IconsFill)
}

fn glyph_in(
    painter: &Painter,
    center: Pos2,
    glyph: &str,
    size: f32,
    color: Color32,
    family: Family,
) -> Rect {
    let font = FontId::new(size, fonts::family(painter.ctx(), family));
    painter.text(center, Align2::CENTER_CENTER, glyph, font, color)
}

/// An icon that takes part in a row like a word does.
pub fn inline_icon(ui: &mut Ui, glyph: &str, size: f32, color: Color32, filled: bool) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(size, size.max(18.0)), Sense::hover());
    let family = if filled {
        Family::IconsFill
    } else {
        Family::Icons
    };
    glyph_in(ui.painter(), rect.center(), glyph, size, color, family);
    response
}

/// The ring around whatever the keyboard is on, two points clear of it.
pub fn focus_ring(ui: &Ui, response: &Response, rect: Rect, corner: u8, color: Color32) {
    if response.has_focus() {
        ui.painter().rect_stroke(
            rect.expand(2.0),
            CornerRadius::same(corner.saturating_add(2)),
            Stroke::new(2.0, color),
            StrokeKind::Outside,
        );
    }
}

/// The colour between two, `t` of the way.
pub fn blend(from: Color32, to: Color32, t: f32) -> Color32 {
    from.lerp_to_gamma(to, t.clamp(0.0, 1.0))
}

/// A tooltip, in the small face and wrapped before it becomes a banner.
pub fn tip(response: Response, text: impl Into<String>) -> Response {
    let text = text.into();
    if text.is_empty() {
        return response;
    }
    response.on_hover_ui(|ui| {
        ui.set_max_width(300.0);
        let color = ui.visuals().text_color();
        let text = Face::Small.rich(ui.ctx(), text, color);
        ui.label(text);
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Primary,
    Secondary,
    Quiet,
    End,
    White,
}

/// A button with a word on it. At most one [`Button::primary`] per view.
#[must_use = "a button does nothing until it is shown"]
pub struct Button<'a> {
    label: &'a str,
    icon: Option<&'a str>,
    kind: Kind,
    large: bool,
    width: Option<f32>,
    height: Option<f32>,
    disabled: Option<&'a str>,
    id: Option<Id>,
    name: Option<&'a str>,
}

impl<'a> Button<'a> {
    fn new(label: &'a str, kind: Kind) -> Self {
        Self {
            label,
            icon: None,
            kind,
            large: false,
            width: None,
            height: None,
            disabled: None,
            id: None,
            name: None,
        }
    }

    pub fn primary(label: &'a str) -> Self {
        Self::new(label, Kind::Primary)
    }

    pub fn secondary(label: &'a str) -> Self {
        Self::new(label, Kind::Secondary)
    }

    /// No fill until the pointer is on it.
    pub fn quiet(label: &'a str) -> Self {
        Self::new(label, Kind::Quiet)
    }

    /// Ends a session.
    pub fn end(label: &'a str) -> Self {
        Self::new(label, Kind::End)
    }

    /// For the blue field on Home, where every other fill disappears.
    pub fn white(label: &'a str) -> Self {
        Self::new(label, Kind::White)
    }

    pub fn icon(mut self, glyph: &'a str) -> Self {
        self.icon = Some(glyph);
        self
    }

    pub fn large(mut self) -> Self {
        self.large = true;
        self
    }

    pub fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }

    /// As tall as the field it stands beside.
    pub fn height(mut self, height: f32) -> Self {
        self.height = Some(height);
        self
    }

    /// Greys it out unless `enabled`, and says why under the pointer.
    pub fn enabled(mut self, enabled: bool, why_not: &'a str) -> Self {
        self.disabled = (!enabled).then_some(why_not);
        self
    }

    /// An identity that survives whatever else the view adds above it, for a
    /// button the view gives the keyboard to.
    pub fn id(mut self, id: Id) -> Self {
        self.id = Some(id);
        self
    }

    /// What a screen reader says, where the label alone is not enough.
    pub fn name(mut self, name: &'a str) -> Self {
        self.name = Some(name);
        self
    }

    /// The height, the room at either end, the corner and the type.
    fn metrics(&self) -> (f32, f32, u8, Face) {
        let (height, padding, corner, face) = if self.large {
            (LARGE_HEIGHT, 20.0, radius::LARGE, Face::StrongLarge)
        } else {
            (BUTTON_HEIGHT, 14.0, radius::CONTROL, Face::Strong)
        };
        (self.height.unwrap_or(height), padding, corner, face)
    }

    /// How wide it will be, for centring a row of them.
    pub fn measure(&self, ctx: &Context) -> f32 {
        let (_, padding, _, face) = self.metrics();
        let icon = if self.icon.is_some() { 26.0 } else { 0.0 };
        self.width.unwrap_or_else(|| {
            let label = face.line_galley(ctx, self.label, Color32::PLACEHOLDER, f32::INFINITY);
            label.size().x + icon + 2.0 * padding
        })
    }

    pub fn show(self, ui: &mut Ui, p: &Palette) -> Response {
        let ctx = ui.ctx().clone();
        let (height, padding, corner, face) = self.metrics();
        let icon_width = if self.icon.is_some() { 18.0 + 8.0 } else { 0.0 };
        let limit = self
            .width
            .map_or(f32::INFINITY, |w| w - 2.0 * padding - icon_width);
        // The colour is only known once the pointer is, so it is left open.
        let galley = face.line_galley(&ctx, self.label, Color32::PLACEHOLDER, limit);
        let content = icon_width + galley.size().x;
        let size = vec2(self.width.unwrap_or(content + 2.0 * padding), height);

        let enabled = self.disabled.is_none();
        let sense = if enabled {
            Sense::click()
        } else {
            Sense::hover()
        };
        let response = match self.id {
            Some(id) => {
                let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
                ui.interact(rect, id, sense)
            }
            None => ui.allocate_response(size, sense),
        };
        let name = self.name.unwrap_or(self.label);
        response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, enabled, name));

        let rect = response.rect;
        if ui.is_rect_visible(rect) {
            let (fill, ink) = self.colors(&ctx, p, &response, enabled);
            ui.painter().rect_filled(rect, corner, fill);
            let mut x = rect.center().x - content / 2.0;
            if let Some(glyph) = self.icon {
                icon(
                    ui.painter(),
                    pos2(x + 9.0, rect.center().y),
                    glyph,
                    18.0,
                    ink,
                );
                x += icon_width;
            }
            let at = pos2(x, rect.center().y - galley.size().y / 2.0);
            ui.painter().galley(at, galley, ink);
            let ring = if self.kind == Kind::White {
                Color32::WHITE
            } else {
                p.link
            };
            focus_ring(ui, &response, rect, corner, ring);
        }

        match self.disabled {
            Some(why) => tip(response, why),
            None => response.on_hover_cursor(CursorIcon::PointingHand),
        }
    }

    fn colors(
        &self,
        ctx: &Context,
        p: &Palette,
        response: &Response,
        enabled: bool,
    ) -> (Color32, Color32) {
        if !enabled {
            let fill = if self.kind == Kind::Quiet {
                Color32::TRANSPARENT
            } else if self.kind == Kind::White {
                Color32::from_white_alpha(46)
            } else {
                p.raised
            };
            let ink = if self.kind == Kind::White {
                p.hero_text_2
            } else {
                p.text_3
            };
            return (fill, ink);
        }
        let (rest, hover, pressed, ink, ink_hover) = match self.kind {
            Kind::Primary => (
                p.blue,
                p.blue_hover,
                p.blue_pressed,
                Color32::WHITE,
                Color32::WHITE,
            ),
            Kind::Secondary => (p.raised, p.hover, p.line, p.text, p.text),
            Kind::Quiet => (Color32::TRANSPARENT, p.raised, p.hover, p.text_2, p.text),
            Kind::End => (
                p.red,
                p.red_hover,
                p.red.gamma_multiply(0.9),
                Color32::WHITE,
                Color32::WHITE,
            ),
            Kind::White => (Color32::WHITE, WHITE_HOVER, WHITE_HOVER, ON_WHITE, ON_WHITE),
        };
        if response.is_pointer_button_down_on() {
            return (pressed, ink_hover);
        }
        let t = ctx.animate_bool_with_time(response.id, response.hovered(), motion::HOVER);
        (blend(rest, hover, t), blend(ink, ink_hover, t))
    }
}

/// Buttons side by side in the middle of what there is.
pub fn button_row<const N: usize>(
    ui: &mut Ui,
    p: &Palette,
    buttons: [Button<'_>; N],
) -> [Response; N] {
    const GAP: f32 = 8.0;
    let widths: f32 = buttons.iter().map(|b| b.measure(ui.ctx())).sum();
    let width = widths + GAP * N.saturating_sub(1) as f32;
    let height = buttons.iter().map(|b| b.metrics().0).fold(0.0, f32::max);
    let indent = ((ui.available_width() - width) / 2.0).max(0.0);
    let size = vec2(ui.available_width(), height);
    ui.allocate_ui_with_layout(size, egui::Layout::left_to_right(Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.add_space(indent);
        let mut first = true;
        buttons.map(|button| {
            if !std::mem::take(&mut first) {
                ui.add_space(GAP);
            }
            button.show(ui, p)
        })
    })
    .inner
}

/// A square button that is only an icon. `name` is both what a screen reader
/// says and the tooltip.
#[must_use = "a button does nothing until it is shown"]
pub struct IconButton<'a> {
    glyph: &'a str,
    name: &'a str,
    size: f32,
    filled: bool,
    ink: Option<Color32>,
    disabled: Option<&'a str>,
}

impl<'a> IconButton<'a> {
    pub fn new(glyph: &'a str, name: &'a str) -> Self {
        Self {
            glyph,
            name,
            size: 32.0,
            filled: false,
            ink: None,
            disabled: None,
        }
    }

    pub fn size(mut self, size: f32) -> Self {
        self.size = size;
        self
    }

    pub fn filled(mut self, ink: Color32) -> Self {
        self.filled = true;
        self.ink = Some(ink);
        self
    }

    pub fn enabled(mut self, enabled: bool, why_not: &'a str) -> Self {
        self.disabled = (!enabled).then_some(why_not);
        self
    }

    pub fn show(self, ui: &mut Ui, p: &Palette) -> Response {
        let sense = if self.disabled.is_none() {
            Sense::click()
        } else {
            Sense::hover()
        };
        let response = ui.allocate_response(Vec2::splat(self.size), sense);
        self.finish(ui, p, response)
    }

    /// The same at a place of its own, for a button that sits on a card.
    pub fn show_at(self, ui: &Ui, p: &Palette, center: Pos2, id: Id) -> Response {
        let rect = Rect::from_center_size(center, Vec2::splat(self.size));
        let response = ui.interact(rect, id, Sense::click());
        self.finish(ui, p, response)
    }

    fn finish(self, ui: &Ui, p: &Palette, response: Response) -> Response {
        let enabled = self.disabled.is_none();
        response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, enabled, self.name));
        let rect = response.rect;
        if ui.is_rect_visible(rect) {
            let t = ui.ctx().animate_bool_with_time(
                response.id,
                enabled && response.hovered(),
                motion::HOVER,
            );
            let fill = if response.is_pointer_button_down_on() {
                p.hover
            } else {
                blend(Color32::TRANSPARENT, p.raised, t)
            };
            let ink = match self.ink {
                _ if !enabled => p.text_3,
                Some(ink) => ink,
                None => blend(p.text_2, p.text, t),
            };
            ui.painter().rect_filled(rect, radius::CONTROL, fill);
            let family = if self.filled {
                Family::IconsFill
            } else {
                Family::Icons
            };
            glyph_in(ui.painter(), rect.center(), self.glyph, 18.0, ink, family);
            focus_ring(ui, &response, rect, radius::CONTROL, p.link);
        }
        let response = tip(response, self.disabled.unwrap_or(self.name));
        if enabled {
            response.on_hover_cursor(CursorIcon::PointingHand)
        } else {
            response
        }
    }
}

/// Words that do something, underlined under the pointer.
pub fn link(ui: &mut Ui, face: Face, label: &str, ink: Color32) -> Response {
    let galley = face.line_galley(ui.ctx(), label, ink, f32::INFINITY);
    let response = ui.allocate_response(galley.size(), Sense::click());
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Link, true, label));
    let rect = response.rect;
    ui.painter().galley(rect.min, galley, ink);
    if response.hovered() {
        ui.painter()
            .hline(rect.x_range(), rect.bottom() - 1.5, Stroke::new(1.0, ink));
    }
    focus_ring(ui, &response, rect, 2, ink);
    response.on_hover_cursor(CursorIcon::PointingHand)
}

/// A single line text field.
#[must_use = "a field does nothing until it is shown"]
pub struct Field<'a> {
    id: Id,
    name: &'a str,
    hint: &'a str,
    icon: Option<&'a str>,
    face: Face,
    height: f32,
    width: Option<f32>,
    password: bool,
    error: bool,
    enabled: bool,
}

impl<'a> Field<'a> {
    /// `name` is what a screen reader calls it: the visible label is usually
    /// beside the field, where only sighted people connect the two.
    pub fn new(id: Id, name: &'a str) -> Self {
        Self {
            id,
            name,
            hint: "",
            icon: None,
            face: Face::Body,
            height: 36.0,
            width: None,
            password: false,
            error: false,
            enabled: true,
        }
    }

    pub fn hint(mut self, hint: &'a str) -> Self {
        self.hint = hint;
        self
    }

    pub fn icon(mut self, glyph: &'a str) -> Self {
        self.icon = Some(glyph);
        self
    }

    pub fn face(mut self, face: Face) -> Self {
        self.face = face;
        self
    }

    pub fn height(mut self, height: f32) -> Self {
        self.height = height;
        self
    }

    pub fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }

    pub fn password(mut self) -> Self {
        self.password = true;
        self
    }

    pub fn error(mut self, error: bool) -> Self {
        self.error = error;
        self
    }

    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub fn show(self, ui: &mut Ui, p: &Palette, text: &mut String) -> TextEditOutput {
        let width = self.width.unwrap_or_else(|| ui.available_width());
        let (rect, _) = ui.allocate_exact_size(vec2(width, self.height), Sense::hover());
        let corner = if self.height > 40.0 {
            radius::LARGE
        } else {
            radius::CONTROL
        };
        let background = ui.painter().add(Shape::Noop);

        let pad = if self.height > 48.0 { 16 } else { 12 };
        let left = if self.icon.is_some() { pad + 26 } else { pad };
        let font = self.face.font(ui.ctx());
        let hint = egui::RichText::new(self.hint)
            .font(font.clone())
            .color(p.text_3);
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .id_salt(self.id)
                .max_rect(rect)
                .layout(egui::Layout::left_to_right(Align::Center)),
        );
        let mut output = TextEdit::singleline(text)
            .id(self.id)
            .font(font)
            .text_color(if self.enabled { p.text } else { p.text_3 })
            .hint_text(hint)
            .password(self.password)
            .interactive(self.enabled)
            .frame(Frame::new().inner_margin(Margin {
                left,
                right: pad,
                top: 0,
                bottom: 0,
            }))
            .margin(Margin {
                left,
                right: pad,
                top: 0,
                bottom: 0,
            })
            .vertical_align(Align::Center)
            .min_size(vec2(width, self.height))
            .desired_width(width)
            .show(&mut child);

        if self.password {
            // Undo keeps every version of the text, outlives the text itself,
            // and would give a wiped password to whoever sits down next.
            output.state.clear_undoer();
            output.state.clone().store(ui.ctx(), self.id);
        }

        ui.ctx().accesskit_node_builder(self.id, |node| {
            node.set_label(self.name.to_owned());
        });

        let focused = output.response.has_focus();
        let (fill, stroke) = if !self.enabled {
            (p.raised, Stroke::NONE)
        } else if focused {
            (p.field, Stroke::new(2.0, p.link))
        } else if self.error {
            (p.field, Stroke::new(1.0, p.bad))
        } else {
            (p.field, Stroke::new(1.0, p.edge))
        };
        ui.painter().set(
            background,
            egui::epaint::RectShape::new(rect, corner, fill, stroke, StrokeKind::Inside),
        );
        if let Some(glyph) = self.icon {
            let at = pos2(rect.left() + f32::from(pad) + 9.0, rect.center().y);
            icon(ui.painter(), at, glyph, 18.0, p.text_3);
        }
        output
    }
}

/// On or off, applied the moment it is touched.
pub fn switch(ui: &mut Ui, p: &Palette, name: &str, on: &mut bool, enabled: bool) -> Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let mut response = ui.allocate_response(vec2(40.0, 24.0), sense);
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    response.widget_info(|| WidgetInfo::selected(WidgetType::Checkbox, enabled, *on, name));
    let rect = response.rect;
    if ui.is_rect_visible(rect) {
        let t = ease(ui.ctx(), response.id, *on, motion::SWITCH);
        let dim = if enabled { 1.0 } else { 0.45 };
        let track = blend(p.edge, p.blue, t).gamma_multiply(dim);
        ui.painter().rect_filled(rect, 12.0, track);
        let x = egui::lerp(rect.left() + 12.0..=rect.right() - 12.0, t);
        ui.painter().circle_filled(
            pos2(x, rect.center().y),
            9.0,
            Color32::WHITE.gamma_multiply(dim),
        );
        focus_ring(ui, &response, rect, 12, p.link);
    }
    if enabled {
        response.on_hover_cursor(CursorIcon::PointingHand)
    } else {
        response
    }
}

/// The dot of a radio row, painted; the row it belongs to is what is clicked.
pub fn radio_dot(painter: &Painter, p: &Palette, center: Pos2, on: bool) {
    if on {
        painter.circle(center, 9.0, p.blue, Stroke::NONE);
        painter.circle_filled(center, 3.5, Color32::WHITE);
    } else {
        painter.circle_stroke(center, 8.0, Stroke::new(2.0, p.edge));
    }
}

/// A few choices side by side, one of them in force.
pub fn segmented<T: PartialEq + Copy>(
    ui: &mut Ui,
    p: &Palette,
    value: &mut T,
    choices: &[(T, &str)],
) -> bool {
    let mut changed = false;
    let ctx = ui.ctx().clone();
    let width: f32 = choices
        .iter()
        .map(|(_, label)| segment_width(&ctx, label))
        .sum();
    let (rect, _) = ui.allocate_exact_size(vec2(width + 6.0, 36.0), Sense::hover());
    ui.painter().rect_filled(rect, 9.0, p.raised);
    let mut x = rect.left() + 3.0;
    for (choice, label) in choices {
        let w = segment_width(&ctx, label);
        let segment = Rect::from_min_size(pos2(x, rect.top() + 3.0), vec2(w, 30.0));
        x += w;
        let response = ui.interact(segment, ui.id().with(("segment", *label)), Sense::click());
        if response.clicked() && *value != *choice {
            *value = *choice;
            changed = true;
        }
        let on = *value == *choice;
        response.widget_info(|| WidgetInfo::selected(WidgetType::RadioButton, true, on, *label));
        let (fill, ink) = if on {
            (p.blue, Color32::WHITE)
        } else if response.hovered() {
            (p.hover, p.text)
        } else {
            (Color32::TRANSPARENT, p.text_2)
        };
        ui.painter().rect_filled(segment, 7.0, fill);
        let galley = Face::Strong.line_galley(&ctx, label, ink, w);
        let at = segment.center() - galley.size() / 2.0;
        ui.painter().galley(at, galley, ink);
        focus_ring(ui, &response, segment, 7, p.link);
        response.on_hover_cursor(CursorIcon::PointingHand);
    }
    changed
}

fn segment_width(ctx: &Context, label: &str) -> f32 {
    let galley = Face::Strong.line_galley(ctx, label, Color32::PLACEHOLDER, f32::INFINITY);
    (galley.size().x + 28.0).round()
}

/// The frame of a menu.
pub fn menu_frame(p: &Palette) -> Frame {
    Frame::new()
        .fill(p.raised)
        .corner_radius(radius::CARD)
        .shadow(p.float())
        .inner_margin(Margin::same(6))
}

pub const MENU_WIDTH: f32 = 280.0;

/// One row of a menu.
#[must_use = "a menu row does nothing until it is shown"]
pub struct MenuRow<'a> {
    label: &'a str,
    name: Option<&'a str>,
    icon: Option<&'a str>,
    shortcut: &'a str,
    ticked: bool,
    tick_column: bool,
    disabled: Option<&'a str>,
}

impl<'a> MenuRow<'a> {
    pub fn new(label: &'a str) -> Self {
        Self {
            label,
            name: None,
            icon: None,
            shortcut: "",
            ticked: false,
            tick_column: false,
            disabled: None,
        }
    }

    pub fn icon(mut self, glyph: &'a str) -> Self {
        self.icon = Some(glyph);
        self
    }

    /// What a screen reader says, where the label alone is not enough.
    pub fn name(mut self, name: &'a str) -> Self {
        self.name = Some(name);
        self
    }

    pub fn shortcut(mut self, shortcut: &'a str) -> Self {
        self.shortcut = shortcut;
        self
    }

    /// Room for a tick, and the tick when this row is what is in force.
    pub fn ticked(mut self, on: bool) -> Self {
        self.tick_column = true;
        self.ticked = on;
        self
    }

    /// The reason is printed under the label: a menu row that cannot be used
    /// has no other place to say why.
    pub fn enabled(mut self, enabled: bool, why_not: &'a str) -> Self {
        self.disabled = (!enabled).then_some(why_not);
        self
    }

    pub fn show(self, ui: &mut Ui, p: &Palette) -> Response {
        let ctx = ui.ctx().clone();
        let width = ui.available_width();
        let enabled = self.disabled.is_none();
        let lead = if self.icon.is_some() || self.tick_column {
            28.0
        } else {
            0.0
        };
        let ink = if enabled { p.text } else { p.text_3 };
        let shortcut = Face::Small.line_galley(&ctx, self.shortcut, p.text_2, f32::INFINITY);
        let room = width - 20.0 - lead - shortcut.size().x - 8.0;
        let label = Face::Body.line_galley(&ctx, self.label, ink, room);
        let why = self
            .disabled
            .filter(|why| !why.is_empty())
            .map(|why| Face::Small.wrapped_galley(&ctx, why, p.text_2, width - 20.0 - lead));
        let extra = why.as_ref().map_or(0.0, |g| g.size().y + 6.0);

        let sense = if enabled {
            Sense::click()
        } else {
            Sense::hover()
        };
        let response = ui.allocate_response(vec2(width, 36.0 + extra), sense);
        let name = self.name.unwrap_or(self.label);
        response.widget_info(|| {
            if self.tick_column {
                WidgetInfo::selected(WidgetType::Button, enabled, self.ticked, name)
            } else {
                WidgetInfo::labeled(WidgetType::Button, enabled, name)
            }
        });
        let rect = response.rect;
        if enabled && (response.hovered() || response.has_focus()) {
            ui.painter().rect_filled(rect, radius::CONTROL, p.hover);
        }
        let middle = rect.top() + 18.0;
        let left = rect.left() + 10.0;
        if self.ticked {
            icon(
                ui.painter(),
                pos2(left + 9.0, middle),
                egui_phosphor::regular::CHECK,
                16.0,
                p.link,
            );
        } else if let Some(glyph) = self.icon {
            icon(ui.painter(), pos2(left + 9.0, middle), glyph, 18.0, ink);
        }
        ui.painter()
            .galley(pos2(left + lead, middle - label.size().y / 2.0), label, ink);
        let right = rect.right() - 10.0 - shortcut.size().x;
        ui.painter().galley(
            pos2(right, middle - shortcut.size().y / 2.0),
            shortcut,
            p.text_2,
        );
        if let Some(why) = why {
            ui.painter()
                .galley(pos2(left + lead, rect.top() + 32.0), why, p.text_2);
        }
        focus_ring(ui, &response, rect.shrink(2.0), 6, p.link);
        if enabled {
            response.on_hover_cursor(CursorIcon::PointingHand)
        } else {
            response
        }
    }
}

/// The line between two groups of a menu.
pub fn menu_divider(ui: &mut Ui, p: &Palette) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 9.0), Sense::hover());
    ui.painter().hline(
        rect.x_range().shrink(10.0),
        rect.center().y,
        Stroke::new(1.0, p.hover),
    );
}

/// Something the reader should weigh before they go on.
pub fn note(ui: &mut Ui, p: &Palette, add: impl FnOnce(&mut Ui)) {
    Frame::new()
        .fill(p.warn_bg)
        .corner_radius(radius::LARGE)
        .inner_margin(Margin::symmetric(16, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                inline_icon(ui, egui_phosphor::regular::WARNING, 18.0, p.warn, false);
                ui.vertical(add);
            });
        });
}

/// A label in one of the faces, wrapped where the parent ends.
pub fn text(ui: &mut Ui, face: Face, color: Color32, text: impl Into<String>) -> Response {
    let text = face.rich(ui.ctx(), text, color);
    ui.add(egui::Label::new(text).wrap().selectable(false))
}

/// The same on one line, cut with an ellipsis and whole under the pointer.
pub fn text_line(ui: &mut Ui, face: Face, color: Color32, text: impl Into<String>) -> Response {
    let text = face.rich(ui.ctx(), text, color);
    ui.add(egui::Label::new(text).truncate().selectable(false))
}

/// Text somebody may want to copy out.
pub fn text_selectable(
    ui: &mut Ui,
    face: Face,
    color: Color32,
    text: impl Into<String>,
) -> Response {
    let text = face.rich(ui.ctx(), text, color);
    ui.add(egui::Label::new(text).wrap().selectable(true))
}
