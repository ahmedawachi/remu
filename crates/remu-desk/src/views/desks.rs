//! Every known desk, in a list dense enough to work from.

use egui::{pos2, vec2, Id, Key, Layout, Popup, Rect, ScrollArea, Sense, UiBuilder};
use egui_phosphor::regular as icons;
use remu_proto::{ConnectionRecord, PeerId};

use crate::controls::{menu_frame, text, Button, Field, IconButton, MENU_WIDTH};
use crate::screens::{paint_screen, screen_size};
use crate::state::{Action, AppState, DeskForm, Edit};
use crate::theme::{radius, space, Face, Palette};
use crate::views::{appeared, desk_card, now_ms};
use crate::widgets;

const ROW: f32 = 60.0;
const ACTIONS: f32 = 170.0;

/// Below this there is no room for when a desk was last reached.
const NARROW: f32 = 776.0;

pub fn show(ui: &mut egui::Ui, state: &AppState, out: &mut Vec<Action>) {
    let p = &state.palette;
    let narrow = ui.available_width() < NARROW;
    let margin = if narrow {
        space::PAGE_NARROW
    } else {
        space::PAGE
    };
    let page = ui.max_rect().shrink2(vec2(margin, 0.0));
    let mut page_ui = ui.new_child(UiBuilder::new().max_rect(page));
    let ui = &mut page_ui;
    ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
    ui.add_space(40.0);

    header(ui, state, out);
    ui.add_space(20.0);

    // With nothing in the list, adding to it is all there is to do here.
    let form = state
        .desk_form
        .or_else(|| state.history.is_empty().then_some(DeskForm::Add));
    if let Some(form) = form {
        desk_form(ui, state, form, out);
        ui.add_space(20.0);
    }

    let found = matching(state);
    if state.history.is_empty() {
        text(ui, Face::Heading, p.text, "No desks yet");
        ui.add_space(4.0);
        text(
            ui,
            Face::Body,
            p.text_2,
            "Connect to one, or add it here with its ID.",
        );
        return;
    }
    if found.is_empty() {
        text(
            ui,
            Face::Body,
            p.text_2,
            format!("No desk matches '{}'.", state.desk_filter.trim()),
        );
        return;
    }
    list(ui, state, &found, narrow, out);
}

fn header(ui: &mut egui::Ui, state: &AppState, out: &mut Vec<Action>) {
    let p = &state.palette;
    ui.horizontal(|ui| {
        ui.set_height(36.0);
        text(ui, Face::Title, p.text, "Desks");
        ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
            if Button::primary("Add a desk")
                .icon(icons::PLUS)
                .show(ui, p)
                .clicked()
            {
                out.push(Action::OpenDeskForm(DeskForm::Add));
            }
            ui.add_space(8.0);
            let mut filter = state.desk_filter.clone();
            let width = (ui.available_width() - 20.0).clamp(80.0, 260.0);
            let output = Field::new(Id::new("desk-filter"), "Find a desk")
                .hint("Find by name or ID")
                .icon(icons::MAGNIFYING_GLASS)
                .width(width)
                .show(ui, p, &mut filter);
            if output.response.has_focus() && ui.input(|i| i.key_pressed(Key::Escape)) {
                filter.clear();
            }
            if output.response.lost_focus() && ui.input(|i| i.key_pressed(Key::Escape)) {
                filter.clear();
            }
            if filter != state.desk_filter {
                out.push(Action::Edit(Edit::DeskFilter(filter)));
            }
        });
    });
}

/// The desks to list: favourites first, then the one reached last.
fn matching(state: &AppState) -> Vec<&ConnectionRecord> {
    let wanted = state.desk_filter.trim().to_lowercase();
    let digits: String = wanted
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .collect();
    let is_number = !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit());
    let mut found: Vec<_> = state
        .history
        .iter()
        .filter(|record| {
            let named = |name: &Option<String>| {
                name.as_deref()
                    .is_some_and(|n| n.to_lowercase().contains(&wanted))
            };
            wanted.is_empty()
                || named(&record.alias)
                || named(&record.announced_name)
                || (is_number && record.peer_id.to_string().contains(&digits))
        })
        .collect();
    found.sort_by_key(|r| (!r.favorite, std::cmp::Reverse(r.last_connected_at)));
    found
}

/// The row that adds a desk, or gives one another name.
fn desk_form(ui: &mut egui::Ui, state: &AppState, form: DeskForm, out: &mut Vec<Action>) {
    let p = &state.palette;
    let id_field = Id::new("new-desk-id");
    let name_field = Id::new("new-desk-name");
    let parsed = widgets::parse_desk_id(&state.new_contact_id);
    let known = parsed.is_some_and(|id| state.history.iter().any(|r| r.peer_id == id));

    if appeared(ui.ctx(), Id::new(("desk-form", form))) {
        let first = match form {
            DeskForm::Add => id_field,
            DeskForm::Rename(_) => name_field,
        };
        ui.ctx().memory_mut(|m| m.request_focus(first));
    }

    let mut save = false;
    egui::Frame::new()
        .fill(p.surface)
        .corner_radius(radius::CARD)
        .inner_margin(egui::Margin::same(16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let enter = ui.input(|i| i.key_pressed(Key::Enter));
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                let buttons = if state.desk_form.is_some() {
                    170.0
                } else {
                    70.0
                };
                let id_width = 160.0;
                match form {
                    DeskForm::Add => {
                        let mut id = state.new_contact_id.clone();
                        let output = Field::new(id_field, "Desk ID")
                            .hint("000 000 000")
                            .face(Face::Mono)
                            .width(id_width)
                            .show(ui, p, &mut id);
                        if output.response.changed() {
                            out.push(Action::Edit(Edit::NewContactId(id)));
                        }
                        save |= output.response.lost_focus() && enter;
                    }
                    DeskForm::Rename(peer) => {
                        ui.allocate_ui(vec2(110.0, 36.0), |ui| {
                            ui.set_min_width(110.0);
                            text(ui, Face::Mono, p.text_2, peer.grouped());
                        });
                    }
                }
                let mut name = state.new_contact_alias.clone();
                let output = Field::new(name_field, "Name")
                    .hint(match form {
                        DeskForm::Add => "Name (optional)",
                        DeskForm::Rename(_) => "Name",
                    })
                    .width((ui.available_width() - buttons).max(80.0))
                    .show(ui, p, &mut name);
                if output.response.changed() {
                    out.push(Action::Edit(Edit::NewContactAlias(name)));
                }
                save |= output.response.lost_focus() && enter;
                let (label, ready) = match form {
                    DeskForm::Add => ("Add", parsed.is_some()),
                    DeskForm::Rename(_) => ("Save name", true),
                };
                if Button::primary(label)
                    .enabled(ready, "Type the nine digits of a desk ID first")
                    .show(ui, p)
                    .clicked()
                {
                    save = true;
                }
                save &= ready;
                if state.desk_form.is_some() && Button::quiet("Cancel").show(ui, p).clicked() {
                    out.push(Action::CloseDeskForm);
                }
            });
            let note = if form != DeskForm::Add {
                None
            } else if known {
                Some(("Already in your desks. This changes its name.", p.text_2))
            } else if parsed.is_none() && state.new_contact_id.trim().len() > 11 {
                Some(("A desk ID is nine digits.", p.bad))
            } else {
                None
            };
            if let Some((note, ink)) = note {
                ui.add_space(8.0);
                text(ui, Face::Small, ink, note);
            }
        });
    if save {
        out.push(Action::AddContact);
    } else if state.desk_form.is_some()
        && ui.input(|i| i.key_pressed(Key::Escape))
        && !Popup::is_any_open(ui.ctx())
    {
        out.push(Action::CloseDeskForm);
    }
}

/// Where the columns start, across a row.
struct Columns {
    name: f32,
    id: f32,
    when: Option<f32>,
    actions: f32,
}

impl Columns {
    fn of(row: Rect, narrow: bool) -> Self {
        let name = row.left() + 12.0 + 44.0 + 16.0;
        let actions = row.right() - 8.0 - ACTIONS;
        let room = actions - name;
        if narrow {
            return Self {
                name,
                id: name + room * 0.58,
                when: None,
                actions,
            };
        }
        Self {
            name,
            id: name + room * 0.42,
            when: Some(name + room * 0.71),
            actions,
        }
    }
}

fn list(
    ui: &mut egui::Ui,
    state: &AppState,
    found: &[&ConnectionRecord],
    narrow: bool,
    out: &mut Vec<Action>,
) {
    let p = &state.palette;
    let (head, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
    let columns = Columns::of(head, narrow);
    for (x, title) in [
        (Some(columns.name), "Name"),
        (Some(columns.id), "ID"),
        (columns.when, "Last connected"),
    ] {
        if let Some(x) = x {
            let galley = Face::Small.line_galley(ui.ctx(), title, p.text_3, f32::INFINITY);
            ui.painter().galley(pos2(x, head.top()), galley, p.text_3);
        }
    }
    desk_card::hairline(ui, p, head.x_range(), head.bottom() - 1.0);
    ui.add_space(4.0);

    let now = now_ms();
    ScrollArea::vertical()
        .auto_shrink([false, false])
        .show_rows(ui, ROW, found.len(), |ui, range| {
            for record in &found[range] {
                ui.push_id(record.peer_id, |ui| row(ui, p, record, narrow, now, out));
            }
        });
}

fn row(
    ui: &mut egui::Ui,
    p: &Palette,
    record: &ConnectionRecord,
    narrow: bool,
    now: u64,
    out: &mut Vec<Action>,
) {
    let ctx = ui.ctx().clone();
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::CLICK);
    let columns = Columns::of(rect, narrow);

    // The buttons at the end show for the pointer and for the keyboard, which
    // gets to them with Tab whether or not they are showing yet.
    let menu_id = ui.id().with("desk-menu");
    let held = ui.id().with("held");
    let was_held = ctx.data(|d| d.get_temp::<bool>(held)).unwrap_or(false);
    // Rows touch, and a pointer on the seam is in both.
    let pointed = response.contains_pointer()
        && ctx
            .pointer_hover_pos()
            .is_some_and(|at| at.y < rect.bottom());
    let lit = pointed || was_held || Popup::is_id_open(&ctx, menu_id);
    if lit {
        ui.painter().rect_filled(rect, radius::LARGE, p.surface);
    }

    let size = screen_size(44.0);
    let screen = Rect::from_min_size(
        pos2(rect.left() + 12.0, rect.center().y - size.y / 2.0),
        size,
    );
    let shown = desk_card::shown_name(record);
    paint_screen(
        ui.painter(),
        screen,
        Some(record.peer_id),
        shown.unwrap_or_default(),
    );
    let cell = |face: Face, x: f32, width: f32, words: &str, ink| {
        let galley = face.line_galley(&ctx, words, ink, width - 12.0);
        let at = pos2(x, rect.center().y - galley.size().y / 2.0);
        ui.painter().galley(at, galley, ink);
    };
    let ink = if shown.is_some() { p.text } else { p.text_2 };
    cell(
        Face::Strong,
        columns.name,
        columns.id - columns.name,
        desk_card::title(record),
        ink,
    );
    cell(
        Face::SmallMono,
        columns.id,
        columns.when.unwrap_or(columns.actions) - columns.id,
        &record.peer_id.grouped(),
        p.text_2,
    );
    if let Some(when) = columns.when {
        cell(
            Face::Small,
            when,
            columns.actions - when,
            &widgets::format_ago(now, record.last_connected_at),
            p.text_2,
        );
    }

    let area = Rect::from_min_max(pos2(columns.actions, rect.top()), rect.max - vec2(8.0, 0.0));
    let mut actions = ui.new_child(
        UiBuilder::new()
            .max_rect(area)
            .layout(Layout::right_to_left(egui::Align::Center)),
    );
    actions.spacing_mut().item_spacing.x = 4.0;
    let held_now = row_actions(&mut actions, p, record, lit, menu_id, out);
    if held_now != was_held {
        ctx.data_mut(|d| d.insert_temp(held, held_now));
        ctx.request_repaint();
    }

    if response.double_clicked() {
        out.push(Action::ConnectTo(record.peer_id));
    }
    Popup::context_menu(&response)
        .width(MENU_WIDTH)
        .frame(menu_frame(p))
        .show(|ui| desk_card::menu(ui, p, record, false, out));
}

/// Returns whether the keyboard is on one of them.
fn row_actions(
    ui: &mut egui::Ui,
    p: &Palette,
    record: &ConnectionRecord,
    lit: bool,
    menu_id: Id,
    out: &mut Vec<Action>,
) -> bool {
    let quiet = if lit { 1.0 } else { 0.0 };
    let name = desk_card::spoken(record);
    ui.scope(|ui| {
        ui.multiply_opacity(quiet);
        let more_name = format!("More for {name}");
        let more = IconButton::new(icons::DOTS_THREE, &more_name).show(ui, p);
        Popup::menu(&more)
            .id(menu_id)
            .width(MENU_WIDTH)
            .frame(menu_frame(p))
            .show(|ui| desk_card::menu(ui, p, record, false, out));
        let connect_name = format!("Connect to {name}");
        let connect = Button::secondary("Connect").name(&connect_name).show(ui, p);
        if connect.clicked() {
            out.push(Action::ConnectTo(record.peer_id));
        }
        let star = ui
            .scope(|ui| {
                if record.favorite {
                    ui.set_opacity(1.0);
                }
                let mut star = IconButton::new(icons::STAR, desk_card::star_name(record.favorite));
                if record.favorite {
                    star = star.filled(p.warn);
                }
                star.show(ui, p)
            })
            .inner;
        if star.clicked() {
            out.push(Action::SetFavorite(record.peer_id, !record.favorite));
        }
        more.has_focus() || connect.has_focus() || star.has_focus()
    })
    .inner
}

/// The desk a rename is about, as the form starts out.
pub fn current_name(state: &AppState, peer: PeerId) -> String {
    state.called(peer).unwrap_or_default().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::test_support::{click_in, peer, populated};
    use egui_kittest::kittest::Queryable;

    const WINDOW: egui::Vec2 = vec2(1096.0, 600.0);

    #[test]
    fn draws_against_a_default_and_a_populated_state() {
        for state in [AppState::default(), populated()] {
            for size in [WINDOW, vec2(560.0, 500.0)] {
                let state = state_with(&state, None);
                click_in(size, state, show, |_| {});
            }
        }
    }

    /// A copy of the parts of a state this screen reads.
    fn state_with(from: &AppState, form: Option<DeskForm>) -> AppState {
        AppState {
            history: from.history.clone(),
            desk_form: form,
            ..AppState::default()
        }
    }

    #[test]
    fn a_desk_is_found_by_its_name_or_its_number_however_it_is_typed() {
        let mut state = populated();
        for (typed, hits) in [
            ("", 2),
            ("reception", 1),
            ("987 654", 1),
            ("987-654-321", 1),
            ("333", 1),
            ("warehouse", 0),
        ] {
            state.desk_filter = typed.into();
            assert_eq!(matching(&state).len(), hits, "{typed}");
        }
    }

    #[test]
    fn favourites_are_listed_first() {
        let mut state = populated();
        state.history.reverse();
        assert!(matching(&state)[0].favorite);
    }

    #[test]
    fn the_buttons_of_a_row_do_what_they_say_even_before_they_are_seen() {
        let press = |label: &'static str| {
            click_in(WINDOW, state_with(&populated(), None), show, move |h| {
                h.get_by_label(label).click();
            })
        };
        assert_eq!(
            press("Connect to Reception PC"),
            vec![Action::ConnectTo(peer(987_654_321))]
        );
        assert_eq!(
            press("Remove from favourites"),
            vec![Action::SetFavorite(peer(987_654_321), false)]
        );
    }

    #[test]
    fn a_name_can_be_saved_without_making_the_desk_a_favourite() {
        let desk = peer(111_222_333);
        let mut state = state_with(&populated(), Some(DeskForm::Rename(desk)));
        state.new_contact_alias = "Warehouse".into();
        let out = click_in(WINDOW, state, show, |h| {
            h.get_by_label("Save name").click();
        });
        assert_eq!(out, vec![Action::AddContact]);
    }

    #[test]
    fn adding_a_desk_that_is_already_known_says_so() {
        let mut state = state_with(&populated(), Some(DeskForm::Add));
        state.new_contact_id = "987 654 321".into();
        click_in(WINDOW, state, show, |h| {
            assert!(h
                .query_by_label("Already in your desks. This changes its name.")
                .is_some());
        });
    }

    #[test]
    fn an_empty_list_offers_the_way_to_fill_it() {
        click_in(WINDOW, AppState::default(), show, |h| {
            assert!(h.query_by_label("No desks yet").is_some());
            assert!(h.query_by_label("Add").is_some());
        });
    }
}
