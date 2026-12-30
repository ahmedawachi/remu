//! Files and chat, at the side of a session whichever end of it this is.

use egui::{pos2, vec2, Align, Color32, CornerRadius, Id, Label, Layout, Rect, Stroke, Ui};
use egui_phosphor::regular as icons;

use crate::clock::time_of_day;
use crate::controls::{inline_icon, text, tip, Button, Field, IconButton};
use crate::state::{
    Action, AppState, ChatLine, Edit, SessionUi, SidePanel, TransferPhase, TransferRow,
};
use crate::theme::{radius, Face, Palette};
use crate::views::session::{can_send_files, PANEL_WIDTH};
use crate::views::{appeared, now_ms};
use crate::widgets;

const PADDING: f32 = 16.0;
/// How far down a panel starts where it lies over the picture, clear of the
/// toolbar.
const FLOATS_FROM: f32 = 96.0;

/// The open panel, filling `rect`.
pub(super) fn show(
    ui: &mut Ui,
    p: &Palette,
    state: &AppState,
    session: &SessionUi,
    rect: Rect,
    out: &mut Vec<Action>,
) {
    ui.painter().rect_filled(rect, 0.0, p.surface);
    content(ui, p, state, session, rect, out);
}

/// The open panel over the picture, for a window too narrow to give it room
/// of its own.
pub(super) fn float(
    ctx: &egui::Context,
    p: &Palette,
    state: &AppState,
    session: &SessionUi,
    window: Rect,
    out: &mut Vec<Action>,
) {
    let rect = Rect::from_min_max(
        pos2(window.right() - PANEL_WIDTH, window.top() + FLOATS_FROM),
        window.max,
    );
    egui::Area::new(Id::new("remu-floating-panel"))
        .order(egui::Order::Middle)
        .fixed_pos(rect.min)
        .constrain(false)
        .show(ctx, |ui| {
            ui.allocate_rect(rect, egui::Sense::hover());
            let corner = CornerRadius {
                nw: 14,
                ..CornerRadius::ZERO
            };
            ui.painter().add(p.float().as_shape(rect, corner));
            ui.painter().rect_filled(rect, corner, p.surface);
            content(ui, p, state, session, rect, out);
        });
}

fn content(
    ui: &mut Ui,
    p: &Palette,
    state: &AppState,
    session: &SessionUi,
    rect: Rect,
    out: &mut Vec<Action>,
) {
    ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(rect.shrink(PADDING))
            .layout(Layout::top_down(Align::Min)),
        |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            match session.panel {
                SidePanel::Files => files(ui, p, session, out),
                SidePanel::Chat => chat(ui, p, state.utc_offset, session, out),
                SidePanel::None => {}
            }
        },
    );
}

fn heading(ui: &mut Ui, p: &Palette, title: &str, close: &str, out: &mut Vec<Action>) {
    ui.allocate_ui_with_layout(
        vec2(ui.available_width(), 32.0),
        Layout::right_to_left(Align::Center),
        |ui| {
            if IconButton::new(icons::X, close).show(ui, p).clicked() {
                out.push(Action::SetPanel(SidePanel::None));
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                text(ui, Face::Heading, p.text, title);
            });
        },
    );
    ui.add_space(12.0);
}

fn divider(ui: &mut Ui, p: &Palette) {
    let y = ui.cursor().top();
    ui.painter()
        .hline(ui.max_rect().x_range(), y, Stroke::new(1.0, p.line));
    ui.add_space(1.0);
}

fn files(ui: &mut Ui, p: &Palette, session: &SessionUi, out: &mut Vec<Action>) {
    heading(ui, p, "Files", "Close files", out);
    let sendable = can_send_files(session);
    let send = Button::secondary("Send files")
        .icon(icons::FILE_ARROW_UP)
        .width(ui.available_width())
        .enabled(sendable.is_ok(), sendable.err().unwrap_or_default())
        .show(ui, p);
    if send.clicked() {
        out.push(Action::PickFiles);
    }
    ui.add_space(8.0);
    match sendable {
        Ok(()) => text(
            ui,
            Face::Small,
            p.text_3,
            if session.role_is_controller {
                "Or drop them on this window, or copy them here and paste there."
            } else {
                "Or drop files anywhere on this window."
            },
        ),
        Err(why) => text(ui, Face::Small, p.warn, why),
    };
    ui.add_space(14.0);
    divider(ui, p);

    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            if session.transfers.is_empty() {
                ui.add_space(14.0);
                text(ui, Face::Body, p.text_2, "No files yet.");
            }
            // Newest first, so an offer that just arrived is on top.
            for (index, row) in session.transfers.iter().rev().enumerate() {
                if index > 0 {
                    divider(ui, p);
                }
                transfer(ui, p, session, row, out);
            }
        });
}

fn transfer(
    ui: &mut Ui,
    p: &Palette,
    session: &SessionUi,
    row: &TransferRow,
    out: &mut Vec<Action>,
) {
    ui.add_space(12.0);
    let remote = session.remote_label();
    let actions = row_actions(row);
    let cancel = actions.iter().find(|(label, _)| *label == "Cancel");
    ui.allocate_ui_with_layout(
        vec2(ui.available_width(), 28.0),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let done = matches!(
                row.phase,
                TransferPhase::Saved(_)
                    | TransferPhase::Sent
                    | TransferPhase::Landed { .. }
                    | TransferPhase::OnClipboard
            );
            let glyph = match (done, row.outgoing) {
                (true, _) => icons::CHECK_CIRCLE,
                (false, true) => icons::ARROW_UP,
                (false, false) => icons::ARROW_DOWN,
            };
            let ink = if done { p.ok } else { p.text_2 };
            let way = if row.outgoing {
                format!("To {remote}")
            } else {
                format!("From {remote}")
            };
            tip(inline_icon(ui, glyph, 18.0, ink, done), way);
            let room = ui.available_width() - if cancel.is_some() { 40.0 } else { 0.0 };
            let name = elide_middle(ui.ctx(), Face::Strong, &row.name, room);
            let whole = name == row.name;
            let shown = text(ui, Face::Strong, p.text, name);
            if !whole {
                tip(shown, row.name.as_str());
            }
            if let Some((label, action)) = cancel {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if IconButton::new(icons::X, label)
                        .size(28.0)
                        .show(ui, p)
                        .clicked()
                    {
                        out.push(action.clone());
                    }
                });
            }
        },
    );

    if matches!(row.phase, TransferPhase::Accepted | TransferPhase::Active) {
        ui.add_space(6.0);
        let (rect, response) =
            ui.allocate_exact_size(vec2(ui.available_width(), 4.0), egui::Sense::hover());
        let part = row.fraction();
        response.widget_info(|| {
            let mut info = egui::WidgetInfo::new(egui::WidgetType::ProgressIndicator);
            info.value = Some(f64::from(part));
            info
        });
        ui.painter().rect_filled(rect, 2.0, p.raised);
        let mut done = rect;
        done.set_width(rect.width() * part);
        ui.painter().rect_filled(done, 2.0, p.blue);
        ui.add_space(6.0);
    } else {
        ui.add_space(2.0);
    }

    let ink = if row.phase.is_failure() {
        p.bad
    } else {
        p.text_2
    };
    let status = text(ui, Face::Small, ink, transfer_line(row, &remote));
    if let TransferPhase::Saved(path) = &row.phase {
        tip(status, path.display().to_string());
    }

    if cancel.is_none() && !actions.is_empty() {
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            for (label, action) in actions {
                let button = if matches!(action, Action::AcceptFile(_)) {
                    Button::primary(label)
                } else {
                    Button::secondary(label)
                };
                if button.show(ui, p).clicked() {
                    out.push(action);
                }
            }
        });
    }
    ui.add_space(12.0);
}

/// The line under a file's name.
fn transfer_line(row: &TransferRow, remote: &str) -> String {
    let size = widgets::format_bytes(row.size);
    match &row.phase {
        TransferPhase::Offered => format!("{remote} wants to send you this, {size}"),
        TransferPhase::Active => format!(
            "{} of {size}, {}",
            widgets::format_bytes(row.transferred),
            row.status_text(remote)
        ),
        TransferPhase::Saved(path) => {
            let named = |part: Option<&std::ffi::OsStr>| {
                part.map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            };
            let folder = named(path.parent().and_then(|folder| folder.file_name()));
            let file = named(path.file_name());
            if folder.is_empty() {
                format!("{size}, {}", row.status_text(remote))
            } else if file == row.name {
                format!("{size}, saved in {folder}")
            } else {
                format!("{size}, saved in {folder} as {file}")
            }
        }
        TransferPhase::Landed { folder, name } if *name == row.name => {
            format!("{size}, saved in {folder} there")
        }
        TransferPhase::Landed { folder, name } => {
            format!("{size}, saved in {folder} there as {name}")
        }
        TransferPhase::Failed(_) => sentence(&row.status_text(remote)),
        _ => format!("{size}, {}", row.status_text(remote)),
    }
}

fn sentence(words: &str) -> String {
    let mut letters = words.chars();
    letters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(letters).collect()
    })
}

/// Cuts the middle out of a name that is too long, because how a file's name
/// ends says what it is.
fn elide_middle(ctx: &egui::Context, face: Face, name: &str, room: f32) -> String {
    let width = |s: &str| {
        face.line_galley(ctx, s, Color32::WHITE, f32::INFINITY)
            .size()
            .x
    };
    if width(name) <= room {
        return name.to_owned();
    }
    let letters: Vec<char> = name.chars().collect();
    let cut = |kept: usize| -> String {
        let tail = (kept / 2).min(12);
        letters[..kept - tail]
            .iter()
            .chain(std::iter::once(&'\u{2026}'))
            .chain(&letters[letters.len() - tail..])
            .collect()
    };
    let (mut fits, mut too_long) = (0, letters.len());
    while fits + 1 < too_long {
        let middle = (fits + too_long) / 2;
        if width(&cut(middle)) <= room {
            fits = middle;
        } else {
            too_long = middle;
        }
    }
    cut(fits)
}

/// The buttons a row offers, in the order they are drawn.
fn row_actions(row: &TransferRow) -> Vec<(&'static str, Action)> {
    let id = row.transfer_id;
    match &row.phase {
        TransferPhase::Saved(path) => {
            vec![("Show in folder", Action::ShowInFolder(path.clone()))]
        }
        TransferPhase::Offered if !row.outgoing => vec![
            ("Accept", Action::AcceptFile(id)),
            ("Decline", Action::DeclineFile(id)),
        ],
        TransferPhase::Queued
        | TransferPhase::Waiting
        | TransferPhase::Accepted
        | TransferPhase::Active => vec![("Cancel", Action::CancelTransfer(id))],
        _ => Vec::new(),
    }
}

fn chat(ui: &mut Ui, p: &Palette, utc_offset: i32, session: &SessionUi, out: &mut Vec<Action>) {
    const FIELD: f32 = 36.0;
    let remote = session.remote_label();
    heading(ui, p, "Chat", "Close chat", out);

    // The keyboard is here from the moment the panel opens, which nobody would
    // guess from a picture that still looks live.
    let told = session.role_is_controller && !session.view_only;
    let below = FIELD + 12.0 + if told { 26.0 } else { 0.0 };
    let height = (ui.available_height() - below).max(60.0);
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .stick_to_bottom(true)
        .max_height(height)
        .show(ui, |ui| {
            if session.chat.is_empty() {
                let words = format!("Messages go only to {remote}.");
                text(ui, Face::Body, p.text_2, words);
            }
            messages(ui, p, session, utc_offset, height);
        });
    ui.add_space(12.0);

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let id = Id::new("remu-chat-draft");
        let mut draft = session.chat_draft.clone();
        let hint = if session.channels_open {
            format!("Message {remote}")
        } else {
            "Available once connected".to_owned()
        };
        let field = Field::new(id, "Message")
            .hint(&hint)
            .width(ui.available_width() - 44.0)
            .enabled(session.channels_open)
            .show(ui, p, &mut draft);
        if appeared(ui.ctx(), id) && session.channels_open {
            field.response.request_focus();
        }
        if draft != session.chat_draft {
            out.push(Action::Edit(Edit::ChatDraft(draft)));
        }
        let entered = field.response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if entered {
            field.response.request_focus();
        }
        let message = session.chat_draft.trim();
        let why = if session.channels_open {
            "Nothing to send yet"
        } else {
            "Available once connected"
        };
        let send = IconButton::new(icons::PAPER_PLANE_RIGHT, "Send")
            .size(FIELD)
            .enabled(session.channels_open && !message.is_empty(), why)
            .show(ui, p);
        let sendable = session.channels_open && !message.is_empty();
        if sendable && (entered || send.clicked()) {
            field.response.request_focus();
            out.push(Action::SendChat(message.to_owned()));
        }
    });
    if told {
        ui.add_space(8.0);
        text(
            ui,
            Face::Small,
            p.text_3,
            "Click the other screen to type there again.",
        );
    }
}

/// Messages this close together, in milliseconds, are one turn of the
/// conversation.
const TURN: u64 = 5 * 60 * 1_000;

/// Whether a line begins a turn, which is said who and when above it.
fn begins_a_turn(lines: &[ChatLine], index: usize) -> bool {
    let line = &lines[index];
    match index.checked_sub(1).and_then(|before| lines.get(before)) {
        None => true,
        Some(before) => before.mine != line.mine || line.at.saturating_sub(before.at) > TURN,
    }
}

/// The messages, sitting on the bottom of `height` until there are enough of
/// them to scroll.
fn messages(ui: &mut Ui, p: &Palette, session: &SessionUi, utc_offset: i32, height: f32) {
    const PAD: egui::Vec2 = vec2(12.0, 8.0);
    const HEAD: f32 = 22.0;
    let lines = &session.chat;
    let remote = session.remote_label();
    let width = ui.available_width();
    let widest = (width * 0.78).floor() - 2.0 * PAD.x;
    let gap = |index: usize| match (index, begins_a_turn(lines, index)) {
        (0, _) => HEAD,
        (_, true) => 14.0 + HEAD,
        (_, false) => 4.0,
    };
    let drawn: Vec<_> = lines
        .iter()
        .map(|line| {
            let ink = if line.mine { Color32::WHITE } else { p.text };
            Face::Body.wrapped_galley(ui.ctx(), &line.text, ink, widest)
        })
        .collect();
    let total: f32 = drawn
        .iter()
        .enumerate()
        .map(|(index, galley)| gap(index) + galley.size().y + 2.0 * PAD.y)
        .sum();
    ui.add_space((height - total).max(0.0));

    let now = now_ms();
    for (index, (line, galley)) in lines.iter().zip(drawn).enumerate() {
        ui.add_space(gap(index));
        if begins_a_turn(lines, index) {
            let who = if line.mine { "You" } else { &remote };
            let below = ui.cursor().top();
            let row = Rect::from_min_max(
                pos2(ui.max_rect().left(), below - HEAD),
                pos2(ui.max_rect().left() + width, below),
            );
            turn_head(
                ui,
                p,
                who,
                &time_of_day(line.at, utc_offset),
                line.mine,
                row,
            );
        }
        let size = galley.size() + 2.0 * PAD;
        let (row, _) = ui.allocate_exact_size(vec2(width, size.y), egui::Sense::hover());
        let left = if line.mine {
            row.right() - size.x
        } else {
            row.left()
        };
        let bubble = Rect::from_min_size(pos2(left, row.top()), size);
        let fill = if line.mine { p.blue } else { p.raised };
        ui.painter().rect_filled(bubble, radius::CARD, fill);
        let inside = egui::UiBuilder::new().max_rect(bubble.shrink2(PAD));
        // A child, which leaves the place for the next one where the row put it.
        let mut child = ui.new_child(inside);
        if line.mine {
            // The usual selection is the colour of the bubble.
            child.visuals_mut().selection.bg_fill = p.blue_pressed;
        }
        let said = child.add(Label::new(galley).selectable(true));
        let at = time_of_day(line.at, utc_offset);
        let ago = widgets::format_ago(now, line.at).to_lowercase();
        tip(said, format!("{at}, {ago}"));
    }
}

/// Who wrote what follows, and when, on the side it stands on.
fn turn_head(ui: &mut Ui, p: &Palette, who: &str, at: &str, mine: bool, row: Rect) {
    let ctx = ui.ctx();
    let time = Face::Small.line_galley(ctx, at, p.text_3, f32::INFINITY);
    let room = row.width() - time.size().x - 8.0;
    let name = Face::SmallStrong.line_galley(ctx, who, p.text_2, room);
    let width = name.size().x + 8.0 + time.size().x;
    let left = if mine {
        row.right() - width
    } else {
        row.left()
    };
    let spoken = format!("{who}, {at}");
    let place = Rect::from_min_size(pos2(left, row.top()), vec2(width, row.height()));
    let heard = ui.interact(
        place,
        ui.id().with(("turn", row.top() as i64)),
        egui::Sense::hover(),
    );
    heard.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, &spoken));
    let painter = ui.painter();
    let below = left + name.size().x + 8.0;
    painter.galley(pos2(left, row.top()), name, p.text_2);
    painter.galley(pos2(below, row.top()), time, p.text_3);
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use remu_proto::TransferError;
    use uuid::Uuid;

    use super::*;
    use crate::state::TransferFailure;
    use crate::views::test_support::{click_in, peer};
    use egui_kittest::kittest::Queryable;

    fn row(phase: TransferPhase, outgoing: bool) -> TransferRow {
        TransferRow {
            transfer_id: Uuid::from_u128(42),
            name: "report.pdf".into(),
            size: 2_048,
            transferred: 1_024,
            outgoing,
            phase,
        }
    }

    #[test]
    fn each_row_offers_exactly_the_buttons_its_phase_allows() {
        let id = Uuid::from_u128(42);
        assert_eq!(
            row_actions(&row(TransferPhase::Offered, false)),
            vec![
                ("Accept", Action::AcceptFile(id)),
                ("Decline", Action::DeclineFile(id))
            ]
        );
        for phase in [
            TransferPhase::Queued,
            TransferPhase::Waiting,
            TransferPhase::Accepted,
            TransferPhase::Active,
        ] {
            assert_eq!(
                row_actions(&row(phase.clone(), true)),
                vec![("Cancel", Action::CancelTransfer(id))],
                "{phase:?}"
            );
        }
        let saved = PathBuf::from("/tmp/report.pdf");
        assert_eq!(
            row_actions(&row(TransferPhase::Saved(saved.clone()), false)),
            vec![("Show in folder", Action::ShowInFolder(saved))]
        );
        for phase in [
            TransferPhase::Sent,
            TransferPhase::Landed {
                folder: "Downloads".into(),
                name: "report.pdf".into(),
            },
            TransferPhase::OnClipboard,
            TransferPhase::Declined,
            TransferPhase::Cancelled { by_peer: true },
            TransferPhase::Failed(TransferFailure::Peer(TransferError::Declined)),
        ] {
            assert!(
                row_actions(&row(phase.clone(), false)).is_empty(),
                "{phase:?}"
            );
        }
        assert!(
            row_actions(&row(TransferPhase::Offered, true)).is_empty(),
            "this desk cannot accept its own file"
        );
    }

    #[test]
    fn the_line_under_a_name_says_where_the_file_stands() {
        let line = |phase, outgoing| transfer_line(&row(phase, outgoing), "Reception PC");
        assert_eq!(
            line(TransferPhase::Offered, false),
            format!(
                "Reception PC wants to send you this, {}",
                widgets::format_bytes(2_048)
            )
        );
        let saved = |path: &str| line(TransferPhase::Saved(PathBuf::from(path)), false);
        assert!(saved("/home/ana/Downloads/report.pdf").ends_with("saved in Downloads"));
        assert!(saved("/home/ana/Downloads/report (2).pdf")
            .ends_with("saved in Downloads as report (2).pdf"));
        let declined = TransferPhase::Failed(TransferFailure::Peer(TransferError::Declined));
        assert_eq!(line(declined, true), "Declined by Reception PC");
    }

    fn line(mine: bool, at: u64) -> ChatLine {
        ChatLine {
            mine,
            text: "hello".into(),
            at,
        }
    }

    #[test]
    fn a_turn_ends_when_the_other_side_writes_or_after_a_while() {
        let minute = 60_000;
        let lines = [
            line(false, 0),
            line(false, minute),
            line(true, minute + 1),
            line(true, 2 * minute),
            line(true, 9 * minute),
        ];
        let begins: Vec<bool> = (0..lines.len()).map(|n| begins_a_turn(&lines, n)).collect();
        assert_eq!(begins, [true, false, true, false, true]);
        // A clock set back in between must not make a turn of every line.
        assert!(!begins_a_turn(&[line(true, 9 * minute), line(true, 0)], 1));
    }

    #[test]
    fn the_chat_says_who_wrote_and_when() {
        let mut session = SessionUi::new(peer(987_654_321), true);
        session.channels_open = true;
        session.claims = Some("IT-1.OFFICE".into());
        session.panel = SidePanel::Chat;
        session.chat = vec![
            line(false, 1_700_000_000_000),
            line(true, 1_700_000_060_000),
        ];
        let state = AppState {
            session: Some(session),
            utc_offset: 3 * 3_600,
            ..AppState::default()
        };
        click_in(
            vec2(1100.0, 700.0),
            state,
            crate::views::session::show,
            |h| {
                assert!(h.query_by_label("IT-1.OFFICE, 01:13").is_some());
                assert!(h.query_by_label("You, 01:14").is_some());
            },
        );
    }

    #[test]
    fn a_long_name_keeps_its_beginning_and_its_ending() {
        let ctx = egui::Context::default();
        crate::fonts::install(&ctx);
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx();
            let name = "quarterly-report-for-the-whole-northern-region-final-version.xlsx";
            let short = elide_middle(ctx, Face::Strong, name, 180.0);
            assert!(short.starts_with("quarterly"), "{short}");
            assert!(short.ends_with(".xlsx"), "{short}");
            assert!(short.contains('\u{2026}'), "{short}");
            assert_eq!(elide_middle(ctx, Face::Strong, "a.txt", 180.0), "a.txt");
            assert_eq!(elide_middle(ctx, Face::Strong, name, 0.0), "\u{2026}");
        });
    }
}
