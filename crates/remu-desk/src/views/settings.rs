//! Everything that can be changed, a section at a time.
//!
//! Every control edits a clone of [`AppState::settings`] and the whole draft is
//! reported once, at the end, if anything moved. That keeps the view pure while
//! still letting a switch feel instant: the widget already drew the new value
//! this frame. Nothing of the draft is in force until it is saved, except the
//! theme, which can only be chosen by looking at it.

use egui::{
    pos2, vec2, Align, Color32, CursorIcon, Id, Layout, Rect, Sense, Stroke, Ui, UiBuilder,
};
use egui::{WidgetInfo, WidgetType};
use egui_phosphor::regular as icons;
use remu_autostart::State;
use remu_notify::Access;
use remu_proto::name::{reads_as_an_id, MAX_NAME_CHARS};
use remu_proto::{AcceptPolicy, Quality, Settings, Theme};

use crate::autostart::Autostart;
use crate::controls::{
    focus_ring, icon, icon_fill, note, radio_dot, segmented, switch, text, text_selectable, Button,
    Field,
};
use crate::mac_setup::{self, Permission};
use crate::state::{Action, AppState, Edit, IdStanding, LinkStatus, Route, Section};
use crate::theme::{ease, motion, radius, space, Face, Palette};
use crate::views;

/// Below this the sections are a row above the page instead of a column.
const NARROW: f32 = 776.0;
const COLUMN: f32 = 212.0;
const WIDEST: f32 = 652.0;
const TOP: f32 = 44.0;
const SAVE_BAR: f32 = 60.0;
/// How far it stands off the bottom of the window.
const SAVE_BAR_UP: f32 = 20.0;
/// Room under the last group, so the save bar never covers a control for good.
const BELOW: f32 = SAVE_BAR + 36.0;

pub fn show(ui: &mut Ui, state: &AppState, out: &mut Vec<Action>) {
    let window = ui.max_rect();
    let narrow = window.width() < NARROW;
    let offered = Section::on(&state.platform);
    let section = if offered.contains(&state.section) {
        state.section
    } else {
        Section::General
    };

    let body = if narrow {
        let mut nav = ui.new_child(UiBuilder::new().max_rect(Rect::from_min_max(
            window.min + vec2(space::PAGE_NARROW, TOP - 4.0),
            pos2(window.right() - space::PAGE_NARROW, window.bottom()),
        )));
        text(&mut nav, Face::Title, state.palette.text, "Settings");
        nav.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
            sections(ui, state, section, false, out);
        });
        let top = nav.min_rect().bottom() + 24.0;
        Rect::from_min_max(
            pos2(window.left() + space::PAGE_NARROW, top),
            pos2(window.right() - space::PAGE_NARROW, window.bottom()),
        )
    } else {
        let mut nav = ui.new_child(UiBuilder::new().max_rect(Rect::from_min_size(
            window.min + vec2(24.0, TOP),
            vec2(COLUMN - 36.0, window.height() - TOP),
        )));
        nav.spacing_mut().item_spacing.y = 2.0;
        nav.horizontal(|ui| {
            ui.add_space(12.0);
            text(ui, Face::Title, state.palette.text, "Settings");
        });
        nav.add_space(14.0);
        sections(&mut nav, state, section, true, out);
        let left = window.left() + COLUMN + 28.0;
        let right = (window.right() - space::PAGE).min(left + WIDEST);
        Rect::from_min_max(pos2(left, window.top()), pos2(right, window.bottom()))
    };

    let mut draft = state.settings.clone();
    ui.scope_builder(UiBuilder::new().max_rect(body), |ui| {
        egui::ScrollArea::vertical()
            // A place of its own for each, so none opens half way down.
            .id_salt(("settings", section.label()))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
                if !narrow {
                    ui.add_space(TOP);
                }
                match section {
                    Section::General => general(ui, state, &mut draft, out),
                    Section::Access => access(ui, state, &mut draft),
                    Section::Picture => picture(ui, state, &mut draft),
                    Section::Files => files(ui, state, &mut draft, out),
                    Section::Network => network(ui, state, &mut draft, out),
                    Section::Permissions => permissions(ui, state, &mut draft, out),
                }
                ui.add_space(BELOW);
            });
    });
    save_bar(ui, state, body, out);

    if draft != state.settings {
        out.push(Action::Edit(Edit::Settings(Box::new(draft))));
    }
}

fn sections(ui: &mut Ui, state: &AppState, showing: Section, fill: bool, out: &mut Vec<Action>) {
    let p = &state.palette;
    for section in Section::on(&state.platform) {
        let label = section.label();
        let on = *section == showing;
        let ink = if on { p.text } else { p.text_2 };
        let words = Face::Body.line_galley(ui.ctx(), label, ink, f32::INFINITY);
        let width = if fill {
            ui.available_width()
        } else {
            words.size().x + 52.0
        };
        let response = ui.allocate_response(vec2(width, 36.0), Sense::click());
        response.widget_info(|| WidgetInfo::selected(WidgetType::SelectableLabel, true, on, label));
        if response.clicked() && !on {
            out.push(Action::ShowSection(*section));
        }
        let rect = response.rect;
        let back = match (on, response.hovered()) {
            (true, _) => p.soft,
            (false, true) => p.raised,
            (false, false) => Color32::TRANSPARENT,
        };
        ui.painter().rect_filled(rect, radius::CONTROL, back);
        let glyph = match section {
            Section::General => icons::SLIDERS_HORIZONTAL,
            Section::Access => icons::SHIELD_CHECK,
            Section::Picture => icons::MONITOR,
            Section::Files => icons::FOLDER,
            Section::Network => icons::GLOBE,
            Section::Permissions => icons::APPLE_LOGO,
        };
        let at = pos2(rect.left() + 21.0, rect.center().y);
        if on {
            icon_fill(ui.painter(), at, glyph, 18.0, p.link);
        } else {
            icon(ui.painter(), at, glyph, 18.0, ink);
        }
        let at = pos2(rect.left() + 40.0, rect.center().y - words.size().y / 2.0);
        ui.painter().galley(at, words, ink);
        if *section == Section::Permissions && mac_setup::anything_missing(&state.permissions) {
            let dot = pos2(rect.right() - 8.0, rect.top() + 8.0);
            ui.painter().circle_filled(dot, 3.0, p.warn);
        }
        focus_ring(ui, &response, rect.shrink(2.0), 6, p.link);
        response.on_hover_cursor(CursorIcon::PointingHand);
    }
}

/// How much of the save bar is up, from none of it to all.
fn save_bar_up(ctx: &egui::Context, state: &AppState) -> f32 {
    let id = Id::new("remu-save-bar");
    ease(ctx, id, state.unsaved(), motion::DIALOG)
}

/// The height at the bottom of the window that the save bar takes, for what
/// else is drawn down there.
pub(super) fn save_bar_room(ctx: &egui::Context, state: &AppState) -> f32 {
    if state.route != Route::Settings {
        return 0.0;
    }
    // A gap of eight between the two.
    (SAVE_BAR_UP + SAVE_BAR + 8.0) * save_bar_up(ctx, state)
}

fn save_bar(ui: &mut Ui, state: &AppState, body: Rect, out: &mut Vec<Action>) {
    let p = &state.palette;
    let t = save_bar_up(ui.ctx(), state);
    if t <= 0.0 {
        return;
    }
    let rect = Rect::from_min_size(
        pos2(
            body.left(),
            body.bottom() - (SAVE_BAR_UP + SAVE_BAR) * t + (1.0 - t) * 4.0,
        ),
        vec2(body.width(), SAVE_BAR),
    );
    // Clicks between the buttons stop here instead of reaching what it covers.
    ui.interact(
        rect,
        Id::new("remu-save-bar-ground"),
        Sense::click_and_drag(),
    );
    let corner = egui::CornerRadius::same(14);
    ui.painter().add(p.float().as_shape(rect, corner));
    ui.painter().rect_filled(rect, corner, p.raised);
    let inside = Rect::from_min_max(rect.min + vec2(20.0, 0.0), rect.max - vec2(12.0, 0.0));
    let mut bar = ui.new_child(
        UiBuilder::new()
            .max_rect(inside)
            .layout(Layout::right_to_left(Align::Center)),
    );
    bar.spacing_mut().item_spacing.x = 8.0;
    if Button::primary("Save").show(&mut bar, p).clicked() {
        out.push(Action::SaveSettings);
    }
    if Button::quiet("Discard").show(&mut bar, p).clicked() {
        out.push(Action::DiscardSettings);
    }
    bar.with_layout(Layout::left_to_right(Align::Center), |ui| {
        text(ui, Face::Body, p.text, "You have unsaved changes");
    });
}

/// The small line under a row's name.
type Hint = Option<(String, Color32)>;

/// Rows on one surface, with a line between them.
struct Group<'a> {
    ui: &'a mut Ui,
    p: &'a Palette,
    first: bool,
}

const ROW_PADDING: egui::Vec2 = vec2(18.0, 14.0);
/// The least width a setting's name and explanation still read well in.
const NARROWEST_WORDS: f32 = 200.0;
/// The height a control takes under its words, the gap included.
const CONTROL_BELOW: f32 = 44.0;

fn group(ui: &mut Ui, p: &Palette, title: &str, add: impl FnOnce(&mut Group<'_>)) {
    text(ui, Face::Heading, p.text, title);
    ui.add_space(12.0);
    egui::Frame::new()
        .fill(p.surface)
        .corner_radius(radius::CARD)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(&mut Group { ui, p, first: true });
        });
    ui.add_space(28.0);
}

impl Group<'_> {
    fn line(&mut self) {
        if !std::mem::take(&mut self.first) {
            let y = self.ui.cursor().top();
            let across = self.ui.max_rect().x_range();
            let line = Stroke::new(1.0, self.p.line);
            self.ui.painter().hline(across, y, line);
        }
    }

    /// A name and what it means on the left, `control` on the right in
    /// `room`. Where that would squeeze the words into a ribbon, the control
    /// goes below them.
    fn row(&mut self, name: &str, hint: Hint, room: f32, control: impl FnOnce(&mut Ui)) {
        self.line();
        let (ui, p) = (&mut *self.ui, self.p);
        let whole = ui.available_width() - 2.0 * ROW_PADDING.x;
        let beside = whole - 20.0 - room;
        let below = beside < NARROWEST_WORDS;
        let width = if below { whole } else { beside };
        let ctx = ui.ctx();
        let name = Face::Body.wrapped_galley(ctx, name, p.text, width);
        let hint = hint.map(|(words, ink)| Face::Small.wrapped_galley(ctx, &words, ink, width));
        let tall = name.size().y + hint.as_ref().map_or(0.0, |h| h.size().y);
        let under = if below { CONTROL_BELOW } else { 0.0 };
        let height = (tall + under + 2.0 * ROW_PADDING.y).max(60.0);
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
        let inside = rect.shrink2(vec2(ROW_PADDING.x, 0.0));

        let words = Rect::from_min_size(
            pos2(inside.left(), rect.center().y - (tall + under) / 2.0),
            vec2(width, tall),
        );
        let mut left = ui.new_child(UiBuilder::new().max_rect(words));
        left.spacing_mut().item_spacing.y = 0.0;
        left.add(egui::Label::new(name).selectable(false));
        if let Some(hint) = hint {
            left.add(egui::Label::new(hint).selectable(false));
        }
        let place = if below {
            let top = pos2(inside.left(), words.bottom() + 8.0);
            Rect::from_min_size(top, vec2(room.min(whole), CONTROL_BELOW - 8.0))
        } else {
            Rect::from_min_max(pos2(inside.right() - room, rect.top()), inside.max)
        };
        let mut right = ui.new_child(
            UiBuilder::new()
                .max_rect(place)
                .layout(Layout::right_to_left(Align::Center)),
        );
        right.spacing_mut().item_spacing.x = 8.0;
        control(&mut right);
    }

    fn switch(&mut self, name: &str, hint: Hint, on: &mut bool) {
        let p = self.p;
        self.row(name, hint, 40.0, |ui| {
            switch(ui, p, name, on, true);
        });
    }

    fn field(&mut self, name: &str, hint: Hint, field: Field<'_>, value: &mut String) {
        const ROOM: f32 = 268.0;
        let p = self.p;
        self.row(name, hint, ROOM, |ui| {
            field.width(ROOM).show(ui, p, value);
        });
    }

    /// One of a few answers to the group's question. All of the row is the
    /// button.
    fn choice<T: PartialEq + Copy>(
        &mut self,
        value: &mut T,
        this: T,
        name: &str,
        hint: (&str, Color32),
    ) {
        self.line();
        let (ui, p) = (&mut *self.ui, self.p);
        let width = ui.available_width() - 2.0 * ROW_PADDING.x - 30.0;
        let label = Face::Body.wrapped_galley(ui.ctx(), name, p.text, width);
        let about = Face::Small.wrapped_galley(ui.ctx(), hint.0, hint.1, width);
        let height = label.size().y + about.size().y + 2.0 * ROW_PADDING.y;
        let response = ui.allocate_response(vec2(ui.available_width(), height), Sense::click());
        if response.clicked() {
            *value = this;
        }
        let on = *value == this;
        let said = format!("{name}. {}", hint.0);
        response.widget_info(|| WidgetInfo::selected(WidgetType::RadioButton, true, on, &said));
        let rect = response.rect;
        let at = rect.min + ROW_PADDING;
        radio_dot(ui.painter(), p, at + vec2(9.0, 10.0), on);
        let below = at.y + label.size().y;
        ui.painter().galley(pos2(at.x + 30.0, at.y), label, p.text);
        ui.painter().galley(pos2(at.x + 30.0, below), about, hint.1);
        focus_ring(ui, &response, rect.shrink(3.0), radius::CONTROL, p.link);
        response.on_hover_cursor(CursorIcon::PointingHand);
    }
}

fn hint(p: &Palette, words: &str) -> Hint {
    Some((words.to_owned(), p.text_2))
}

fn general(ui: &mut Ui, state: &AppState, draft: &mut Settings, out: &mut Vec<Action>) {
    let p = &state.palette;
    group(ui, p, "This desk", |g| {
        let about = if reads_as_an_id(&draft.alias) {
            let warning = "Other desks would take this for an ID, and do not show it.";
            Some((warning.to_owned(), p.warn))
        } else if state.computer_name.is_some() {
            hint(
                p,
                "What other desks see. Leave it empty to go by the computer's own name.",
            )
        } else {
            hint(p, "What other desks see.")
        };
        g.field(
            "Name",
            about,
            Field::new(Id::new("settings-alias"), "Name")
                .hint(state.computer_name.as_deref().unwrap_or("No name")),
            &mut draft.alias,
        );
        if draft.alias.chars().count() > MAX_NAME_CHARS {
            draft.alias = draft.alias.chars().take(MAX_NAME_CHARS).collect();
        }
        g.row("Your ID", id_line(state), 200.0, |ui| {
            if Button::secondary("Copy")
                .name("Copy your ID")
                .enabled(state.my_id.is_some(), "This desk has no ID yet")
                .show(ui, p)
                .clicked()
            {
                out.push(Action::CopyMyId);
            }
            let id = state
                .my_id
                .map_or_else(|| "\u{2014}".to_owned(), |id| id.grouped());
            text_selectable(ui, Face::Mono, p.text, id);
        });
        if let Some(fingerprint) = &state.desk_id.fingerprint {
            g.row(
                "Key fingerprint",
                hint(p, "Read it out to prove that this ID is this computer."),
                230.0,
                |ui| {
                    text_selectable(ui, Face::SmallMono, p.text_2, fingerprint.as_str());
                },
            );
        }
    });
    group(ui, p, "Opening", |g| {
        autostart(g, state, out);
        g.switch(
            "Open with the window minimised",
            hint(
                p,
                "Remu can still be reached. A request brings the window up.",
            ),
            &mut draft.start_minimized,
        );
    });
    group(ui, p, "Controlling another computer", |g| {
        g.switch(
            "Match shortcuts to the other computer",
            hint(p, shortcuts_line(&state.platform)),
            &mut draft.match_shortcuts,
        );
        g.switch(
            "Show the next display at the edge",
            hint(
                p,
                "Pushing the pointer against the edge of the picture shows the display that \
                 stands there.",
            ),
            &mut draft.follow_displays,
        );
    });
    notifications(ui, state, draft, out);
    group(ui, p, "Appearance", |g| {
        g.row("Theme", None, 230.0, |ui| {
            segmented(
                ui,
                p,
                &mut draft.theme,
                &[
                    (Theme::Dark, "Dark"),
                    (Theme::Light, "Light"),
                    (Theme::System, "System"),
                ],
            );
        });
    });
    updates(ui, state, draft, out);
}

fn updates(ui: &mut Ui, state: &AppState, draft: &mut Settings, out: &mut Vec<Action>) {
    let p = &state.palette;
    group(ui, p, "Updates", |g| {
        g.switch(
            "Look for a new version once a day",
            hint(
                p,
                "Asks remu.guardyn.dev, and says nothing about this computer.",
            ),
            &mut draft.check_for_updates,
        );
        let line = views::update::line(&state.update, views::now_ms());
        let ink = if line.warns { p.warn } else { p.text_2 };
        let (label, ask, why_not) = line.button;
        let name = format!("Remu {}", state.version);
        g.row(&name, Some((line.words, ink)), 130.0, |ui| {
            if Button::secondary(label)
                .enabled(why_not.is_none(), why_not.unwrap_or_default())
                .show(ui, p)
                .clicked()
            {
                out.push(Action::Update(ask));
            }
        });
    });
}

/// What matching the shortcuts does from this computer.
fn shortcuts_line(platform: &str) -> &'static str {
    if platform == "macos" {
        "Command acts as Ctrl on Windows and Linux, so Command+C copies there too."
    } else {
        "Ctrl acts as Command on a Mac, so Ctrl+C copies there too. The right Ctrl stays Ctrl."
    }
}

/// Whether the number is this desk's to keep.
fn id_line(state: &AppState) -> Hint {
    let p = &state.palette;
    if let Some(notice) = state.desk_id.notice() {
        return Some((notice.detail, p.warn));
    }
    match state.desk_id.standing {
        IdStanding::Own => hint(
            p,
            "Yours for good on this server. It survives restarts and updates.",
        ),
        IdStanding::Moved { from } => Some((
            format!(
                "New: the previous one, {}, could not be kept. This one is yours for good.",
                from.grouped()
            ),
            p.warn,
        )),
        IdStanding::Borrowed => hint(
            p,
            "This server does not tie IDs to desks, so it may change.",
        ),
        // Both have been said by the notice above.
        IdStanding::Unknown | IdStanding::Temporary | IdStanding::InUseElsewhere => None,
    }
}

/// What is said about something that happens while nobody is looking.
fn notifications(ui: &mut Ui, state: &AppState, draft: &mut Settings, out: &mut Vec<Action>) {
    let p = &state.palette;
    let system = match state.platform.as_str() {
        "macos" => "macOS",
        "windows" => "Windows",
        _ => "This desktop",
    };
    let way_out = "Until then a small window of Remu's own comes up instead.";
    let about = if state.notifications == Access::Unavailable {
        "This computer has nothing to show notifications with, so a small window of Remu's own \
         comes up."
    } else {
        "Messages, files, requests to connect, and sessions that begin or end by themselves."
    };
    group(ui, p, "Notifications", |g| {
        g.switch(
            "Tell me when Remu is behind other windows",
            hint(p, about),
            &mut draft.notify_in_background,
        );
        let blocked = match state.notifications {
            _ if !draft.notify_in_background => None,
            Access::NotAsked => Some((
                format!("{system} has not been asked yet. {way_out}"),
                "Allow",
            )),
            Access::Refused => Some((
                format!("{system} does not let Remu show notifications. {way_out}"),
                "Open settings",
            )),
            Access::Allowed | Access::Unknown | Access::Unavailable => None,
        };
        if let Some((words, label)) = blocked {
            let name = format!("Allowed by {system}");
            g.row(&name, Some((words, p.warn)), 130.0, |ui| {
                if Button::secondary(label)
                    .name("Allow notifications")
                    .show(ui, p)
                    .clicked()
                {
                    out.push(Action::AllowNotifications);
                }
            });
        }
        if draft.notify_in_background {
            g.switch(
                "Show what messages say",
                hint(
                    p,
                    "Off, a notification says who wrote and not what, and no names of files.",
                ),
                &mut draft.notify_previews,
            );
        }
        g.switch(
            "Sound for a new message",
            hint(
                p,
                "A short one, and none while the chat is open in front of you.",
            ),
            &mut draft.notify_sound,
        );
    });
}

const AUTOSTART: &str = "Start Remu when I sign in to this computer";

/// Not part of the draft: the system keeps it, and the switch shows what it
/// says.
fn autostart(g: &mut Group<'_>, state: &AppState, out: &mut Vec<Action>) {
    let p = g.p;
    let mut on = state.autostart == Autostart::Known(State::On);
    let available = matches!(state.autostart, Autostart::Known(_));
    let about = match &state.autostart {
        Autostart::Unavailable(why) => Some((why.clone(), p.warn)),
        Autostart::Known(State::Elsewhere(what)) => Some((
            format!(
                "Another copy is set to start instead: {what}. Switch this on to start this one."
            ),
            p.warn,
        )),
        Autostart::Known(State::SwitchedOff) => Some((
            "Switched off in this computer's own startup settings. Switch it on here to undo that."
                .to_owned(),
            p.warn,
        )),
        Autostart::Known(State::On) if state.platform == "macos" => hint(
            p,
            "macOS can still switch it off, in System Settings, General, Login Items.",
        ),
        Autostart::Known(_) => hint(p, "So that this desk can be reached after a restart."),
    };
    g.row(AUTOSTART, about, 40.0, |ui| {
        if switch(ui, p, AUTOSTART, &mut on, available).changed() {
            out.push(Action::SetAutostart(on));
        }
    });
}

const LOCAL_FIRST: &str = "Pause remote control while I use this computer";

/// Shown off and greyed out where the system never says when it is being used:
/// a switch that is on and does nothing would be worse than none.
fn local_first(g: &mut Group<'_>, state: &AppState, setting: &mut bool) {
    let p = g.p;
    let about = match state.local_input_unseen {
        Some(why) => Some((format!("Not possible here. {why}"), p.text_2)),
        None => hint(
            p,
            "They lose the mouse and keyboard when you touch them, and get them back a second after \
             you stop.",
        ),
    };
    g.row(LOCAL_FIRST, about, 40.0, |ui| {
        if state.local_input_unseen.is_some() {
            switch(ui, p, LOCAL_FIRST, &mut false, false);
        } else {
            switch(ui, p, LOCAL_FIRST, setting, true);
        }
    });
}

fn access(ui: &mut Ui, state: &AppState, draft: &mut Settings) {
    let p = &state.palette;
    group(ui, p, "When someone asks to connect", |g| {
        let policy = &mut draft.accept_policy;
        g.choice(
            policy,
            AcceptPolicy::Prompt,
            "Always ask me",
            ("Nobody gets in until you press Accept.", p.text_2),
        );
        g.choice(
            policy,
            AcceptPolicy::PasswordOrPrompt,
            "Let the right password in, otherwise ask",
            ("For computers you reach when nobody is there.", p.text_2),
        );
        g.choice(
            policy,
            AcceptPolicy::Always,
            "Accept everyone",
            (
                "Anyone who knows this ID can take over this computer.",
                p.warn,
            ),
        );
        let set = !draft.unattended_password.is_empty();
        let about = match draft.accept_policy {
            // Otherwise somebody sets a password, sees it saved, and never
            // learns that the answer above still ignores it.
            AcceptPolicy::Prompt if set => {
                Some(("Not used while Remu always asks.".to_owned(), p.warn))
            }
            AcceptPolicy::PasswordOrPrompt if !set => {
                Some(("Set one, or Remu asks you every time.".to_owned(), p.warn))
            }
            AcceptPolicy::Always if set => {
                Some(("Not needed while everyone is accepted.".to_owned(), p.warn))
            }
            _ => hint(p, "Repeated wrong guesses are refused for a while."),
        };
        g.field(
            "Password",
            about,
            Field::new(Id::new("settings-unattended"), "Password")
                .hint("None")
                .password(),
            &mut draft.unattended_password,
        );
    });
    if !state.secret_backend_is_keychain {
        note(ui, p, |ui| {
            text(
                ui,
                Face::Body,
                p.text,
                "Your password is kept in a private file, because this computer's keychain is \
                 not available.",
            );
        });
        ui.add_space(28.0);
    }
    group(ui, p, "What they can do", |g| {
        g.switch("Use the mouse and keyboard", None, &mut draft.allow_input);
        local_first(g, state, &mut draft.local_input_first);
        g.switch(
            "Share the clipboard",
            hint(
                p,
                "Text, pictures and files copied on one desk can be pasted on the other.",
            ),
            &mut draft.allow_clipboard,
        );
        g.switch(
            "Share this computer's sound",
            hint(
                p,
                "What it plays, such as videos, alerts and calls. Never your microphone.",
            ),
            &mut draft.share_sound,
        );
        g.switch(
            "Send files",
            hint(
                p,
                "You accept each file, unless you let the desk in without asking. Files they copy \
                 and paste are not asked about.",
            ),
            &mut draft.allow_files,
        );
        g.switch(
            "Choose which display they see",
            None,
            &mut draft.allow_display_switch,
        );
    });
}

fn picture(ui: &mut Ui, state: &AppState, draft: &mut Settings) {
    let p = &state.palette;
    group(ui, p, "Picture", |g| {
        let (bitrate, fps) = draft.quality.targets();
        let about = format!("Up to {bitrate} kbps at {fps} fps. Applies to new sessions.");
        g.row(
            "Quality of the screen you share",
            hint(p, &about),
            250.0,
            |ui| {
                segmented(
                    ui,
                    p,
                    &mut draft.quality,
                    &[
                        (Quality::Low, "Low"),
                        (Quality::Balanced, "Balanced"),
                        (Quality::Sharp, "Sharp"),
                    ],
                );
            },
        );
    });
}

fn files(ui: &mut Ui, state: &AppState, draft: &mut Settings, out: &mut Vec<Action>) {
    let p = &state.palette;
    group(ui, p, "Files", |g| {
        g.row(
            "Save received files to",
            hint(p, "Your Downloads folder unless you choose another."),
            368.0,
            |ui| {
                if Button::secondary("Choose\u{2026}").show(ui, p).clicked() {
                    out.push(Action::ChooseDownloadDir);
                }
                Field::new(Id::new("settings-download-dir"), "Save received files to")
                    .hint("Downloads")
                    .width(ui.available_width())
                    .show(ui, p, &mut draft.download_dir);
            },
        );
    });
    text(
        ui,
        Face::Small,
        p.text_2,
        "You accept each file first. A desk that was let in without asking sends files without \
         asking too. Files that are copied on one desk and pasted on the other go where they are \
         pasted.",
    );
}

fn network(ui: &mut Ui, state: &AppState, draft: &mut Settings, out: &mut Vec<Action>) {
    let p = &state.palette;
    group(ui, p, "Server", |g| {
        g.field(
            "Address",
            hint(
                p,
                "Desks find each other through it. Leave it empty for Remu's public server.",
            ),
            Field::new(Id::new("settings-relay-url"), "Server address")
                .hint(remu_proto::settings::DEFAULT_RELAY_URL),
            &mut draft.relay_url,
        );
        g.field(
            "Token",
            hint(
                p,
                "Only for a server of your own that asks for one. Never sent to the public one.",
            ),
            Field::new(Id::new("settings-relay-token"), "Server token")
                .hint("None")
                .password(),
            &mut draft.relay_token,
        );
        let moved = draft.relay_url != state.saved.relay_url
            || draft.relay_token != state.saved.relay_token;
        let (words, ink) = match &state.link {
            LinkStatus::Failed(_) => (state.link.label(), p.bad),
            LinkStatus::Offline => ("Not connected", p.warn),
            LinkStatus::Connecting => ("Connecting\u{2026}", p.text_2),
            _ => ("Connected to the server", p.text_2),
        };
        g.row("Connection", Some((words.to_owned(), ink)), 110.0, |ui| {
            if Button::secondary("Reconnect")
                .name("Reconnect to the server")
                .enabled(!moved, "Save the new address first")
                .show(ui, p)
                .clicked()
            {
                out.push(Action::ReconnectRelay);
            }
        });
    });
    group(ui, p, "Your own TURN server", |g| {
        g.field(
            "Address",
            hint(
                p,
                "Carries sessions across networks that block direct connections. The public \
                 server brings its own.",
            ),
            Field::new(Id::new("settings-turn-url"), "TURN address")
                .hint("turn:turn.example.com:3478"),
            &mut draft.turn.url,
        );
        g.field(
            "User name",
            None,
            Field::new(Id::new("settings-turn-user"), "TURN user name"),
            &mut draft.turn.username,
        );
        g.field(
            "Credential",
            None,
            Field::new(Id::new("settings-turn-credential"), "TURN credential").password(),
            &mut draft.turn.credential,
        );
    });
}

fn permissions(ui: &mut Ui, state: &AppState, draft: &mut Settings, out: &mut Vec<Action>) {
    let p = &state.palette;
    if mac_setup::offers_move(&state.mac_setup) {
        views::mac_setup::move_notice(ui, state, out);
        ui.add_space(28.0);
    }
    group(ui, p, "What macOS lets Remu do", |g| {
        // The same rows as the setup card on Home, so the one-click "Allow"
        // and the steps are identical wherever someone looks.
        for permission in Permission::ALL {
            g.line();
            egui::Frame::new()
                .inner_margin(egui::Margin::symmetric(18, 16))
                .show(g.ui, |ui| {
                    ui.set_width(ui.available_width());
                    views::mac_setup::row(ui, state, permission, out);
                });
        }
        if mac_setup::has_mac_permissions(&state.permissions) {
            g.switch(
                views::mac_setup::AUTO_OPEN_SETTING,
                None,
                &mut draft.mac_setup_auto_open,
            );
        }
    });
    text(
        ui,
        Face::Small,
        p.text_2,
        "Only needed on the Mac whose screen is shared.",
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::test_support::populated;

    const SWITCH: egui::accesskit::Role = egui::accesskit::Role::CheckBox;

    #[test]
    fn draws_against_a_default_and_a_populated_state() {
        for section in Section::on("macos") {
            for mut state in [AppState::default(), populated()] {
                state.section = *section;
                state.platform = "macos".into();
                let mut out = Vec::new();
                egui::__run_test_ui(|ui| show(ui, &state, &mut out));
            }
        }
    }

    #[test]
    fn an_untouched_settings_screen_reports_no_edit() {
        // The draft-and-compare pattern must not report a change every frame,
        // or the runtime would save on every repaint.
        for section in Section::on("macos") {
            let state = on(*section);
            let mut out = Vec::new();
            egui::__run_test_ui(|ui| show(ui, &state, &mut out));
            assert!(out.is_empty(), "{section:?} is not an edit: {out:?}");
        }
    }

    fn on(section: Section) -> AppState {
        AppState {
            section,
            platform: "macos".into(),
            ..AppState::default()
        }
    }

    fn settings_harness(
        state: AppState,
    ) -> egui_kittest::Harness<'static, (AppState, Vec<Action>)> {
        egui_kittest::Harness::builder()
            .with_size(egui::vec2(1100.0, 900.0))
            .build_ui_state(
                |ui, (state, out): &mut (AppState, Vec<Action>)| show(ui, state, out),
                (state, Vec::new()),
            )
    }

    #[test]
    fn settings_asks_for_a_missing_permission_in_one_click() {
        use egui_kittest::kittest::Queryable;
        use remu_input::permissions::PermissionState;
        let mut state = on(Section::Permissions);
        state.permissions.accessibility = PermissionState::Denied;
        let mut harness = settings_harness(state);
        harness.state_mut().1.clear();
        harness.get_by_label("Allow accessibility").click();
        harness.run();
        assert_eq!(
            harness.state().1,
            vec![Action::Allow(Permission::Accessibility)]
        );
    }

    #[test]
    fn the_sign_in_checkbox_shows_the_system_and_asks_it_to_change() {
        use egui_kittest::kittest::Queryable;
        for (state, asked) in [
            (State::Off, true),
            (State::On, false),
            (State::SwitchedOff, true),
            (State::Elsewhere("/old/remu".into()), true),
        ] {
            let mut harness = settings_harness(AppState {
                autostart: Autostart::Known(state),
                ..AppState::default()
            });
            harness.state_mut().1.clear();
            harness.get_by_role_and_label(SWITCH, AUTOSTART).click();
            harness.run();
            assert_eq!(harness.state().1, vec![Action::SetAutostart(asked)]);
        }
    }

    #[test]
    fn a_copy_that_cannot_start_at_sign_in_says_why_and_cannot_be_ticked() {
        use egui_kittest::kittest::Queryable;
        let mut harness = settings_harness(AppState {
            autostart: Autostart::Unavailable("Move Remu to Applications first.".into()),
            ..AppState::default()
        });
        harness.state_mut().1.clear();
        harness.get_by_role_and_label(SWITCH, AUTOSTART).click();
        harness.run();
        assert!(harness.state().1.is_empty());
        assert!(harness
            .query_by_label("Move Remu to Applications first.")
            .is_some());
    }

    #[test]
    fn the_automatic_opening_checkbox_edits_the_setting() {
        use egui_kittest::kittest::Queryable;
        use remu_input::permissions::PermissionState;
        let mut state = on(Section::Permissions);
        state.permissions.screen_recording = PermissionState::Denied;
        state.permissions.accessibility = PermissionState::Granted;
        let mut harness = settings_harness(state);
        harness.state_mut().1.clear();
        harness
            .get_by_role_and_label(SWITCH, views::mac_setup::AUTO_OPEN_SETTING)
            .click();
        harness.run();
        let edited = harness
            .state()
            .1
            .iter()
            .any(|a| matches!(a, Action::Edit(Edit::Settings(s)) if !s.mac_setup_auto_open));
        assert!(edited, "{:?}", harness.state().1);
    }

    #[test]
    fn a_machine_that_needs_no_permission_gets_no_button_for_one() {
        use egui_kittest::kittest::Queryable;
        use remu_input::permissions::PermissionState;
        let mut state = on(Section::Permissions);
        state.permissions.screen_recording = PermissionState::NotRequired;
        state.permissions.accessibility = PermissionState::NotRequired;
        let harness = settings_harness(state);
        assert!(harness.query_by_label("Allow screen recording").is_none());
        assert!(harness.query_by_label("Allow accessibility").is_none());
        assert!(
            harness
                .query_by_label(views::mac_setup::AUTO_OPEN_SETTING)
                .is_none(),
            "Windows and Linux keep the card as it was"
        );
    }

    #[test]
    fn choosing_a_download_folder_asks_the_shell_for_a_picker() {
        use egui_kittest::kittest::Queryable;
        let mut harness = settings_harness(on(Section::Files));
        harness.state_mut().1.clear();
        harness.get_by_label("Choose…").click();
        harness.run();
        let out = &harness.state().1;
        assert_eq!(
            out,
            &vec![Action::ChooseDownloadDir],
            "and no edit: {out:?}"
        );
    }

    fn pressed(state: AppState, label: &str) -> Vec<Action> {
        use egui_kittest::kittest::Queryable;
        let mut harness = settings_harness(state);
        harness.run();
        harness.state_mut().1.clear();
        harness.get_by_label(label).click();
        harness.run();
        harness.state().1.clone()
    }

    #[test]
    fn the_save_bar_is_there_only_while_something_is_unsaved() {
        use egui_kittest::kittest::Queryable;
        let mut harness = settings_harness(AppState::default());
        harness.run();
        assert!(harness.query_by_label("Save").is_none());
        harness.state_mut().0.settings.alias = "Front office".into();
        harness.run();
        assert!(harness.query_by_label("You have unsaved changes").is_some());

        let changed = || {
            let mut state = AppState::default();
            state.settings.allow_input = false;
            state
        };
        assert_eq!(pressed(changed(), "Save"), [Action::SaveSettings]);
        assert_eq!(pressed(changed(), "Discard"), [Action::DiscardSettings]);
    }

    #[test]
    fn every_section_can_be_reached() {
        for section in &Section::on("macos")[1..] {
            assert_eq!(
                pressed(on(Section::General), section.label()),
                [Action::ShowSection(*section)]
            );
        }
        assert!(!Section::on("linux").contains(&Section::Permissions));
    }

    #[test]
    fn who_gets_in_is_chosen_by_the_whole_row() {
        let out = pressed(
            on(Section::Access),
            "Accept everyone. Anyone who knows this ID can take over this computer.",
        );
        assert!(
            out.iter().any(|a| matches!(
                a,
                Action::Edit(Edit::Settings(s)) if s.accept_policy == AcceptPolicy::Always
            )),
            "{out:?}"
        );
    }

    #[test]
    fn the_server_is_not_reconnected_to_before_its_new_address_is_saved() {
        let label = "Reconnect to the server";
        assert_eq!(
            pressed(on(Section::Network), label),
            [Action::ReconnectRelay]
        );
        let mut state = on(Section::Network);
        state.settings.relay_url = "wss://relay.example.com".into();
        assert!(pressed(state, label).is_empty());
    }

    #[test]
    fn a_password_that_is_ignored_says_so() {
        use egui_kittest::kittest::Queryable;
        let mut state = on(Section::Access);
        state.settings.unattended_password = "correct horse".into();
        let harness = settings_harness(state);
        assert!(harness
            .query_by_label("Not used while Remu always asks.")
            .is_some());
    }
}
