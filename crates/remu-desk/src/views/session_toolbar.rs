//! What hangs from the top edge while another desk is being controlled: a
//! small handle that is always there, and the toolbar it brings down.
//!
//! Both live in one [`egui::Area`] over the picture. That is what keeps a
//! click on them from reaching the remote desk as well: the stage only owns
//! the pointer where no other layer covers it.

use std::time::Duration;

use egui::{
    pos2, vec2, Color32, CornerRadius, CursorIcon, Galley, Id, Order, Pos2, Rect, Response, Sense,
    Stroke, StrokeKind, Ui, UiBuilder, Vec2, WidgetInfo, WidgetType,
};
use egui_phosphor::regular as icons;
use remu_proto::InputEvent;
use std::sync::Arc;

use crate::arrangement::{self, Drawing};
use crate::controls::{
    focus_ring, icon, icon_fill, menu_divider, menu_frame, text, tip, Button, MenuRow, MENU_WIDTH,
};
use crate::hold::Hold;
use crate::screens;
use crate::special_keys;
use crate::stage_view::ViewMode;
use crate::state::{input_blocked_text, Action, AppState, SessionUi, SidePanel};
use crate::theme::{ease, motion, radius, Face, Palette};
use crate::views::session::{can_send_files, end_session};
use crate::views::session_displays::{self as displays, display_count, has_choice};
use crate::views::session_sound;
use crate::widgets;

/// Below this there is no room for a word under every icon.
const ROOMY: f32 = 960.0;
const PADDING: f32 = 8.0;
const HANDLE_HEIGHT: f32 = 24.0;
const DIVIDER: f32 = 13.0;
/// Around the words that hang from the toolbar.
const LINE: Vec2 = vec2(28.0, 12.0);
/// A round trip above this is why the other desk feels slow.
const SLOW_MS: u32 = 150;

/// How long the toolbar is there when the first picture comes, so that it is
/// known to exist.
const FIRST: f64 = 3.0;
/// How long it stays once the pointer has left it.
const LINGER: f64 = 0.6;
/// How long the pointer rests at the top before the toolbar comes. The other
/// desk has menus of its own up there, and passing over them must not bring
/// it out.
const DWELL: f64 = 0.12;
const EDGE: f32 = 6.0;
/// How long a pointer that went out over the top still counts as being there.
const OVER_THE_TOP: f64 = 3.0;
/// How far the close, minimise and zoom buttons reach into a macOS window
/// from its left edge, with room to miss them.
const LIGHTS: f32 = 84.0;

/// When the toolbar is down.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Reveal {
    until: f64,
    resting_since: Option<f64>,
    seen_picture: bool,
    /// Where the pointer was seen last, and when.
    last: Option<(Pos2, f64)>,
    /// Where it was drawn last.
    bar: Rect,
    handle: Rect,
    /// Where the line under the toolbar is while that is down, if it has one.
    line: Rect,
    /// The keyboard was on one of its buttons in the last frame.
    pub focused: bool,
    /// Or on something in the panel beside the picture.
    pub panel_focused: bool,
    /// The shortcut was pressed: give it the keyboard.
    pub grab: bool,
}

/// What a frame knows that the toolbar's coming and going depends on.
#[derive(Debug, Clone, Copy)]
struct Moment {
    now: f64,
    pointer: Option<Pos2>,
    /// A mouse button is down, and where that began.
    pressed: Option<Pos2>,
    /// Pinned, or in use: a menu of it is open, or it has the keyboard.
    held: bool,
    picture: bool,
    /// The window fills the screen.
    full: bool,
}

impl Reveal {
    fn new() -> Self {
        Self {
            until: 0.0,
            resting_since: None,
            seen_picture: false,
            last: None,
            bar: Rect::NOTHING,
            handle: Rect::NOTHING,
            line: Rect::NOTHING,
            focused: false,
            panel_focused: false,
            grab: false,
        }
    }

    fn id(session: &SessionUi) -> Id {
        Id::new(("remu-toolbar", session.remote, session.opened_at))
    }

    pub fn load(ctx: &egui::Context, session: &SessionUi) -> Self {
        ctx.data(|d| d.get_temp(Self::id(session)))
            .unwrap_or_else(Self::new)
    }

    pub fn store(self, ctx: &egui::Context, session: &SessionUi) {
        ctx.data_mut(|d| d.insert_temp(Self::id(session), self));
    }

    /// Whether the toolbar is down this frame.
    fn step(&mut self, window: Rect, m: Moment) -> bool {
        let top = window.top();
        let pointer = if m.full {
            self.kept_over_the_top(window, m)
        } else {
            m.pointer
        };
        if m.picture && !self.seen_picture {
            self.seen_picture = true;
            self.until = m.now + FIRST;
        }
        let shown = m.now < self.until;
        let on_bar = |at: Pos2| self.bar.expand(PADDING).contains(at);
        let stays = match (pointer, m.pressed) {
            // A drag on the other desk may cross the toolbar on its way.
            (_, Some(from)) => on_bar(from),
            (Some(at), None) => on_bar(at),
            (None, None) => false,
        };
        if m.held || shown && stays {
            self.until = self.until.max(m.now + LINGER);
        }
        // With the whole screen for the picture the edge is all there is to
        // aim for, so any part of it will do. In a window only the part under
        // the toolbar does: the rest is on the way to other windows.
        let summons = |at: Pos2| {
            self.handle.contains(at)
                || at.y <= top + EDGE && (m.full || self.bar.x_range().contains(at.x))
        };
        if m.pressed.is_none() && pointer.is_some_and(summons) {
            let since = *self.resting_since.get_or_insert(m.now);
            if m.now - since >= DWELL {
                self.until = self.until.max(m.now + LINGER);
            }
        } else {
            self.resting_since = None;
        }
        m.now < self.until
    }

    /// How far down `area` something in its top right corner has to start to
    /// be clear of the toolbar and of the line under it, whether or not they
    /// are down: a notice must not jump out of the way of a pointer on its way
    /// to it.
    pub fn clear_of(&self, area: Rect) -> f32 {
        const CORNER: f32 = 364.0;
        /// What is said while somebody is at the other desk comes and goes by
        /// the second, so there is always room for it: half of the most it
        /// takes.
        const PASSING: f32 = 125.0;
        let least = area.top() + 16.0;
        if !self.bar.is_finite() {
            return least;
        }
        let corner = area.right() - CORNER;
        let line = self.line.right().max(self.bar.center().x + PASSING);
        if line > corner {
            let tall = self.line.height().max(Face::Small.line() + LINE.y);
            least.max(self.bar.bottom() + tall + 12.0)
        } else if self.bar.right() > corner {
            least.max(self.bar.bottom() + 12.0)
        } else {
            least
        }
    }

    /// The pointer, or the top edge if it has just gone out over that. Beside
    /// a Mac's camera there is screen the window does not reach, and a pointer
    /// thrown at the top ends up there instead of on the edge.
    fn kept_over_the_top(&mut self, window: Rect, m: Moment) -> Option<Pos2> {
        if let Some(at) = m.pointer {
            self.last = Some((at, m.now));
            return Some(at);
        }
        let (last, seen) = self.last?;
        let above = last.y - window.top();
        let beside = (last.x - window.left()).min(window.right() - last.x);
        let went_up = above <= beside && above < window.height() / 4.0;
        (went_up && m.now - seen < OVER_THE_TOP).then(|| pos2(last.x, window.top()))
    }
}

/// How much is left out for a window this narrow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Squeeze {
    None,
    /// Icons without words.
    Icons,
    /// And no name beside the desk's screen.
    Nameless,
    /// And one menu in place of the displays.
    OneDisplayButton,
}

/// Draws the handle and the toolbar over `stage`.
pub(super) fn show(
    ui: &Ui,
    state: &AppState,
    session: &SessionUi,
    window: Rect,
    stage: Rect,
    reveal: &mut Reveal,
    out: &mut Vec<Action>,
) {
    let p = &Palette::DARK;
    let ctx = ui.ctx();
    let bar = Bar::fit(ctx, p, state, session, stage.width());
    // Snapped, or every glyph on it is blurred over two pixels.
    let left = (stage.center().x - bar.width / 2.0).round();
    let mac = state.platform == "macos";
    let top = match (mac, state.fullscreen) {
        // macOS slides its menu bar over the window for a pointer at the top.
        (true, true) => 44.0,
        // Below the window's own buttons where it would lie under them.
        (true, false) if left < window.left() + LIGHTS => 32.0,
        _ => 0.0,
    };
    let size = vec2(bar.width, bar.height());

    let menu = egui::Popup::is_any_open(ctx);
    let moment = ctx.input(|i| Moment {
        now: i.time,
        pointer: i.pointer.hover_pos(),
        pressed: i
            .pointer
            .any_down()
            .then(|| i.pointer.press_origin().unwrap_or_default()),
        held: session.pinned || menu || reveal.focused || reveal.grab,
        picture: session.frame.is_some(),
        full: state.fullscreen,
    });
    reveal.bar = Rect::from_min_size(pos2(left, window.top() + top), size);
    let down = reveal.step(window, moment);
    if state.fullscreen && down && !moment.held && moment.pointer.is_none() {
        // Nothing else says when the time over the top is up.
        ctx.request_repaint_after(Duration::from_millis(200));
    }
    if reveal.resting_since.is_some() && !down {
        ctx.request_repaint_after(Duration::from_secs_f64(DWELL));
    } else if down && !moment.held {
        let left = (reveal.until - moment.now).max(0.0);
        ctx.request_repaint_after(Duration::from_secs_f64(left));
    }

    let id = Reveal::id(session);
    let t = ease(ctx, id.with("down"), down, motion::TOOLBAR);
    let away = (1.0 - t) * (top + size.y + PADDING);
    let up = vec2(0.0, -away);
    let bar_rect = reveal.bar.translate(up);
    let reason = reason(ctx, p, session, reveal.bar);
    reveal.line = reason.as_ref().map_or(Rect::NOTHING, |(_, rect)| *rect);

    // Where both are there at once, the line under the toolbar says it better.
    let said = t > 0.0 && reason.is_some();
    let label = Handle::new(ctx, p, session, stage.width() - 200.0, said);
    let handle = Rect::from_min_size(
        pos2((stage.center().x - label.width / 2.0).round(), window.top()),
        vec2(label.width, HANDLE_HEIGHT),
    );
    // Filling the screen, the picture has all of it, unless there is something
    // to say that would otherwise be missed.
    let handle_shows = if state.fullscreen {
        t < 1.0 && label.says_something()
    } else {
        t < 1.0 || top > 0.0
    };
    reveal.handle = if handle_shows { handle } else { Rect::NOTHING };
    let covers = match (handle_shows, t > 0.0) {
        (true, true) => handle.union(bar_rect.intersect(window)),
        (true, false) => handle,
        (false, true) => bar_rect,
        (false, false) => {
            reveal.focused = false;
            reveal.grab = false;
            how_to_leave(ctx, p, state, window, true);
            return;
        }
    };
    how_to_leave(ctx, p, state, window, false);

    egui::Area::new(id)
        .order(Order::Foreground)
        .fixed_pos(covers.min)
        .constrain(false)
        .show(ctx, |ui| {
            ui.allocate_rect(covers, Sense::hover());
            if handle_shows {
                let response = label.show(ui, p, handle, down, out);
                if response.clicked() {
                    let now = moment.now;
                    reveal.until = reveal.until.max(now + LINGER.max(1.5));
                }
            }
            reveal.focused = false;
            if t > 0.0 {
                bar.show(ui, p, state, session, bar_rect, top > 0.0, reveal, out);
                if let Some((words, rect)) = reason {
                    say_why(ui, p, words, rect.translate(up), t);
                }
            }
        });
    reveal.grab = false;
}

/// The host's own system throws away what is sent. It is sent all the same: that
/// is what makes the host look again whether it still does.
const BLOCKED: &str = "Your keys don't get through";
/// How long it is said how to leave full screen, once it has been entered.
const TOLD: f64 = 6.0;

/// Says how to get the window back, for the first moments without one, while
/// the toolbar that has the button for it is away. Clicks go through it.
fn how_to_leave(ctx: &egui::Context, p: &Palette, state: &AppState, window: Rect, room: bool) {
    let id = Id::new("remu-full-screen-told");
    if !state.fullscreen {
        ctx.data_mut(|d| d.remove::<f64>(id));
        return;
    }
    let now = ctx.input(|i| i.time);
    let Some(since) = ctx.data_mut(|d| {
        if room {
            // The time only runs once there is room to say it.
            d.get_temp_mut_or(id, now);
        }
        d.get_temp::<f64>(id)
    }) else {
        return;
    };
    let left = TOLD - (now - since);
    let t = ease(ctx, id.with("there"), room && left > 0.0, motion::TOOLBAR);
    if left > 0.0 {
        ctx.request_repaint_after(Duration::from_secs_f64(left));
    }
    if t <= 0.0 {
        return;
    }
    let words = format!(
        "Touch the top edge for the toolbar. {} leaves full screen.",
        shortcut(&state.platform, "F")
    );
    let galley = Face::Body.wrapped_galley(ctx, &words, p.text, window.width() - 80.0);
    let size = galley.size() + vec2(32.0, 20.0);
    let at = pos2(window.center().x - size.x / 2.0, window.top() + 16.0).round();
    egui::Area::new(id)
        .order(Order::Foreground)
        .interactable(false)
        .fixed_pos(at)
        .constrain(false)
        .show(ctx, |ui| {
            ui.set_opacity(t);
            let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
            let corner = CornerRadius::same(radius::CARD);
            ui.painter().add(p.float().as_shape(rect, corner));
            ui.painter().rect_filled(rect, corner, p.surface);
            let inside = rect.shrink2(vec2(16.0, 10.0));
            ui.put(inside, egui::Label::new(galley).selectable(false));
        });
}

/// The one thing about the session that must not be missed while the toolbar
/// is away.
pub(super) fn warning(session: &SessionUi) -> Option<&'static str> {
    if let Some(hold) = Hold::of(session) {
        Some(hold.short())
    } else if session.input_blocked.is_some() {
        Some(BLOCKED)
    } else {
        None
    }
}

/// Why nothing done here has any effect, and where that hangs from the toolbar
/// while it is down.
fn reason(
    ctx: &egui::Context,
    p: &Palette,
    session: &SessionUi,
    under: Rect,
) -> Option<(Arc<Galley>, Rect)> {
    let hold = Hold::of(session).filter(|hold| hold.needs_saying())?;
    let galley = Face::Small.wrapped_galley(ctx, hold.sentence(), p.warn, under.width() - 48.0);
    let size = galley.size() + LINE;
    let rect = Rect::from_min_size(
        pos2((under.center().x - size.x / 2.0).round(), under.bottom()),
        size,
    );
    Some((galley, rect))
}

/// It is painted on the toolbar's layer and not made part of it: it covers a
/// little of the other screen, and a click on it still belongs to that.
fn say_why(ui: &Ui, p: &Palette, galley: Arc<Galley>, rect: Rect, shown: f32) {
    let painter = ui.painter();
    let fade = shown.clamp(0.0, 1.0);
    painter.rect_filled(rect, hanging(10), p.surface.gamma_multiply(fade));
    let at = rect.min + vec2(14.0, 5.0);
    painter.galley_with_override_text_color(at, galley, p.warn.gamma_multiply(fade));
}

struct Handle {
    name: Arc<Galley>,
    warning: Option<Arc<Galley>>,
    /// What has come in and not been looked at, and where it is.
    news: Vec<(SidePanel, usize)>,
    width: f32,
}

impl Handle {
    const GRIP: f32 = 32.0;
    const GAP: f32 = 8.0;
    /// An icon with its count.
    const NEWS: f32 = 42.0;

    fn new(ctx: &egui::Context, p: &Palette, session: &SessionUi, room: f32, said: bool) -> Self {
        let name = Face::Small.line_galley(
            ctx,
            &session.remote_label(),
            p.text_2,
            room.clamp(60.0, 240.0),
        );
        let warning = warning(session)
            .filter(|_| !said)
            .map(|text| Face::SmallStrong.line_galley(ctx, text, p.warn, f32::INFINITY));
        let news: Vec<_> = [
            (SidePanel::Files, session.files_to_see()),
            (SidePanel::Chat, session.unread),
        ]
        .into_iter()
        .filter(|(panel, count)| *count > 0 && *panel != session.panel)
        .collect();
        let extra = warning.as_ref().map_or(0.0, |w| w.size().x + Self::GAP)
            + news.len() as f32 * Self::NEWS;
        let width = 28.0 + Self::GRIP + Self::GAP + name.size().x + extra;
        Self {
            name,
            warning,
            news,
            width: width.ceil(),
        }
    }

    fn says_something(&self) -> bool {
        self.warning.is_some() || !self.news.is_empty()
    }

    fn show(self, ui: &Ui, p: &Palette, rect: Rect, down: bool, out: &mut Vec<Action>) -> Response {
        let response = ui.interact(rect, ui.id().with("handle"), Sense::click());
        response.widget_info(|| {
            WidgetInfo::labeled(WidgetType::Button, !down, "Show the session toolbar")
        });
        let painter = ui.painter();
        let fill = if response.hovered() {
            p.raised
        } else {
            p.surface
        };
        painter.rect_filled(rect, hanging(10), fill);
        let middle = rect.center().y;
        let mut x = rect.left() + 14.0;
        let grip =
            Rect::from_center_size(pos2(x + Self::GRIP / 2.0, middle), vec2(Self::GRIP, 4.0));
        painter.rect_filled(grip, 2.0, p.text_3);
        x += Self::GRIP + Self::GAP;
        for galley in std::iter::once(self.name).chain(self.warning) {
            let size = galley.size();
            painter.galley(pos2(x, middle - size.y / 2.0), galley, p.text_2);
            x += size.x + Self::GAP;
        }
        for (panel, count) in self.news {
            let (glyph, name) = match panel {
                SidePanel::Files if count == 1 => (icons::FILE, "1 file to look at".to_owned()),
                SidePanel::Files => (icons::FILE, format!("{count} files to look at")),
                _ if count == 1 => (icons::CHAT_CIRCLE, "1 new message".to_owned()),
                _ => (icons::CHAT_CIRCLE, format!("{count} new messages")),
            };
            let place = Rect::from_min_size(
                pos2(x - Self::GAP / 2.0, rect.top()),
                vec2(Self::NEWS, rect.height()),
            );
            // Straight to what it counts, without the toolbar in between.
            let open = ui.interact(place, ui.id().with(("news", &name)), Sense::click());
            open.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, &name));
            icon_fill(painter, pos2(x + 8.0, middle), glyph, 15.0, p.text);
            badge(ui, p, pos2(x + 25.0, middle), count);
            if tip(open, name)
                .on_hover_cursor(CursorIcon::PointingHand)
                .clicked()
            {
                out.push(Action::SetPanel(panel));
            }
            x += Self::NEWS;
        }
        response
    }
}

/// Rounded only where it is away from the edge it hangs from.
fn hanging(corner: u8) -> CornerRadius {
    CornerRadius {
        nw: 0,
        ne: 0,
        sw: corner,
        se: corner,
    }
}

/// One button of the toolbar.
pub(super) struct Tool<'a> {
    glyph: &'a str,
    label: &'a str,
    /// What a screen reader says where the label is not enough.
    name: Option<String>,
    tip: String,
    on: bool,
    badge: usize,
    /// Drawn as unavailable. It can still be pressed unless `off`.
    dim: bool,
    off: bool,
}

impl<'a> Tool<'a> {
    pub fn new(glyph: &'a str, label: &'a str, tip: impl Into<String>) -> Self {
        Self {
            glyph,
            label,
            name: None,
            tip: tip.into(),
            on: false,
            badge: 0,
            dim: false,
            off: false,
        }
    }

    pub fn dimmed(mut self, dim: bool) -> Self {
        self.dim = dim;
        self
    }

    pub fn named(mut self, name: String) -> Self {
        self.name = Some(name);
        self
    }

    fn width(ctx: &egui::Context, label: &str, squeeze: Squeeze) -> f32 {
        if squeeze > Squeeze::None {
            return 38.0;
        }
        let galley = Face::Label.line_galley(ctx, label, Color32::WHITE, f32::INFINITY);
        (galley.size().x + 14.0).max(58.0).ceil()
    }

    fn show(self, ui: &Ui, p: &Palette, rect: Rect, id: Id, squeeze: Squeeze) -> Response {
        let sense = if self.off {
            Sense::hover()
        } else {
            Sense::click()
        };
        let response = ui.interact(rect, id, sense);
        let name = self.name.as_deref().unwrap_or(self.label);
        response.widget_info(|| WidgetInfo::selected(WidgetType::Button, !self.off, self.on, name));
        let lit = !self.off && response.hovered();
        let (fill, ink) = match (self.on, lit) {
            _ if self.dim || self.off => {
                (if lit { p.hover } else { Color32::TRANSPARENT }, p.text_3)
            }
            (true, _) => (p.soft, p.hero_line),
            (false, true) => (p.hover, p.text),
            (false, false) => (Color32::TRANSPARENT, p.text_2),
        };
        let painter = ui.painter();
        painter.rect_filled(rect, radius::LARGE, fill);
        let words = squeeze == Squeeze::None;
        let centre = if words {
            pos2(rect.center().x, rect.top() + 17.0)
        } else {
            rect.center()
        };
        if self.on {
            icon_fill(painter, centre, self.glyph, 20.0, ink);
        } else {
            icon(painter, centre, self.glyph, 20.0, ink);
        }
        if words {
            let galley = Face::Label.line_galley(ui.ctx(), self.label, ink, f32::INFINITY);
            let at = pos2(
                rect.center().x - galley.size().x / 2.0,
                rect.bottom() - 8.0 - galley.size().y,
            );
            painter.galley(at, galley, ink);
        }
        if self.badge > 0 {
            badge(ui, p, centre + vec2(12.0, -9.0), self.badge);
        }
        focus_ring(ui, &response, rect.shrink(2.0), radius::CONTROL, p.link);
        let response = tip(response, self.tip);
        if self.off {
            response
        } else {
            response.on_hover_cursor(CursorIcon::PointingHand)
        }
    }
}

fn badge(ui: &Ui, p: &Palette, centre: Pos2, count: usize) {
    let text = if count > 9 {
        "9+".to_owned()
    } else {
        count.to_string()
    };
    let galley = Face::SmallStrong.line_galley(ui.ctx(), &text, Color32::WHITE, f32::INFINITY);
    let size = vec2((galley.size().x + 8.0).max(16.0), 16.0);
    let rect = Rect::from_center_size(centre, size);
    ui.painter().rect(
        rect,
        8.0,
        p.blue,
        Stroke::new(2.0, p.surface),
        StrokeKind::Outside,
    );
    ui.painter()
        .galley(rect.center() - galley.size() / 2.0, galley, Color32::WHITE);
}

/// The toolbar, measured.
struct Bar {
    squeeze: Squeeze,
    width: f32,
    who: Who,
    /// The other desk's displays, where they are drawn rather than counted.
    displays: Option<Drawing>,
}

/// The desk at the left end: its screen, its name, and how the connection is.
struct Who {
    name: Arc<Galley>,
    /// The second line, in pieces of their own colour.
    line: Vec<Arc<Galley>>,
    width: f32,
}

impl Who {
    /// Wide enough for the numbers, whatever they are, so that the toolbar
    /// does not twitch every time they change.
    const NUMBERS: f32 = 96.0;

    fn new(ctx: &egui::Context, p: &Palette, session: &SessionUi) -> Self {
        let name = Face::Strong.line_galley(ctx, &session.remote_label(), p.text, 168.0);
        let piece = |text: &str, ink| Face::Small.line_galley(ctx, text, ink, 168.0);
        // Files and messages are counted on their own buttons.
        let cannot = match Hold::of(session) {
            Some(hold) => (!hold.needs_saying()).then(|| hold.short()),
            None => session.input_blocked.map(|_| BLOCKED),
        };
        let line = match (cannot, session.stats) {
            (Some(why), _) => vec![piece(why, p.warn)],
            (None, Some(stats)) => {
                let slow = if stats.rtt_ms > SLOW_MS {
                    p.warn
                } else {
                    p.text_2
                };
                vec![
                    piece(&format!("{} ms", stats.rtt_ms), slow),
                    piece(&format!(", {:.0} fps", stats.fps), p.text_2),
                ]
            }
            (None, None) => Vec::new(),
        };
        let second: f32 = line.iter().map(|g| g.size().x).sum();
        let width = name.size().x.max(second).max(Self::NUMBERS);
        Self {
            name,
            line,
            width: width.ceil(),
        }
    }

    fn details(session: &SessionUi) -> String {
        let mut details = vec![session.remote.grouped()];
        if let Some((_, [w, h])) = session.frame.as_ref() {
            details.push(format!("Picture {w} by {h}"));
        }
        if let Some(why) = session.input_blocked {
            details.push(input_blocked_text(why, &session.remote_label()));
        }
        if let Some(stats) = session.stats {
            details.push(format!(
                "{} kbps, {} frames dropped",
                stats.bitrate_kbps, stats.dropped_frames
            ));
        }
        details.join("\n")
    }
}

const VIEW: &str = "view";

impl Bar {
    fn fit(
        ctx: &egui::Context,
        p: &Palette,
        state: &AppState,
        session: &SessionUi,
        room: f32,
    ) -> Self {
        let who = Who::new(ctx, p, session);
        let least = if room < ROOMY {
            Squeeze::Icons
        } else {
            Squeeze::None
        };
        let mut bar = Self {
            squeeze: least,
            width: 0.0,
            who,
            displays: None,
        };
        for squeeze in [
            Squeeze::None,
            Squeeze::Icons,
            Squeeze::Nameless,
            Squeeze::OneDisplayButton,
        ] {
            if squeeze < least {
                continue;
            }
            bar.squeeze = squeeze;
            bar.displays = if squeeze < Squeeze::OneDisplayButton {
                displays::drawing(session, bar.height())
            } else {
                None
            };
            bar.width = bar.measure(ctx, state, session);
            if bar.width <= room - 16.0 {
                break;
            }
        }
        bar
    }

    fn height(&self) -> f32 {
        if self.squeeze == Squeeze::None {
            64.0
        } else {
            52.0
        }
    }

    fn who_width(&self) -> f32 {
        let name = if self.squeeze >= Squeeze::Nameless {
            0.0
        } else {
            10.0 + self.who.width
        };
        6.0 + 40.0 + name + 6.0
    }

    fn displays_width(&self, ctx: &egui::Context, session: &SessionUi) -> f32 {
        match &self.displays {
            _ if !has_choice(session) => 0.0,
            Some(drawing) => drawing.size.x + 8.0 + DIVIDER,
            None => Tool::width(ctx, &display_count(session), self.squeeze) + 2.0 + DIVIDER,
        }
    }

    fn measure(&self, ctx: &egui::Context, state: &AppState, session: &SessionUi) -> f32 {
        let groups: [&[&str]; 3] = [
            &["Actual", "Keys", "Clipboard", "Muted"],
            &["Files", "Chat"],
            &["View only", full_label(state), "Pin"],
        ];
        let tools: f32 = groups
            .iter()
            .flat_map(|group| group.iter())
            .map(|label| Tool::width(ctx, label, self.squeeze) + 2.0)
            .sum();
        let dividers = groups.len() as f32 * DIVIDER;
        2.0 * PADDING
            + self.who_width()
            + self.displays_width(ctx, session)
            + tools
            + dividers
            + self.end_width(ctx)
    }

    fn end_width(&self, ctx: &egui::Context) -> f32 {
        let label = Face::Strong.line_galley(ctx, "End", Color32::WHITE, f32::INFINITY);
        (label.size().x + 28.0).ceil() + 6.0
    }

    #[allow(clippy::too_many_arguments)]
    fn show(
        &self,
        ui: &mut Ui,
        p: &Palette,
        state: &AppState,
        session: &SessionUi,
        rect: Rect,
        floating: bool,
        reveal: &mut Reveal,
        out: &mut Vec<Action>,
    ) {
        let corner = if floating {
            CornerRadius::same(14)
        } else {
            hanging(radius::TOOLBAR)
        };
        ui.painter().add(p.float().as_shape(rect, corner));
        ui.painter().rect_filled(rect, corner, p.surface);

        let mut row = Row {
            ui,
            p,
            x: rect.left() + PADDING,
            rect,
            squeeze: self.squeeze,
            first: None,
            focused: false,
        };
        self.who(&mut row, session);
        row.divider();
        if has_choice(session) {
            let platform = &state.platform;
            match &self.displays {
                Some(drawing) => displays::draw(&mut row, session, drawing, platform, out),
                None => displays::button(&mut row, session, platform, out),
            }
            row.divider();
        }

        let mode = match session.view_mode {
            ViewMode::Fit => "Fit",
            ViewMode::Original => "Actual",
        };
        let tool = Tool::new(
            icons::FRAME_CORNERS,
            mode,
            "How the other screen is shown here",
        );
        let view = row.tool_as(VIEW, "Actual", tool);
        view_menu(&view, p, state, session, out);
        let can_type = session.input_reaches_host();
        let keys = row.tool(Tool {
            off: !can_type,
            ..Tool::new(
                icons::KEYBOARD,
                "Keys",
                if can_type {
                    "Send shortcuts this computer would act on itself"
                } else {
                    session.why_no_input()
                },
            )
        });
        keys_menu(&keys, p, session, out);
        let shared = clipboard_state(state, session);
        let clipboard = row.tool(Tool {
            dim: shared.is_err(),
            ..Tool::new(
                icons::CLIPBOARD_TEXT,
                "Clipboard",
                shared.map_or_else(|why| why, |ok| ok),
            )
        });
        clipboard_menu(&clipboard, p, session, shared, out);
        let sound = row.tool_as("sound", "Muted", session_sound::tool(state, session));
        session_sound::menu(&sound, p, state, session, out);
        row.divider();

        let waiting = session.files_to_see();
        let sendable = can_send_files(session);
        panel_tool(
            &mut row,
            session,
            SidePanel::Files,
            Tool {
                badge: waiting,
                name: (waiting > 0).then(|| format!("Files, {waiting} to look at")),
                dim: sendable.is_err(),
                ..Tool::new(
                    icons::FILE,
                    "Files",
                    sendable.map_or_else(|why| why, |()| "Send and receive files"),
                )
            },
            out,
        );
        let unread = session.unread;
        panel_tool(
            &mut row,
            session,
            SidePanel::Chat,
            Tool {
                badge: unread,
                name: (unread > 0).then(|| format!("Chat, {unread} new")),
                ..Tool::new(
                    icons::CHAT_CIRCLE,
                    "Chat",
                    format!("Write to {}", session.remote_label()),
                )
            },
            out,
        );
        row.divider();

        let watching = row.tool(Tool {
            on: session.view_only,
            ..Tool::new(
                icons::EYE,
                "View only",
                if session.view_only {
                    "Control the other computer again"
                } else {
                    "Only watch: your keyboard and mouse stay here"
                },
            )
        });
        if watching.clicked() {
            set_view_only(!session.view_only, out);
        }
        let (glyph, about) = if state.fullscreen {
            (icons::CORNERS_IN, "Back to a window")
        } else {
            (icons::CORNERS_OUT, "Fill this screen with the other one")
        };
        let about = format!("{about}\n{}", shortcut(&state.platform, "F"));
        let full = row.tool(Tool::new(glyph, full_label(state), about));
        if full.clicked() {
            out.push(Action::ToggleFullscreen);
        }
        let pin = row.tool(Tool {
            on: session.pinned,
            ..Tool::new(
                icons::PUSH_PIN,
                "Pin",
                format!(
                    "{}\n{} brings it back and gives it the keyboard",
                    if session.pinned {
                        "Let the toolbar slide away"
                    } else {
                        "Keep the toolbar here"
                    },
                    shortcut(&state.platform, "M")
                ),
            )
        });
        if pin.clicked() {
            out.push(Action::PinToolbar(!session.pinned));
        }

        let end = Rect::from_min_size(
            pos2(row.x + 6.0, rect.center().y - 18.0),
            vec2(self.end_width(row.ui.ctx()) - 6.0, 36.0),
        );
        let first = row.first;
        let mut focused = row.focused;
        let mut child = ui.new_child(UiBuilder::new().max_rect(end));
        let response = Button::end("End")
            .width(end.width())
            .id(ui.id().with("end"))
            .show(&mut child, p);
        focused |= response.has_focus();
        if tip(response, "End the session").clicked() {
            end_session(session, out);
        }

        if let (true, Some(first)) = (reveal.grab, first) {
            ui.memory_mut(|m| m.request_focus(first));
            focused = true;
        }
        reveal.focused = focused;
    }

    fn who(&self, row: &mut Row<'_>, session: &SessionUi) {
        let height = row.rect.height();
        let rect = Rect::from_min_size(pos2(row.x, row.rect.top()), vec2(self.who_width(), height));
        row.x = rect.right();
        let response = row
            .ui
            .interact(rect, row.ui.id().with("who"), Sense::hover());
        let size = screens::screen_size(40.0);
        let screen = Rect::from_min_size(
            pos2(rect.left() + 6.0, rect.center().y - size.y / 2.0),
            size,
        );
        let name = session.remote_name().unwrap_or_default();
        screens::paint_screen(row.ui.painter(), screen, Some(session.remote), name);
        if self.squeeze < Squeeze::Nameless {
            let x = screen.right() + 10.0;
            let second = !self.who.line.is_empty();
            let name = self.who.name.clone();
            let tall = name.size().y + if second { 17.0 } else { 0.0 };
            let y = rect.center().y - tall / 2.0;
            let below = y + name.size().y - 1.0;
            row.ui.painter().galley(pos2(x, y), name, row.p.text);
            let mut x = x;
            for piece in &self.who.line {
                let width = piece.size().x;
                row.ui
                    .painter()
                    .galley(pos2(x, below), piece.clone(), row.p.text_2);
                x += width;
            }
        }
        tip(
            response,
            format!("{}\n{}", session.remote_label(), Who::details(session)),
        );
    }
}

/// The button that fills the screen, and the one thing about it that has to be
/// plain while it is filled.
fn full_label(state: &AppState) -> &'static str {
    if state.fullscreen {
        "Leave full screen"
    } else {
        "Full screen"
    }
}

/// Where the next button goes.
pub(super) struct Row<'a> {
    pub ui: &'a mut Ui,
    pub p: &'a Palette,
    pub x: f32,
    pub rect: Rect,
    squeeze: Squeeze,
    /// The first button that can be pressed, for the keyboard to start on.
    first: Option<Id>,
    focused: bool,
}

impl Row<'_> {
    fn divider(&mut self) {
        let x = self.x + DIVIDER / 2.0;
        let middle = self.rect.center().y;
        self.ui.painter().vline(
            x,
            middle - 16.0..=middle + 16.0,
            Stroke::new(1.0, self.p.line),
        );
        self.x += DIVIDER;
    }

    fn tool(&mut self, tool: Tool<'_>) -> Response {
        self.tool_as(tool.label, tool.label, tool)
    }

    /// `widest` is the longest word this button ever carries, so that
    /// changing it moves nothing.
    pub fn tool_as(&mut self, key: &str, widest: &str, tool: Tool<'_>) -> Response {
        let width = Tool::width(self.ui.ctx(), widest, self.squeeze);
        let height = if self.squeeze == Squeeze::None {
            52.0
        } else {
            40.0
        };
        let rect = Rect::from_min_size(
            pos2(self.x, self.rect.center().y - height / 2.0),
            vec2(width, height),
        );
        self.x += width + 2.0;
        let id = self.ui.id().with(("tool", key));
        let usable = !tool.off;
        let response = tool.show(self.ui, self.p, rect, id, self.squeeze);
        self.note(&response, usable);
        response
    }

    pub fn note(&mut self, response: &Response, usable: bool) {
        if usable && self.first.is_none() {
            self.first = Some(response.id);
        }
        self.focused |= response.has_focus();
    }
}

fn panel_tool(
    row: &mut Row<'_>,
    session: &SessionUi,
    panel: SidePanel,
    tool: Tool<'_>,
    out: &mut Vec<Action>,
) {
    let on = session.panel == panel;
    if row.tool(Tool { on, ..tool }).clicked() {
        out.push(Action::SetPanel(if on { SidePanel::None } else { panel }));
    }
}

pub(super) fn menu(tool: &Response, p: &Palette, add: impl FnOnce(&mut Ui)) {
    show_menu(egui::Popup::menu(tool), p, add);
}

/// A menu that stays open for what is done in it, until a click outside.
pub(super) fn lasting_menu(tool: &Response, p: &Palette, add: impl FnOnce(&mut Ui)) {
    let popup =
        egui::Popup::menu(tool).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
    show_menu(popup, p, add);
}

fn show_menu(popup: egui::Popup<'_>, p: &Palette, add: impl FnOnce(&mut Ui)) {
    popup
        .gap(10.0)
        .width(MENU_WIDTH)
        .frame(menu_frame(p))
        .show(|ui| {
            ui.set_width(MENU_WIDTH);
            ui.spacing_mut().item_spacing.y = 0.0;
            add(ui);
        });
}

/// A line of a menu that is read, not chosen.
pub(super) fn aside(ui: &mut Ui, p: &Palette, words: &str) {
    egui::Frame::new()
        .inner_margin(egui::Margin::symmetric(10, 7))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            // A menu stretches what is in it, which spaces words out.
            ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                text(ui, Face::Small, p.text_2, words);
            });
        });
}

fn view_menu(
    tool: &Response,
    p: &Palette,
    state: &AppState,
    session: &SessionUi,
    out: &mut Vec<Action>,
) {
    menu(tool, p, |ui| {
        for (mode, label) in [
            (ViewMode::Fit, "Fit to window"),
            (ViewMode::Original, "Actual size"),
        ] {
            let chosen = session.view_mode == mode;
            if MenuRow::new(label).ticked(chosen).show(ui, p).clicked() && !chosen {
                out.push(Action::SetViewMode(mode));
            }
        }
        if arrangement::is_known(&session.displays) {
            menu_divider(ui, p);
            let on = state.saved.follow_displays;
            let follow = MenuRow::new("Next display at the edge")
                .ticked(on)
                .show(ui, p);
            let about = "Pushing the pointer against the edge of the picture shows the display \
                         that stands there";
            if tip(follow, about).clicked() {
                out.push(Action::FollowDisplays(!on));
            }
        }
        menu_divider(ui, p);
        aside(
            ui,
            p,
            if session.view_only {
                "At actual size, drag or scroll to see the rest."
            } else {
                "At actual size, move the pointer to an edge to see the rest."
            },
        );
    });
}

/// Combinations this computer keeps for itself, for the host to be sent.
fn keys_menu(tool: &Response, p: &Palette, session: &SessionUi, out: &mut Vec<Action>) {
    menu(tool, p, |ui| {
        if session.host_os.is_none() {
            aside(
                ui,
                p,
                "The other desk runs an older Remu that does not say which system it is on.",
            );
        }
        let sections = special_keys::menu(session.host_os);
        let room = (ui.ctx().content_rect().bottom() - ui.cursor().top() - 24.0).max(120.0);
        egui::ScrollArea::vertical()
            .max_height(room)
            .show(ui, |ui| {
                for section in sections {
                    if let Some(title) = section.title {
                        aside(ui, p, title);
                    }
                    for key in section.keys {
                        let (label, shortcut) = split_shortcut(key.label);
                        let row = MenuRow::new(label)
                            .shortcut(shortcut)
                            .name(key.label)
                            .enabled(
                                key.send.is_some(),
                                "Windows refuses it from any app. Use Task Manager.",
                            )
                            .show(ui, p);
                        if let (true, Some(send)) = (tip(row, key.about).clicked(), key.send) {
                            out.push(Action::SendSpecialKey(send));
                        }
                    }
                }
            });
    });
}

/// "Run (Windows+R)" is a name and its shortcut.
fn split_shortcut(label: &str) -> (&str, &str) {
    label
        .strip_suffix(')')
        .and_then(|rest| rest.split_once(" ("))
        .unwrap_or((label, ""))
}

/// Whether what is copied on one desk can be pasted on the other, in words.
fn clipboard_state(state: &AppState, session: &SessionUi) -> Result<&'static str, &'static str> {
    if !state.saved.allow_clipboard {
        Err("Off in your Settings")
    } else if !session.permissions.clipboard {
        Err("Off on the other desk")
    } else if !session.channels_open {
        Err("Available once connected")
    } else if session.view_only {
        Err("Nothing is sent while View only is on")
    } else if session.permissions.files {
        Ok("Copy on one desk, paste on the other: text, pictures and files.")
    } else {
        Ok("Copy on one desk, paste on the other: text and pictures. They have files switched off.")
    }
}

/// What crossed last, and which way.
fn last_crossed(session: &SessionUi) -> Option<String> {
    let (shared, sent) = session.clipboard.last.as_ref()?;
    let what = shared.words();
    let size = widgets::format_bytes(shared.size);
    let way = if *sent { "sent there" } else { "copied there" };
    Some(format!("Last: {what}, {size}, {way}"))
}

fn clipboard_menu(
    tool: &Response,
    p: &Palette,
    session: &SessionUi,
    shared: Result<&'static str, &'static str>,
    out: &mut Vec<Action>,
) {
    menu(tool, p, |ui| {
        aside(ui, p, shared.unwrap_or_else(|why| why));
        if let Some(last) = last_crossed(session).filter(|_| shared.is_ok()) {
            aside(ui, p, &last);
        }
        if session.clipboard.asks && shared.is_ok() {
            // Only a Mac says this about itself.
            aside(
                ui,
                p,
                "This Mac asks before Remu may see what you copied, so it is sent when you paste \
                 with the keyboard. To share it always, allow Remu in System Settings, Privacy & \
                 Security, Paste from Other Apps.",
            );
        }
        let remote = session.remote_label();
        if let Some(waiting) = session
            .clipboard
            .waiting
            .as_ref()
            .filter(|_| shared.is_ok())
        {
            let size = widgets::format_bytes(waiting.size);
            let row = MenuRow::new(&format!("Bring {} here", waiting.words()))
                .icon(icons::ARROW_DOWN)
                .shortcut(&size)
                .show(ui, p);
            if tip(row, format!("Copied on {remote}, for you to paste")).clicked() {
                out.push(Action::FetchClipboard);
            }
        }
        // Reading it is what the row does, so it says nothing of what is on
        // the clipboard until then.
        let row = MenuRow::new("Send my clipboard now")
            .icon(icons::CLIPBOARD_TEXT)
            .enabled(shared.is_ok(), "")
            .show(ui, p);
        if tip(row, format!("For {remote} to paste, with a menu there too")).clicked() {
            out.push(Action::SendMyClipboard);
        }
    });
}

/// Turns only watching on or off. The host lets go of everything first: once
/// it is on there is nothing left that would lift a key or button held now.
pub(super) fn set_view_only(on: bool, out: &mut Vec<Action>) {
    if on {
        out.push(Action::RemoteInput(InputEvent::ReleaseAll));
    }
    out.push(Action::SetViewOnly(on));
}

/// How the shortcut with this letter is written. All of the session's own ones
/// share modifiers nobody presses together for anything else, because every
/// other combination belongs to the other desk.
pub(super) fn shortcut(platform: &str, letter: &str) -> String {
    let modifiers = if platform == "macos" {
        "Cmd+Option+Shift"
    } else {
        "Ctrl+Alt+Shift"
    };
    format!("{modifiers}+{letter}")
}

/// Whether the session's shortcut with this letter was pressed, which takes it
/// out of what the other desk is sent.
pub(super) fn summoned_by(ctx: &egui::Context, letter: egui::Key) -> bool {
    let modifiers = egui::Modifiers::COMMAND | egui::Modifiers::ALT | egui::Modifiers::SHIFT;
    let pressed = |event: &egui::Event| match event {
        egui::Event::Key {
            key,
            pressed: true,
            repeat,
            modifiers: held,
            ..
        } if *key == letter && held.matches_logically(modifiers) => Some(!repeat),
        _ => None,
    };
    ctx.input_mut(|i| {
        let presses: Vec<bool> = i.events.iter().filter_map(pressed).collect();
        if !presses.is_empty() {
            // On some layouts these keys together also write a letter.
            i.events
                .retain(|e| pressed(e).is_none() && !matches!(e, egui::Event::Text(_)));
        }
        // Held down it is still one press, or full screen would flicker.
        presses.contains(&true)
    })
}

#[cfg(test)]
mod tests {
    use egui_kittest::kittest::Queryable;
    use egui_kittest::Harness;
    use remu_proto::DeskOs;

    use super::*;
    use crate::views::session;
    use crate::views::test_support::{click_in, peer, with_displays};

    const SIZE: egui::Vec2 = vec2(1200.0, 800.0);

    fn controlling(change: impl FnOnce(&mut SessionUi)) -> AppState {
        let mut session = SessionUi::new(peer(987_654_321), true);
        session.channels_open = true;
        session.pinned = true;
        change(&mut session);
        AppState {
            session: Some(session),
            ..AppState::default()
        }
    }

    fn press(harness: &mut Harness<'static, Vec<Action>>, labels: &[&str]) {
        for label in labels {
            harness.get_by_label(label).click();
            harness.run_steps(3);
        }
    }

    fn pressed(state: AppState, labels: &'static [&'static str]) -> Vec<Action> {
        let mut out = click_in(SIZE, state, session::show, |h| press(h, labels));
        // The pointer reached the toolbar over the picture.
        out.retain(|a| !matches!(a, Action::RemoteInput(InputEvent::MouseMove { .. })));
        out
    }

    #[test]
    fn the_view_menu_changes_the_size_and_choosing_the_current_one_does_nothing() {
        let chosen = |labels| {
            let mut out = pressed(controlling(|_| {}), labels);
            // Opening a menu takes the keyboard, which lets go of the host's.
            out.retain(|a| *a != Action::RemoteInput(InputEvent::ReleaseAll));
            out
        };
        assert_eq!(chosen(&["Fit", "Fit to window"]), []);
        assert_eq!(
            chosen(&["Fit", "Actual size"]),
            [Action::SetViewMode(ViewMode::Original)]
        );
    }

    #[test]
    fn choosing_task_manager_sends_its_chord_once() {
        let state = controlling(|s| s.host_os = Some(DeskOs::Windows));
        let sent = pressed(state, &["Keys", "Task Manager (Ctrl+Shift+Esc)"]);
        let sent: Vec<_> = sent
            .iter()
            .filter(|a| !matches!(a, Action::RemoteInput(InputEvent::ReleaseAll)))
            .collect();
        assert!(
            matches!(
                sent.as_slice(),
                [Action::SendSpecialKey(special_keys::Send::Keys(_))]
            ),
            "{sent:?}"
        );
    }

    #[test]
    fn ctrl_alt_del_on_windows_sends_nothing_when_clicked() {
        let state = controlling(|s| s.host_os = Some(DeskOs::Windows));
        let sent = pressed(state, &["Keys", "Ctrl+Alt+Del"]);
        assert!(
            !sent.iter().any(|a| matches!(a, Action::SendSpecialKey(_))),
            "{sent:?}"
        );
    }

    #[test]
    fn the_keys_menu_does_not_open_while_the_host_refuses_input() {
        let state = controlling(|s| {
            s.host_os = Some(DeskOs::Macos);
            s.permissions.input = false;
        });
        click_in(SIZE, state, session::show, |h| {
            press(h, &["Keys"]);
            assert!(h.query_by_label("Cmd+Tab").is_none());
        });
    }

    #[test]
    fn my_clipboard_is_sent_only_while_both_desks_share_theirs() {
        let labels = &["Clipboard", "Send my clipboard now"];
        assert!(pressed(controlling(|_| {}), labels).contains(&Action::SendMyClipboard));
        let refused = controlling(|s| s.permissions.clipboard = false);
        assert!(!pressed(refused, labels).contains(&Action::SendMyClipboard));
        let watching = controlling(|s| s.view_only = true);
        assert!(!pressed(watching, labels).contains(&Action::SendMyClipboard));
        let mut mine = controlling(|_| {});
        mine.saved.allow_clipboard = false;
        assert!(!pressed(mine, labels).contains(&Action::SendMyClipboard));
    }

    #[test]
    fn every_button_does_what_it_says() {
        let state = || controlling(|_| {});
        assert_eq!(
            pressed(state(), &["View only"]),
            [
                Action::RemoteInput(InputEvent::ReleaseAll),
                Action::SetViewOnly(true)
            ]
        );
        assert_eq!(
            pressed(state(), &["Full screen"]),
            [Action::ToggleFullscreen]
        );
        assert_eq!(pressed(state(), &["Pin"]), [Action::PinToolbar(false)]);
        assert_eq!(
            pressed(state(), &["Files"]),
            [Action::SetPanel(SidePanel::Files)]
        );
        assert_eq!(
            pressed(state(), &["Chat"]),
            [Action::SetPanel(SidePanel::Chat)]
        );
        assert_eq!(
            pressed(state(), &["End"]),
            [
                Action::RemoteInput(InputEvent::ReleaseAll),
                Action::EndSession
            ]
        );
    }

    #[test]
    fn nothing_falls_off_the_toolbar_in_the_narrowest_window() {
        let state = controlling(|s| {
            s.host_os = Some(DeskOs::Windows);
            *s = SessionUi {
                pinned: true,
                channels_open: true,
                ..with_displays()
            };
        });
        click_in(vec2(640.0, 520.0), state, session::show, |h| {
            for label in [
                "Display 1 of 3",
                "Fit",
                "Keys",
                "Clipboard",
                "Sound",
                "Files",
                "Chat",
                "View only",
                "Full screen",
                "Pin",
                "End",
            ] {
                let rect = h.get_by_label(label).rect();
                assert!(
                    rect.left() >= 0.0 && rect.right() <= 640.0,
                    "{label} is at {rect:?}"
                );
            }
        });
    }

    #[test]
    fn the_toolbar_never_lies_under_the_buttons_of_a_mac_window() {
        let buttons = Rect::from_min_size(Pos2::ZERO, vec2(80.0, 28.0));
        for panel in [SidePanel::None, SidePanel::Files] {
            for width in (640..=1700).step_by(20) {
                let mut state = controlling(|s| {
                    *s = SessionUi {
                        pinned: true,
                        channels_open: true,
                        remote_alias: Some("Accounts department, second floor".into()),
                        panel,
                        ..with_displays()
                    };
                });
                state.platform = "macos".into();
                let session = SessionUi::new(state.session.as_ref().unwrap().remote, true);
                click_in(vec2(width as f32, 700.0), state, session::show, |h| {
                    // The harness draws inside a margin; what counts is where
                    // the bar is in its window.
                    let window = h.ctx.content_rect();
                    let reveal = Reveal::load(&h.ctx, &session);
                    assert!(reveal.bar.is_positive(), "it was drawn");
                    assert!(
                        !reveal
                            .bar
                            .intersects(buttons.translate(window.min.to_vec2())),
                        "{width} wide: {:?}",
                        reveal.bar
                    );
                });
            }
        }
    }

    const TOP: Rect = Rect {
        min: Pos2::ZERO,
        max: pos2(1200.0, 800.0),
    };
    const AWAY: Option<Pos2> = Some(pos2(600.0, 400.0));

    fn quiet(now: f64) -> Moment {
        Moment {
            now,
            pointer: AWAY,
            pressed: None,
            held: false,
            picture: true,
            full: false,
        }
    }

    fn placed() -> Reveal {
        Reveal {
            bar: Rect::from_min_size(pos2(300.0, 0.0), vec2(600.0, 64.0)),
            handle: Rect::from_min_size(pos2(500.0, 0.0), vec2(200.0, 24.0)),
            ..Reveal::new()
        }
    }

    #[test]
    fn the_toolbar_shows_itself_with_the_first_picture_and_then_leaves() {
        let mut reveal = placed();
        let nothing_yet = Moment {
            picture: false,
            ..quiet(0.0)
        };
        assert!(!reveal.step(TOP, nothing_yet));
        assert!(reveal.step(TOP, quiet(10.0)));
        assert!(reveal.step(TOP, quiet(12.9)));
        assert!(!reveal.step(TOP, quiet(13.1)));
    }

    #[test]
    fn the_toolbar_comes_for_a_resting_pointer_and_stays_while_it_is_used() {
        let mut reveal = placed();
        reveal.step(TOP, quiet(0.0));
        let at = |now, x, y| Moment {
            pointer: Some(pos2(x, y)),
            ..quiet(now)
        };
        assert!(!reveal.step(TOP, at(10.0, 600.0, 10.0)), "just passing");
        assert!(!reveal.step(TOP, quiet(10.05)));
        assert!(!reveal.step(TOP, at(20.0, 600.0, 10.0)));
        assert!(reveal.step(TOP, at(20.2, 600.0, 10.0)));
        for tenth in 0..40 {
            assert!(reveal.step(TOP, at(20.3 + f64::from(tenth) / 10.0, 400.0, 50.0)));
        }
        assert!(reveal.step(TOP, quiet(24.5)), "a moment to come back");
        assert!(!reveal.step(TOP, quiet(25.0)));
        assert!(!reveal.step(TOP, at(30.0, 100.0, 1.0)), "beside it");
        assert!(!reveal.step(TOP, at(31.0, 100.0, 1.0)));

        let held = |now| Moment {
            held: true,
            ..quiet(now)
        };
        assert!(!reveal.step(TOP, quiet(39.0)));
        reveal.step(TOP, held(40.0));
        assert!(reveal.step(TOP, held(90.0)), "pinned, or a menu is open");
    }

    #[test]
    fn a_drag_on_the_other_desk_never_brings_the_toolbar_out() {
        let mut reveal = placed();
        reveal.step(TOP, quiet(0.0));
        for tenth in 0..50 {
            let dragging = Moment {
                pointer: Some(pos2(600.0, 2.0)),
                pressed: AWAY,
                ..quiet(10.0 + f64::from(tenth) / 10.0)
            };
            assert!(!reveal.step(TOP, dragging));
        }
    }

    #[test]
    fn the_handle_says_the_most_important_thing_first() {
        let mut s = SessionUi::new(peer(987_654_321), true);
        assert_eq!(warning(&s), None);
        s.view_only = true;
        assert_eq!(warning(&s), Some("View only"));
        s.permissions.input = false;
        assert_eq!(warning(&s), Some("They don't allow control"));
    }

    fn full(now: f64, pointer: Option<Pos2>) -> Moment {
        Moment {
            pointer,
            full: true,
            ..quiet(now)
        }
    }

    #[test]
    fn filling_the_screen_any_part_of_the_top_edge_brings_the_toolbar() {
        let mut reveal = placed();
        reveal.step(TOP, quiet(0.0));
        let beside = Some(pos2(40.0, 0.0));
        reveal.step(TOP, full(10.0, beside));
        assert!(reveal.step(TOP, full(10.2, beside)));

        let mut windowed = placed();
        windowed.step(TOP, quiet(0.0));
        let at = |now| Moment {
            pointer: beside,
            ..quiet(now)
        };
        windowed.step(TOP, at(10.0));
        assert!(!windowed.step(TOP, at(10.2)));
    }

    #[test]
    fn a_pointer_thrown_past_the_camera_of_a_mac_still_brings_the_toolbar() {
        let mut reveal = placed();
        reveal.step(TOP, quiet(0.0));
        reveal.step(TOP, full(10.0, Some(pos2(500.0, 90.0))));
        reveal.step(TOP, full(10.05, None));
        assert!(reveal.step(TOP, full(10.2, None)));
        assert!(!reveal.step(TOP, full(20.0, None)), "it is not coming back");

        // Out at the side, to another monitor.
        let mut reveal = placed();
        reveal.step(TOP, quiet(0.0));
        reveal.step(TOP, full(10.0, Some(pos2(1190.0, 90.0))));
        reveal.step(TOP, full(10.05, None));
        assert!(!reveal.step(TOP, full(10.2, None)));
    }

    /// The words under the toolbar say why nothing works here, and a notice says
    /// that something came in: neither may lie over the other.
    #[test]
    fn a_notice_never_lies_over_the_line_under_the_toolbar() {
        use remu_proto::{InputDevice, WatchOnly};
        let on = |display: usize| {
            move |s: &mut SessionUi| {
                *s = SessionUi {
                    pinned: true,
                    ..with_displays()
                };
                s.displays[1].input_block = Some(WatchOnly::TwoAlike);
                s.active_display = s.displays[display].id.clone();
                s.held_by_person = Some(InputDevice::Other);
            }
        };
        for display in [0, 1] {
            for width in (640..=1700).step_by(20) {
                let state = controlling(on(display));
                let session = SessionUi::new(state.session.as_ref().unwrap().remote, true);
                click_in(vec2(width as f32, 700.0), state, session::show, |h| {
                    let reveal = Reveal::load(&h.ctx, &session);
                    let area = h.ctx.content_rect();
                    assert!(reveal.line.is_positive(), "it was said");
                    let notice = Rect::from_min_max(
                        pos2(area.right() - 352.0, reveal.clear_of(area)),
                        area.max,
                    );
                    assert!(
                        !reveal.line.intersects(notice) && !reveal.bar.intersects(notice),
                        "{width} wide: {:?} and {notice:?}",
                        reveal.line
                    );
                });
            }
        }
    }

    #[test]
    fn a_notice_stays_where_it_is_when_the_person_there_takes_the_mouse() {
        for width in [640.0, 900.0, 1200.0] {
            let tops = [None, Some(remu_proto::InputDevice::Other)].map(|person| {
                let state = controlling(|s| s.held_by_person = person);
                let session = SessionUi::new(state.session.as_ref().unwrap().remote, true);
                let mut top = 0.0;
                click_in(vec2(width, 700.0), state, session::show, |h| {
                    top = Reveal::load(&h.ctx, &session).clear_of(h.ctx.content_rect());
                });
                top
            });
            assert_eq!(tops[0], tops[1], "{width} wide");
        }
    }

    fn in_full(change: impl FnOnce(&mut SessionUi)) -> AppState {
        let mut state = controlling(|s| {
            s.pinned = false;
            change(s);
        });
        state.fullscreen = true;
        state
    }

    #[test]
    fn full_screen_shows_nothing_but_the_picture_until_there_is_something_to_say() {
        let handle = "Show the session toolbar";
        click_in(SIZE, in_full(|_| {}), session::show, |h| {
            assert!(h.query_by_label(handle).is_none());
        });
        click_in(SIZE, in_full(|s| s.unread = 2), session::show, |h| {
            assert!(h.query_by_label(handle).is_some());
        });
    }

    #[test]
    fn it_says_how_to_leave_full_screen_and_then_stops_saying_it() {
        let words = "Touch the top edge for the toolbar. Ctrl+Alt+Shift+F leaves full screen.";
        let mut state = in_full(|_| {});
        state.platform = "windows".into();
        click_in(SIZE, state, session::show, |h| {
            h.run_steps(20);
            assert!(h.query_by_label(words).is_some());
            h.run_steps(400);
            assert!(h.query_by_label(words).is_none());
        });
    }

    #[test]
    fn the_toolbar_in_full_screen_has_the_way_out_on_it() {
        let mut state = in_full(|s| s.pinned = true);
        state.platform = "windows".into();
        assert_eq!(
            pressed(state, &["Leave full screen"]),
            [Action::ToggleFullscreen]
        );
    }

    #[test]
    fn what_came_in_is_counted_on_the_handle_and_opened_from_it() {
        let state = controlling(|s| {
            s.pinned = false;
            s.unread = 3;
        });
        assert_eq!(
            pressed(state, &["3 new messages"]),
            [Action::SetPanel(SidePanel::Chat)]
        );
    }

    #[test]
    fn a_shortcut_is_told_from_the_name_it_belongs_to() {
        assert_eq!(split_shortcut("Run (Windows+R)"), ("Run", "Windows+R"));
        assert_eq!(split_shortcut("Alt+Tab"), ("Alt+Tab", ""));
    }
}
