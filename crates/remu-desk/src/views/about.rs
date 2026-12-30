//! What this program is, which one, and where it comes from.

use egui::{vec2, Layout, OpenUrl, Sense, UiBuilder};

use crate::controls::{link, text};
use crate::state::{Action, AppState, LinkStatus};
use crate::theme::Face;

const SOURCE: &str = env!("CARGO_PKG_REPOSITORY");

pub fn show(ui: &mut egui::Ui, state: &AppState, _out: &mut Vec<Action>) {
    let p = &state.palette;
    let area = ui.max_rect();
    let mut page = ui.new_child(
        UiBuilder::new()
            .max_rect(area.shrink2(vec2(24.0, 0.0)))
            .layout(Layout::top_down(egui::Align::Center)),
    );
    let ui = &mut page;
    ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
    ui.add_space(((area.height() - 340.0) * 0.42).max(24.0));

    mark(ui);
    ui.add_space(20.0);
    text(ui, Face::Title, p.text, format!("Remu {}", state.version));
    ui.add_space(6.0);
    ui.scope(|ui| {
        ui.set_max_width(440.0);
        text(
            ui,
            Face::Body,
            p.text_2,
            "Open-source remote desktop. The screen, input and files are encrypted between the \
             two desks.",
        );
    });
    ui.add_space(20.0);
    let platform = match state.platform.as_str() {
        "macos" => "macOS",
        "windows" => "Windows",
        "linux" => "Linux",
        other => other,
    };
    text(
        ui,
        Face::Small,
        p.text_3,
        format!("For {platform}. MIT or Apache-2.0 licence."),
    );
    if let Some(server) = server(state) {
        ui.add_space(4.0);
        text(ui, Face::Small, p.text_3, server);
    }
    ui.add_space(20.0);
    if link(ui, Face::Strong, "Source code", p.link).clicked() {
        ui.ctx().open_url(OpenUrl::new_tab(SOURCE));
    }
}

/// Which server desks are found through, and only while it is connected.
fn server(state: &AppState) -> Option<String> {
    if matches!(
        state.link,
        LinkStatus::Offline | LinkStatus::Connecting | LinkStatus::Failed(_)
    ) {
        return None;
    }
    let host = server_name(state.saved.effective_relay_url())?;
    Some(format!("Connected through {host}."))
}

/// The host in a relay address, without its scheme, path or credentials.
pub fn server_name(address: &str) -> Option<&str> {
    let rest = address.split_once("://").map_or(address, |(_, rest)| rest);
    let host = rest.split(['/', '?', '#']).next()?;
    let host = host.rsplit_once('@').map_or(host, |(_, host)| host).trim();
    (!host.is_empty()).then_some(host)
}

fn mark(ui: &mut egui::Ui) {
    let id = egui::Id::new("remu-mark");
    let texture = ui
        .ctx()
        .data(|d| d.get_temp::<egui::TextureHandle>(id))
        .or_else(|| {
            let icon = crate::app::window_icon()?;
            let size = [icon.width as usize, icon.height as usize];
            let image = egui::ColorImage::from_rgba_unmultiplied(size, &icon.rgba);
            let texture = ui
                .ctx()
                .load_texture("remu-mark", image, egui::TextureOptions::LINEAR);
            ui.ctx().data_mut(|d| d.insert_temp(id, texture.clone()));
            Some(texture)
        });
    let (rect, _) = ui.allocate_exact_size(vec2(112.0, 112.0), Sense::hover());
    if let Some(texture) = texture {
        egui::Image::new(&texture).paint_at(ui, rect);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::test_support::populated;

    #[test]
    fn draws_against_a_default_and_a_populated_state() {
        for state in [AppState::default(), populated()] {
            let mut out = Vec::new();
            egui::__run_test_ui(|ui| show(ui, &state, &mut out));
            assert!(out.is_empty(), "About changes nothing");
        }
    }

    #[test]
    fn a_server_is_named_without_what_is_private_in_its_address() {
        assert_eq!(
            server_name("wss://relay.example.org/ws?token=x"),
            Some("relay.example.org")
        );
        assert_eq!(
            server_name("ws://me:pw@10.0.0.4:8765"),
            Some("10.0.0.4:8765")
        );
        assert_eq!(server_name(""), None);
    }

    #[test]
    fn no_server_is_claimed_while_there_is_none() {
        let mut state = AppState::default();
        assert_eq!(server(&state), None);
        state.link = LinkStatus::Ready;
        assert!(server(&state).is_some());
    }
}
