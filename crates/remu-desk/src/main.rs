//! The Remu desk application.

#![forbid(unsafe_code)]
// A release build should not also pop a console window on Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use remu_desk::app::DeskApp;
use remu_desk::instance::{self, Start};

fn main() -> eframe::Result<()> {
    // Before the log, which goes where the answer is expected.
    if let Some(code) = remu_desk::cli::run(std::env::args_os().skip(1)) {
        std::process::exit(code);
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            // pulseaudio calls every connection that Remu ends an error.
            tracing_subscriber::EnvFilter::try_from_env("REMU_LOG")
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info,pulseaudio=off")),
        )
        .init();
    // Before the settings are read: a second copy must not touch them.
    let instance = match instance::start() {
        Start::First(instance) => instance,
        Start::Shown => return Ok(()),
        Start::Unanswered => {
            tracing::error!("Remu is already running and does not answer");
            rfd::MessageDialog::new()
                .set_level(rfd::MessageLevel::Warning)
                .set_title("Remu is already running")
                .set_description(
                    "Another copy of Remu is running but did not answer. Quit it first, then open \
                     Remu again.",
                )
                .show();
            return Ok(());
        }
    };
    remu_desk::updates::starting();
    // Before anything can open a TLS connection; see the function's docs.
    remu_session::tls::install_process_provider();

    let viewport = eframe::egui::ViewportBuilder::default()
        .with_inner_size([1180.0, 760.0])
        .with_min_inner_size([640.0, 520.0])
        .with_app_id("dev.remu.desk")
        .with_title("Remu");
    // Without one, eframe replaces the platform icon with egui's; see the
    // function's docs.
    let viewport = match remu_desk::app::window_icon() {
        Some(icon) => viewport.with_icon(icon),
        None => viewport,
    };

    // On macOS the content runs under the title bar and the traffic lights
    // float over the sidebar, so the window reads as one dark surface instead
    // of a dark app wearing a light hat. The sidebar reserves
    // `app::TITLEBAR_INSET` at the top to keep clear of the buttons.
    //
    // Shadowed rather than mutated: a `mut` binding that is only assigned
    // under one `cfg` is an unused-mut warning on every other platform.
    #[cfg(target_os = "macos")]
    let viewport = viewport
        .with_fullsize_content_view(true)
        .with_titlebar_shown(false)
        .with_title_shown(false);

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "Remu",
        options,
        Box::new(|cc| Ok(Box::new(DeskApp::new(cc, instance)))),
    )
}
