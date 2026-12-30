//! One known desk, a click away; and the menu every list of desks shares.

use egui::{pos2, vec2, Color32, CursorIcon, Popup, Rect, Sense, Stroke, WidgetInfo, WidgetType};
use egui_phosphor::regular as icons;
use remu_proto::ConnectionRecord;

use crate::controls::{
    focus_ring, icon, menu_divider, menu_frame, IconButton, MenuRow, MENU_WIDTH,
};
use crate::screens::{paint_screen, screen_size};
use crate::state::{Action, AppState, DeskForm, Route};
use crate::theme::{ease, motion, radius, Face, Palette};
use crate::widgets;

pub const HEIGHT: f32 = 84.0;
pub const MIN_WIDTH: f32 = 236.0;
pub const GAP: f32 = 12.0;
const PAD: f32 = 14.0;

/// What a desk is called in a list.
pub fn title(record: &ConnectionRecord) -> &str {
    shown_name(record).unwrap_or("Unnamed desk")
}

/// The name this user gave it, else the one it gave itself. Its ID is always
/// beside it, which is what makes the second one good enough here.
pub fn shown_name(record: &ConnectionRecord) -> Option<&str> {
    let present = |name: &'_ Option<String>| name.as_deref().is_some_and(|n| !n.trim().is_empty());
    [&record.alias, &record.announced_name]
        .into_iter()
        .find(|name| present(name))
        .and_then(|name| name.as_deref())
        .map(str::trim)
}

/// What a button about this desk says it is about.
pub fn spoken(record: &ConnectionRecord) -> String {
    shown_name(record).map_or_else(|| record.peer_id.grouped(), str::to_owned)
}

/// A grid of equal cards, as many across as there is room for.
pub fn grid<'a>(
    ui: &mut egui::Ui,
    state: &AppState,
    records: impl Iterator<Item = &'a ConnectionRecord>,
    now: u64,
    out: &mut Vec<Action>,
) {
    let width = ui.available_width();
    let columns = (((width + GAP) / (MIN_WIDTH + GAP)).floor() as usize).max(1);
    let card = (width - GAP * (columns - 1) as f32) / columns as f32;
    let records: Vec<_> = records.collect();
    let rows = records.len().div_ceil(columns);
    let height = rows as f32 * (HEIGHT + GAP) - GAP;
    let (area, _) = ui.allocate_exact_size(vec2(width, height.max(0.0)), Sense::hover());
    for (n, record) in records.into_iter().enumerate() {
        let at = area.min
            + vec2(
                (n % columns) as f32 * (card + GAP),
                (n / columns) as f32 * (HEIGHT + GAP),
            );
        let rect = Rect::from_min_size(at, vec2(card, HEIGHT));
        if ui.is_rect_visible(rect.expand(24.0)) {
            show(ui, state, record, rect, now, out);
        }
    }
}

fn show(
    ui: &mut egui::Ui,
    state: &AppState,
    record: &ConnectionRecord,
    rect: Rect,
    now: u64,
    out: &mut Vec<Action>,
) {
    let p = &state.palette;
    let ctx = ui.ctx().clone();
    let id = ui.id().with(("desk", record.peer_id));
    let response = ui.interact(rect, id, Sense::click());
    let name = format!("Connect to {}", spoken(record));
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, &name));

    let star_id = id.with("star");
    let star_focused = ctx.memory(|m| m.has_focus(star_id));
    let lit = response.contains_pointer() || response.has_focus() || star_focused;
    let lift = ease(&ctx, id, lit, motion::LIFT);
    let drawn = rect.translate(vec2(0.0, -lift));
    let ground = card_ground(ui, p, drawn, lift, lit);

    let screen = Rect::from_min_size(
        pos2(
            drawn.left() + PAD,
            drawn.center().y - screen_size(52.0).y / 2.0,
        ),
        screen_size(52.0),
    );
    let shown = shown_name(record);
    paint_screen(
        ui.painter(),
        screen,
        Some(record.peer_id),
        shown.unwrap_or_default(),
    );

    let left = screen.right() + 14.0;
    let room = drawn.right() - left;
    let ink = if shown.is_some() { p.text } else { p.text_2 };
    let lines = [
        Face::Strong.line_galley(&ctx, title(record), ink, room - 30.0),
        Face::SmallMono.line_galley(&ctx, &record.peer_id.grouped(), p.text_2, room - PAD),
        Face::Small.line_galley(
            &ctx,
            &widgets::format_ago(now, record.last_connected_at),
            if lit { p.text_2 } else { p.text_3 },
            room - PAD,
        ),
    ];
    let total: f32 = lines.iter().map(|g| g.size().y).sum();
    let mut y = drawn.center().y - total / 2.0;
    for line in lines {
        let height = line.size().y;
        ui.painter().galley(pos2(left, y), line, ink);
        y += height;
    }

    if lit {
        connect_hint(ui, p, drawn, ground);
    }

    if response.clicked() {
        out.push(Action::ConnectTo(record.peer_id));
    }
    if star(
        ui,
        p,
        record,
        pos2(drawn.right() - 17.0, drawn.top() + 18.0),
        star_id,
        lit,
    ) {
        out.push(Action::SetFavorite(record.peer_id, !record.favorite));
    }
    focus_ring(ui, &response, drawn, radius::CARD, p.link);
    let response = response.on_hover_cursor(CursorIcon::PointingHand);
    Popup::context_menu(&response)
        .width(MENU_WIDTH)
        .frame(menu_frame(p))
        .show(|ui| menu(ui, p, record, true, out));
}

fn card_ground(ui: &egui::Ui, p: &Palette, rect: Rect, lift: f32, lit: bool) -> Color32 {
    let corner = egui::CornerRadius::same(radius::CARD);
    if lift > 0.0 {
        let mut shadow = p.lift();
        shadow.color = shadow.color.gamma_multiply(lift);
        ui.painter().add(shadow.as_shape(rect, corner));
    } else if !p.is_dark() {
        let rest = egui::Shadow {
            offset: [0, 1],
            blur: 2,
            spread: 0,
            color: Color32::from_rgba_unmultiplied(0x18, 0x26, 0x46, 20),
        };
        ui.painter().add(rest.as_shape(rect, corner));
    }
    let fill = if lit && p.is_dark() {
        p.raised
    } else {
        p.surface
    };
    ui.painter().rect_filled(rect, corner, fill);
    fill
}

/// "Connect", over the end of the line that says when.
fn connect_hint(ui: &egui::Ui, p: &Palette, card: Rect, ground: Color32) {
    let label = Face::SmallStrong.line_galley(ui.ctx(), "Connect", p.link, f32::INFINITY);
    let right = card.right() - 12.0;
    let y = card.bottom() - 21.0;
    let left = right - 16.0 - 4.0 - label.size().x;
    ui.painter().rect_filled(
        Rect::from_min_max(pos2(left - 10.0, y - 9.0), pos2(right, y + 9.0)),
        0.0,
        ground,
    );
    let at = pos2(left, y - label.size().y / 2.0);
    ui.painter().galley(at, label, p.link);
    icon(
        ui.painter(),
        pos2(right - 8.0, y),
        icons::ARROW_RIGHT,
        14.0,
        p.link,
    );
}

/// The favourite star. Shown when it is on, or while its desk is pointed at;
/// always there for the keyboard.
fn star(
    ui: &egui::Ui,
    p: &Palette,
    record: &ConnectionRecord,
    center: egui::Pos2,
    id: egui::Id,
    lit: bool,
) -> bool {
    if !lit && !record.favorite {
        let rect = Rect::from_center_size(center, vec2(28.0, 28.0));
        let response = ui.interact(rect, id, Sense::click());
        response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, star_name(false)));
        return response.clicked();
    }
    let mut button = IconButton::new(icons::STAR, star_name(record.favorite)).size(28.0);
    if record.favorite {
        button = button.filled(p.warn);
    }
    button.show_at(ui, p, center, id).clicked()
}

pub fn star_name(favorite: bool) -> &'static str {
    if favorite {
        "Remove from favourites"
    } else {
        "Add to favourites"
    }
}

/// Everything that can be done with a known desk.
pub fn menu(
    ui: &mut egui::Ui,
    p: &Palette,
    record: &ConnectionRecord,
    from_home: bool,
    out: &mut Vec<Action>,
) {
    let peer = record.peer_id;
    let before = out.len();
    ui.spacing_mut().item_spacing.y = 0.0;
    if MenuRow::new("Connect")
        .icon(icons::ARROW_RIGHT)
        .show(ui, p)
        .clicked()
    {
        out.push(Action::ConnectTo(peer));
    }
    if MenuRow::new(star_name(record.favorite))
        .icon(icons::STAR)
        .show(ui, p)
        .clicked()
    {
        out.push(Action::SetFavorite(peer, !record.favorite));
    }
    if MenuRow::new("Copy ID")
        .icon(icons::COPY)
        .show(ui, p)
        .clicked()
    {
        out.push(Action::CopyId(peer));
    }
    if MenuRow::new("Rename")
        .icon(icons::PENCIL_SIMPLE)
        .show(ui, p)
        .clicked()
    {
        if from_home {
            out.push(Action::Navigate(Route::Desks));
        }
        out.push(Action::OpenDeskForm(DeskForm::Rename(peer)));
    }
    menu_divider(ui, p);
    if MenuRow::new("Remove from list")
        .icon(icons::TRASH)
        .show(ui, p)
        .clicked()
    {
        out.push(Action::RemoveContact(peer));
    }
    if out.len() > before {
        ui.close();
    }
}

/// The hairline between two rows of a list.
pub fn hairline(ui: &egui::Ui, p: &Palette, x: egui::Rangef, y: f32) {
    ui.painter().hline(x, y, Stroke::new(1.0, p.line));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::test_support::{click_in, peer};
    use egui_kittest::kittest::Queryable;

    fn record() -> ConnectionRecord {
        ConnectionRecord {
            peer_id: peer(987_654_321),
            alias: Some("Reception PC".into()),
            last_connected_at: 0,
            favorite: false,
            announced_name: None,
        }
    }

    fn click(label: &str) -> Vec<Action> {
        let state = AppState {
            history: vec![record()],
            ..AppState::default()
        };
        click_in(
            vec2(300.0, 120.0),
            state,
            |ui, state, out| grid(ui, state, state.history.iter(), 1, out),
            |h| h.get_by_label(label).click(),
        )
    }

    #[test]
    fn a_card_calls_its_desk() {
        assert_eq!(
            click("Connect to Reception PC"),
            vec![Action::ConnectTo(peer(987_654_321))]
        );
    }

    #[test]
    fn the_star_on_a_card_does_not_call_it() {
        assert_eq!(
            click("Add to favourites"),
            vec![Action::SetFavorite(peer(987_654_321), true)]
        );
    }

    #[test]
    fn a_blank_name_is_no_name() {
        let blank = ConnectionRecord {
            alias: Some("  ".into()),
            ..record()
        };
        assert_eq!(title(&blank), "Unnamed desk");
        assert_eq!(spoken(&blank), "987 654 321");
    }

    #[test]
    fn a_name_the_user_saved_wins_over_the_one_the_desk_announces() {
        let announced = ConnectionRecord {
            alias: None,
            announced_name: Some("IT-1.OFFICE".into()),
            ..record()
        };
        assert_eq!(title(&announced), "IT-1.OFFICE");
        let both = ConnectionRecord {
            alias: Some("Reception PC".into()),
            ..announced
        };
        assert_eq!(title(&both), "Reception PC");
    }
}
