//! The Remu visual language, as egui styling.
//!
//! The palette is defined once here and referenced by name everywhere else: a
//! view that hardcodes a `Color32` is a bug, because it will not follow the
//! theme. Type goes through [`Face`] for the same reason: a size, a weight and
//! a line height belong together, and picking them one by one in a view is how
//! two screens stop looking like one app.

use egui::text::{LayoutJob, TextFormat, TextWrapping};
use egui::{
    Align, Color32, Context, CornerRadius, FontId, Galley, RichText, Shadow, Stroke, TextStyle,
    Visuals,
};
use remu_proto::PeerId;
use std::sync::Arc;

use crate::fonts::{self, Family};

/// One palette, resolved for the active theme.
///
/// Both themes define every token, so a view never needs to branch on which is
/// active: it asks the palette for `surface` and gets the right surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    /// Window content.
    pub bg: Color32,
    /// The navigation rail.
    pub rail: Color32,
    /// Cards, groups, dialogs, the connect pane.
    pub surface: Color32,
    /// Secondary buttons, menus, toasts.
    pub raised: Color32,
    /// A hovered secondary button. Never put [`Palette::text_3`] on it.
    pub hover: Color32,
    /// Text inputs.
    pub field: Color32,
    /// Dividers, and a pressed secondary button.
    pub line: Color32,
    /// The outline of a control: inputs, radios, a switch that is off.
    pub edge: Color32,

    pub text: Color32,
    pub text_2: Color32,
    /// Hints, placeholders and disabled labels.
    pub text_3: Color32,

    /// Behind white text: the primary button, a switch that is on, progress.
    pub blue: Color32,
    pub blue_hover: Color32,
    pub blue_pressed: Color32,
    /// Blue as ink: links, the selected icon, the focus ring.
    pub link: Color32,
    /// Behind the selected row or the tool in use.
    pub soft: Color32,

    /// The blue field on Home, and what sits on it.
    pub hero: Color32,
    pub hero_text_2: Color32,
    /// The outlined screen on `hero`. A graphic, never text.
    pub hero_line: Color32,

    pub ok: Color32,
    pub warn: Color32,
    pub warn_bg: Color32,
    pub bad: Color32,
    /// Behind white text on the button that ends a session.
    pub red: Color32,
    pub red_hover: Color32,

    /// Over everything behind a dialog.
    pub scrim: Color32,
    /// Behind the remote picture, near black in both themes so the bars read
    /// as absence of picture rather than as a grey panel.
    pub stage: Color32,
}

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

impl Palette {
    pub const DARK: Self = Self {
        bg: rgb(0x14161b),
        rail: rgb(0x0e1014),
        surface: rgb(0x1b1e25),
        raised: rgb(0x252932),
        hover: rgb(0x2e333e),
        field: rgb(0x101217),
        line: rgb(0x2d323d),
        edge: rgb(0x6c7587),
        text: rgb(0xf2f4f8),
        text_2: rgb(0xb6bdca),
        text_3: rgb(0x8f98a8),
        blue: rgb(0x1f66e5),
        blue_hover: rgb(0x2a70ee),
        blue_pressed: rgb(0x1857c9),
        link: rgb(0x7aabff),
        soft: rgb(0x1a2b4d),
        hero: rgb(0x1a58cb),
        hero_text_2: rgb(0xdce8ff),
        hero_line: rgb(0xa9c7ff),
        ok: rgb(0x4cc98a),
        warn: rgb(0xf0b84a),
        warn_bg: rgb(0x33291a),
        bad: rgb(0xff7b76),
        red: rgb(0xc93434),
        red_hover: rgb(0xd23b3b),
        // rgba(6, 9, 16, .62), premultiplied.
        scrim: Color32::from_rgba_premultiplied(4, 6, 10, 158),
        stage: rgb(0x07090d),
    };

    pub const LIGHT: Self = Self {
        bg: rgb(0xf4f6fa),
        rail: rgb(0xe6ebf4),
        surface: rgb(0xffffff),
        raised: rgb(0xedf1f7),
        hover: rgb(0xe2e8f2),
        field: rgb(0xffffff),
        line: rgb(0xd5dce8),
        edge: rgb(0x78839a),
        text: rgb(0x121722),
        text_2: rgb(0x434d5f),
        text_3: rgb(0x586275),
        link: rgb(0x1a57cc),
        soft: rgb(0xdfe9fd),
        hero: rgb(0x1f66e5),
        hero_text_2: rgb(0xeef4ff),
        ok: rgb(0x0f7a45),
        warn: rgb(0x8a5700),
        warn_bg: rgb(0xfdf1d8),
        bad: rgb(0xb92626),
        ..Self::DARK
    };

    pub fn for_theme(theme: remu_proto::Theme, system_is_dark: bool) -> Self {
        match theme {
            remu_proto::Theme::Dark => Self::DARK,
            remu_proto::Theme::Light => Self::LIGHT,
            remu_proto::Theme::System => {
                if system_is_dark {
                    Self::DARK
                } else {
                    Self::LIGHT
                }
            }
        }
    }

    pub fn is_dark(&self) -> bool {
        // Comparing against the known dark base is exact and cheap; there are
        // only ever two palettes.
        self.bg == Self::DARK.bg
    }

    /// Under something that floats: a dialog, a toast, a menu, the toolbar.
    pub fn float(&self) -> Shadow {
        Shadow {
            offset: [0, 14],
            blur: 36,
            spread: 0,
            color: if self.is_dark() {
                Color32::from_black_alpha(128)
            } else {
                Color32::from_rgba_unmultiplied(0x18, 0x26, 0x46, 51)
            },
        }
    }

    /// Under a card the pointer has picked up.
    pub fn lift(&self) -> Shadow {
        Shadow {
            offset: [0, 6],
            blur: 16,
            spread: 0,
            color: if self.is_dark() {
                Color32::from_black_alpha(90)
            } else {
                Color32::from_rgba_unmultiplied(0x18, 0x26, 0x46, 33)
            },
        }
    }
}

/// The colours a desk's small screen can have. All carry white initials, in
/// both themes.
pub const TINTS: [Color32; 6] = [
    rgb(0x1f66e5),
    rgb(0x0f766e),
    rgb(0x6d4bd1),
    rgb(0xb0307e),
    rgb(0x9a5b06),
    rgb(0x4b5a70),
];

/// The colour a desk always has, so it is recognised before its name is read.
pub fn tint(id: PeerId) -> Color32 {
    TINTS[id.get() as usize % TINTS.len()]
}

/// Spacing scale, in points.
pub mod space {
    pub const XS: f32 = 4.0;
    pub const SM: f32 = 8.0;
    pub const MD: f32 = 12.0;
    pub const LG: f32 = 20.0;
    pub const XL: f32 = 28.0;
    /// Around a page, and what a narrow window has room for.
    pub const PAGE: f32 = 36.0;
    pub const PAGE_NARROW: f32 = 24.0;
}

pub mod radius {
    pub const CONTROL: u8 = 8;
    pub const LARGE: u8 = 10;
    pub const CARD: u8 = 12;
    pub const SM: u8 = 8;
    pub const MD: u8 = 12;
    pub const PILL: u8 = 255;
    pub const TOOLBAR: u8 = 16;
    pub const DIALOG: u8 = 18;
}

/// Sizes and tones the screens that keep their earlier layout still use.
pub mod text {
    pub const MONO_LARGE: f32 = 34.0;
    pub const MONO_BODY: f32 = 13.0;
    pub const SECTION: f32 = 12.5;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusTone {
    Good,
    Working,
    Warn,
    Bad,
    Idle,
}

pub fn status_color(palette: &Palette, status: StatusTone) -> Color32 {
    match status {
        StatusTone::Good => palette.ok,
        StatusTone::Working => palette.blue,
        StatusTone::Warn => palette.warn,
        StatusTone::Bad => palette.bad,
        StatusTone::Idle => palette.text_3,
    }
}

/// Seconds. Nothing here loops; the one thing that does is the calling
/// indicator.
pub mod motion {
    pub const HOVER: f32 = 0.12;
    pub const SWITCH: f32 = 0.14;
    pub const LIFT: f32 = 0.16;
    pub const DIALOG: f32 = 0.16;
    pub const TOOLBAR: f32 = 0.20;
    /// The solid screen moving over the outlined one.
    pub const SCREEN: f32 = 0.26;
}

/// How far along something that is on or off has moved, eased for movement.
pub fn ease(ctx: &Context, id: egui::Id, on: bool, seconds: f32) -> f32 {
    ctx.animate_bool_with_time_and_easing(id, on, seconds, egui::emath::easing::exponential_out)
}

/// One row of the type table: a family, a size, a line height and a spacing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Face {
    /// This desk's own ID, read out over the phone.
    Id,
    /// The same where the window is too narrow for it.
    IdNarrow,
    Title,
    /// An ID as a title, in the incoming prompt.
    TitleMono,
    /// The connect field.
    IdEntry,
    Heading,
    Body,
    /// Buttons and names.
    Strong,
    /// A button that is the point of its screen.
    StrongLarge,
    Mono,
    Small,
    SmallStrong,
    /// IDs on cards.
    SmallMono,
    /// Under an icon, in the rail and the toolbar.
    Label,
}

impl Face {
    fn spec(self) -> (Family, f32, f32, f32) {
        match self {
            Face::Id => (Family::MonoMedium, 52.0, 60.0, -1.0),
            Face::IdNarrow => (Family::MonoMedium, 42.0, 50.0, -1.0),
            Face::Title => (Family::Display, 22.0, 28.0, -0.2),
            Face::TitleMono => (Family::MonoMedium, 22.0, 28.0, -0.4),
            Face::IdEntry => (Family::Mono, 24.0, 32.0, 0.5),
            Face::Heading => (Family::Semibold, 16.0, 22.0, 0.0),
            Face::Body => (Family::Text, 14.0, 20.0, 0.0),
            Face::Strong => (Family::Semibold, 14.0, 20.0, 0.0),
            Face::StrongLarge => (Family::Semibold, 15.0, 20.0, 0.0),
            Face::Mono => (Family::Mono, 14.0, 20.0, 0.0),
            Face::Small => (Family::Text, 12.5, 18.0, 0.0),
            Face::SmallStrong => (Family::Semibold, 12.5, 18.0, 0.0),
            Face::SmallMono => (Family::Mono, 12.5, 18.0, 0.0),
            Face::Label => (Family::Text, 11.5, 14.0, 0.0),
        }
    }

    pub fn font(self, ctx: &Context) -> FontId {
        let (family, size, ..) = self.spec();
        FontId::new(size, fonts::family(ctx, family))
    }

    pub fn line(self) -> f32 {
        self.spec().2
    }

    pub fn format(self, ctx: &Context, color: Color32) -> TextFormat {
        let (_, _, line, spacing) = self.spec();
        TextFormat {
            font_id: self.font(ctx),
            extra_letter_spacing: spacing,
            line_height: Some(line),
            color,
            valign: Align::Center,
            ..TextFormat::default()
        }
    }

    pub fn rich(self, ctx: &Context, text: impl Into<String>, color: Color32) -> RichText {
        let (_, _, line, spacing) = self.spec();
        RichText::new(text)
            .font(self.font(ctx))
            .line_height(Some(line))
            .extra_letter_spacing(spacing)
            .color(color)
    }

    /// One line, cut with an ellipsis where `max_width` ends.
    pub fn line_galley(
        self,
        ctx: &Context,
        text: &str,
        color: Color32,
        max_width: f32,
    ) -> Arc<Galley> {
        let mut job = LayoutJob::single_section(text.to_owned(), self.format(ctx, color));
        job.wrap = TextWrapping {
            max_width: max_width.max(0.0),
            max_rows: 1,
            break_anywhere: true,
            ..TextWrapping::default()
        };
        ctx.fonts_mut(|f| f.layout_job(job))
    }

    /// As many lines as `max_width` makes of it.
    pub fn wrapped_galley(
        self,
        ctx: &Context,
        text: &str,
        color: Color32,
        max_width: f32,
    ) -> Arc<Galley> {
        let mut job = LayoutJob::single_section(text.to_owned(), self.format(ctx, color));
        job.wrap.max_width = max_width.max(0.0);
        ctx.fonts_mut(|f| f.layout_job(job))
    }
}

/// Applies the palette to an egui context.
///
/// egui 0.35 keeps a separate `Style` per theme and picks between them, so the
/// style is registered against the matching theme *and* the preference is
/// pinned. We resolve "system" ourselves in [`Palette::for_theme`] rather than
/// letting egui do it, so that one concrete palette drives both egui and our
/// own custom-painted widgets; otherwise the two can disagree mid-frame.
pub fn apply(ctx: &Context, palette: Palette) {
    let egui_theme = if palette.is_dark() {
        egui::Theme::Dark
    } else {
        egui::Theme::Light
    };
    ctx.set_theme(egui_theme);

    let mut style = (*ctx.style_of(egui_theme)).clone();
    restyle(&mut style, &palette);
    ctx.set_style_of(egui_theme, style);
}

/// The style for a part of the window that keeps a palette of its own: the
/// session, which is dark whatever the theme.
pub fn restyle(style: &mut egui::Style, palette: &Palette) {
    use egui::FontFamily::{Monospace, Proportional};
    style.text_styles = [
        (TextStyle::Heading, FontId::new(16.0, Proportional)),
        (TextStyle::Body, FontId::new(14.0, Proportional)),
        (TextStyle::Button, FontId::new(14.0, Proportional)),
        (TextStyle::Small, FontId::new(12.5, Proportional)),
        (TextStyle::Monospace, FontId::new(14.0, Monospace)),
    ]
    .into();

    let mut visuals = if palette.is_dark() {
        Visuals::dark()
    } else {
        Visuals::light()
    };

    visuals.override_text_color = Some(palette.text);
    visuals.weak_text_color = Some(palette.text_3);
    visuals.panel_fill = palette.bg;
    // Menus and tooltips; the dialogs bring their own frame.
    visuals.window_fill = palette.raised;
    visuals.extreme_bg_color = palette.field;
    visuals.faint_bg_color = palette.raised;
    visuals.hyperlink_color = palette.link;
    visuals.warn_fg_color = palette.warn;
    visuals.error_fg_color = palette.bad;
    visuals.selection.bg_fill = palette.blue;
    visuals.selection.stroke = Stroke::new(1.0, Color32::WHITE);
    visuals.text_cursor.stroke = Stroke::new(2.0, palette.link);

    let r = CornerRadius::same(radius::CONTROL);
    let paint = |w: &mut egui::style::WidgetVisuals, fill, ink| {
        w.bg_fill = fill;
        w.weak_bg_fill = fill;
        w.bg_stroke = Stroke::NONE;
        w.fg_stroke = Stroke::new(1.0, ink);
        w.corner_radius = r;
        w.expansion = 0.0;
    };
    paint(
        &mut visuals.widgets.noninteractive,
        palette.surface,
        palette.text_2,
    );
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, palette.line);
    paint(&mut visuals.widgets.inactive, palette.raised, palette.text);
    paint(&mut visuals.widgets.hovered, palette.hover, palette.text);
    paint(&mut visuals.widgets.active, palette.line, palette.text);
    paint(&mut visuals.widgets.open, palette.hover, palette.text);

    visuals.window_corner_radius = CornerRadius::same(radius::CARD);
    visuals.menu_corner_radius = CornerRadius::same(radius::CARD);
    visuals.window_stroke = Stroke::NONE;
    visuals.popup_shadow = palette.float();
    visuals.window_shadow = palette.float();

    style.visuals = visuals;
    // Wrap by default. egui's default is to let a long label grow its parent,
    // which pushes whatever is beside it off the edge of the window.
    style.wrap_mode = Some(egui::TextWrapMode::Wrap);
    style.spacing.item_spacing = egui::vec2(space::SM, space::SM);
    style.spacing.button_padding = egui::vec2(14.0, 8.0);
    style.spacing.menu_margin = egui::Margin::same(6);
    style.spacing.scroll = egui::style::ScrollStyle {
        bar_width: 9.0,
        ..egui::style::ScrollStyle::floating()
    };
    style.interaction.tooltip_delay = 0.4;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_palettes_identify_their_own_mode() {
        assert!(Palette::DARK.is_dark());
        assert!(!Palette::LIGHT.is_dark());
    }

    #[test]
    fn system_theme_follows_the_os_preference() {
        assert_eq!(
            Palette::for_theme(remu_proto::Theme::System, true),
            Palette::DARK
        );
        assert_eq!(
            Palette::for_theme(remu_proto::Theme::System, false),
            Palette::LIGHT
        );
    }

    #[test]
    fn explicit_theme_ignores_the_os_preference() {
        assert_eq!(
            Palette::for_theme(remu_proto::Theme::Dark, false),
            Palette::DARK
        );
        assert_eq!(
            Palette::for_theme(remu_proto::Theme::Light, true),
            Palette::LIGHT
        );
    }

    #[test]
    fn text_is_legible_wherever_it_is_put_in_both_themes() {
        for (theme, p) in [("dark", Palette::DARK), ("light", Palette::LIGHT)] {
            let grounds = [
                ("bg", p.bg),
                ("surface", p.surface),
                ("raised", p.raised),
                ("field", p.field),
                ("rail", p.rail),
            ];
            for (ink, color) in [
                ("text", p.text),
                ("text_2", p.text_2),
                ("text_3", p.text_3),
                ("link", p.link),
                ("ok", p.ok),
                ("warn", p.warn),
                ("bad", p.bad),
            ] {
                for (ground, fill) in grounds {
                    let c = contrast(color, fill);
                    assert!(c >= 4.5, "{theme}: {ink} on {ground} is {c:.2}");
                }
            }
            for (ground, fill) in grounds.into_iter().take(4) {
                let c = contrast(p.edge, fill);
                assert!(c >= 3.0, "{theme}: edge on {ground} is {c:.2}");
            }
            assert!(
                contrast(p.text_2, p.hover) >= 4.5,
                "{theme}: text_2 on hover"
            );
            assert!(
                contrast(p.text, p.warn_bg) >= 4.5,
                "{theme}: the warning note"
            );
            assert!(contrast(p.hero_text_2, p.hero) >= 4.5, "{theme}: hero text");
            assert!(
                contrast(p.hero_line, p.hero) >= 3.0,
                "{theme}: hero outline"
            );
        }
    }

    #[test]
    fn white_is_legible_on_every_fill_that_carries_it() {
        let p = Palette::DARK;
        let fills = [p.blue, p.blue_hover, p.blue_pressed, p.red, p.red_hover];
        for fill in fills.into_iter().chain(TINTS) {
            let c = contrast(Color32::WHITE, fill);
            assert!(c >= 4.5, "white on {fill:?} is {c:.2}");
        }
    }

    #[test]
    fn a_desk_keeps_its_colour() {
        let id = PeerId::new(987_654_321).unwrap();
        assert_eq!(tint(id), tint(id));
        assert!(TINTS.contains(&tint(id)));
    }

    fn contrast(a: Color32, b: Color32) -> f32 {
        let (la, lb) = (luminance(a), luminance(b));
        let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    fn luminance(c: Color32) -> f32 {
        fn channel(v: u8) -> f32 {
            let v = v as f32 / 255.0;
            if v <= 0.03928 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * channel(c.r()) + 0.7152 * channel(c.g()) + 0.0722 * channel(c.b())
    }
}
