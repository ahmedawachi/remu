//! The shell's side of an update: what the user asked for goes to the worker,
//! what the worker says goes on the screen.

use std::time::Duration;

use eframe::egui;
use remu_update::pending::{self, AsksAgain, Outcome};

use super::DeskApp;
use crate::state::ToastKind;
use crate::store;
use crate::updates::{self, Ask, Checking, Event, Step};

/// These are read once, and not when the user was expecting anything.
const NEWS: Duration = Duration::from_secs(20);

impl DeskApp {
    /// Ends the update that led to this start, if one did. Called once this
    /// copy has everything it needs to run, which is what the helper that
    /// watches over an update on a Mac waits to hear.
    pub(super) fn settle_update(&mut self) {
        let Some(settled) = pending::settle(&store::config_dir(), updates::current()) else {
            return;
        };
        if let (Some(kept), Some(bundle)) = (settled.kept, self.state.mac_setup.location.bundle()) {
            let bundle = bundle.to_path_buf();
            std::thread::spawn(move || remu_update::mac::remove_kept(&bundle, &kept));
        }
        let (kind, text) = match settled.outcome {
            Outcome::Updated(version) => {
                let more = match settled.asks_again {
                    None => "",
                    Some(AsksAgain::LastTime) => {
                        " macOS asks for screen recording and accessibility one last time. Later \
                         updates keep them."
                    }
                    Some(AsksAgain::EveryTime) => {
                        " macOS asks for screen recording and accessibility again, because this \
                         copy is not signed with a certificate."
                    }
                };
                (
                    ToastKind::Ok,
                    format!("Remu was updated to {version}.{more}"),
                )
            }
            Outcome::Undone(version) => (
                ToastKind::Error,
                format!(
                    "Remu {version} did not start, so this is still Remu {}. You can download it \
                     from the website instead.",
                    self.state.version
                ),
            ),
        };
        self.toast_lasting(NEWS, kind, text);
    }

    pub(super) fn drain_updates(&mut self, ctx: &egui::Context) {
        let events: Vec<Event> = self.updater.drain().collect();
        for event in events {
            let update = &mut self.state.update;
            match event {
                Event::Checking => update.checking = Checking::Now,
                Event::Checked { at, offer } => {
                    update.checking = Checking::Done(at);
                    // One that is on its way is not taken from under it.
                    if !update.busy() {
                        if update.offer != offer {
                            update.step = Step::Offered;
                        }
                        update.offer = offer;
                    }
                }
                Event::CheckFailed(why) => update.checking = Checking::Failed(why),
                Event::Progress { got, size } => update.step = Step::Downloading { got, size },
                Event::Downloaded => update.step = Step::Ready,
                Event::Cancelled => update.step = Step::Offered,
                Event::Failed(why) => update.step = Step::Failed(why),
                Event::Quit => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            }
        }
        // Here and not when the download ends: a session may have started
        // meanwhile, and is then over at some other moment.
        if self.state.update.step == Step::Ready && self.state.between_sessions() {
            self.state.update.step = Step::Installing;
            self.updater.install();
        }
    }

    pub(super) fn ask_update(&mut self, ctx: &egui::Context, ask: Ask) {
        match ask {
            Ask::Update if self.state.update.busy() => {}
            Ask::Update => {
                self.state.update.step = Step::Downloading { got: 0, size: 0 };
                self.updater.download();
            }
            Ask::Cancel => self.updater.cancel(),
            Ask::NotNow => self.state.update.put_off = true,
            Ask::CheckNow => {
                self.state.update.put_off = false;
                self.updater.check();
            }
            Ask::DownloadPage => {
                ctx.open_url(egui::OpenUrl::new_tab(remu_update::DOWNLOAD_PAGE));
            }
        }
    }
}
