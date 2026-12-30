//! Rendered snapshots of every screen.
//!
//! These render the real views through wgpu, headless, at a fixed size, and
//! compare the result against a committed PNG. They exist for two reasons:
//!
//! - A layout regression is invisible to a unit test. The bug that stretched
//!   the desk cards to the bottom of the window, and the one that clipped the
//!   ID chip against the window edge, both passed every assertion we had.
//! - Reviewing the UI should not require a human to build and click through
//!   every screen, in both themes, at two window sizes.
//!
//! Update the committed images deliberately, after looking at the diff:
//!
//! ```text
//! UPDATE_SNAPSHOTS=1 cargo test -p remu-desk --test snapshots
//! ```
//!
//! Rendering needs a GPU adapter, so the whole file is skipped where none is
//! available rather than failing a CI box that has no display.

use egui_kittest::{Harness, SnapshotResults};
use remu_desk::attention::{Attention, Banner, Effect, News, Scene, Topic, Wishes};
use remu_desk::autostart::Autostart;
use remu_desk::mac_setup::AppLocation;
use remu_desk::notices::Popup;
use remu_desk::reconnect::Reconnect;
use remu_desk::runtime::EndedBy;
use remu_desk::sound::SoundUi;
use remu_desk::state::{
    Action, AppState, CallingUi, ChatLine, DeskForm, EndedUi, IdStanding, IncomingRequest,
    LinkStatus, PendingSwitch, RefusedField, RefusedUi, Route, Section, SessionUi, SidePanel,
    Toast, ToastKind, TransferFailure, TransferPhase, TransferRow,
};
use remu_desk::theme::Palette;
use remu_desk::updates::{Checking, How, Offer, Step};
use remu_desk::{theme, views};
use remu_input::permissions::PermissionState;
use remu_notify::Access;
use remu_proto::{AcceptPolicy, ConnectionRecord, DisplayBounds, DisplayInfo, PeerId, SessionId};
use std::time::{Duration, Instant};

/// Matches the default window, so the snapshots show what a user opening the
/// app actually sees rather than some convenient smaller frame.
const SIZE: egui::Vec2 = egui::vec2(1180.0, 760.0);

/// Beside another window on a laptop.
const NARROW: egui::Vec2 = egui::vec2(700.0, 760.0);

type Shot = Harness<'static, AppState>;

/// The whole window, as the app draws it.
fn window(size: egui::Vec2, state: AppState) -> Shot {
    let ready = std::cell::Cell::new(false);
    let mut harness = Harness::builder().with_size(size).build_ui_state(
        move |ui, state: &mut AppState| {
            if !ready.replace(true) {
                // Snapshots must show the fonts the app really uses, or they
                // review a layout nobody will ever see.
                remu_desk::fonts::install(ui.ctx());
                theme::apply(ui.ctx(), state.palette);
                let picture = || remote_picture(ui.ctx());
                if let Some(session) = state.session.as_mut().filter(|s| s.role_is_controller) {
                    if session.channels_open {
                        session.frame.get_or_insert_with(picture);
                    }
                }
                if let Some(ended) = state.ended.as_mut().filter(|e| e.returning()) {
                    ended.frame.get_or_insert_with(|| remote_picture(ui.ctx()));
                }
            }
            let mut out: Vec<Action> = Vec::new();
            // The harness keeps a margin around what it draws; a window has
            // none.
            let whole = ui.ctx().content_rect();
            let mut window = ui.new_child(egui::UiBuilder::new().max_rect(whole));
            window.set_clip_rect(whole);
            views::window(&mut window, state, &mut out);
        },
        state,
    );
    // Steps rather than `run`: a call that rings never stops asking for
    // frames. Enough of them for every movement to have finished.
    harness.run_steps(6);
    harness
}

fn shoot(name: &str, state: AppState) -> SnapshotResults {
    let mut harness = window(SIZE, state);
    harness.snapshot(name);
    harness.take_snapshot_results()
}

/// The same screen in the light theme.
fn shoot_light(name: &str, mut state: AppState) -> SnapshotResults {
    state.palette = Palette::LIGHT;
    state.settings.theme = remu_proto::Theme::Light;
    state.saved.theme = remu_proto::Theme::Light;
    shoot(&format!("{name}_light"), state)
}

fn shoot_narrow(name: &str, state: AppState) -> SnapshotResults {
    let mut harness = window(NARROW, state);
    harness.snapshot(format!("{name}_narrow"));
    harness.take_snapshot_results()
}

/// One result for a test that takes several.
fn shots(all: impl IntoIterator<Item = SnapshotResults>) {
    let mut merged = SnapshotResults::new();
    all.into_iter().for_each(|one| merged.extend(one));
}

/// Dark, light, and beside another window.
fn shoot_all(name: &str, state: impl Fn() -> AppState) {
    shots([
        shoot(name, state()),
        shoot_light(name, state()),
        shoot_narrow(name, state()),
    ]);
}

/// A stand-in for the other computer's screen: a desktop with a window open
/// on it, so a picture drawn in the wrong place or at the wrong size shows.
fn remote_picture(ctx: &egui::Context) -> (egui::TextureHandle, [u32; 2]) {
    const W: usize = 960;
    const H: usize = 540;
    let mut image = egui::ColorImage::filled([W, H], egui::Color32::BLACK);
    for y in 0..H {
        for x in 0..W {
            let (u, v) = (x as f32 / W as f32, y as f32 / H as f32);
            let glow =
                (1.0 - ((u - 0.78).powi(2) * 1.2 + (v - 0.12).powi(2) * 2.0).sqrt()).max(0.0);
            let mix = |dark: f32, light: f32| (dark + (light - dark) * glow) as u8;
            image[(x, y)] =
                egui::Color32::from_rgb(mix(17.0, 79.0), mix(39.0, 143.0), mix(54.0, 140.0));
        }
    }
    let mut fill = |x: usize, y: usize, w: usize, h: usize, hex: u32| {
        let color = egui::Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8);
        for row in y..(y + h).min(H) {
            for col in x..(x + w).min(W) {
                image[(col, row)] = color;
            }
        }
    };
    for n in 0..3 {
        fill(24, 26 + n * 64, 34, 28, 0xd9e6e8);
        fill(18, 60 + n * 64, 46, 5, 0xbdd0d3);
    }
    fill(190, 90, 590, 330, 0xfbfbfc);
    fill(190, 90, 590, 28, 0xe9ecf0);
    fill(204, 101, 170, 6, 0x5c6675);
    fill(752, 101, 14, 6, 0x5c6675);
    for (n, width) in [150, 96, 124, 170, 88, 140].into_iter().enumerate() {
        let y = 160 + n * 38;
        if n == 1 {
            fill(190, y - 14, 590, 34, 0xd6e6fb);
        }
        fill(204, y, width, 6, 0x4a5362);
        fill(430, y, 70, 6, 0x8a93a1);
        fill(560, y, 90, 6, 0x8a93a1);
        fill(712, y, 44, 6, 0x8a93a1);
        fill(190, y + 20, 590, 1, 0xe6e9ee);
    }
    fill(0, H - 30, W, 30, 0x0f1d28);
    for n in 0..4 {
        fill(14 + n * 30, H - 22, 16, 14, 0x8fb3b8);
    }
    let texture = ctx.load_texture("remote", image, egui::TextureOptions::LINEAR);
    (texture, [1920, 1080])
}

fn peer(id: u32) -> PeerId {
    PeerId::new(id).expect("valid id")
}

fn base(route: Route) -> AppState {
    AppState {
        route,
        palette: Palette::DARK,
        version: "0.3.0".to_owned(),
        platform: "macos".to_owned(),
        computer_name: Some("Sam's MacBook Pro".to_owned()),
        ..AppState::default()
    }
}

/// A desk that has been used: an ID issued, desks known, relay connected.
fn lived_in(route: Route) -> AppState {
    let mut state = base(route);
    state.my_id = Some(peer(482_100_337));
    state.link = LinkStatus::Ready;
    state.desk_id.standing = IdStanding::Own;
    state.settings.alias = "Front office Mac".to_owned();
    state.saved = state.settings.clone();
    // Ages, not instants. The list says how long ago each was, so a fixed
    // timestamp would make the committed image drift by a day every day. Each
    // sits half a unit above a whole one: a render seconds slower than this
    // line still reads the same.
    state.history = [
        (987_654_321, "Reception PC", true, 2 * HOUR + HOUR / 2),
        (903_771_204, "Warehouse terminal", true, DAY + DAY / 2),
        (268_140_775, "Accounts laptop", true, 3 * DAY + DAY / 2),
        (741_902_338, "File server", true, 8 * DAY + DAY / 2),
        (115_640_982, "Site office", false, DAY + DAY / 3),
        (330_918_456, "Meeting room", false, 4 * DAY + DAY / 2),
        (652_207_419, "Front desk Mac", false, 15 * DAY),
        // Not saved under a name, so it goes by the one it gives itself.
        (428_516_093, "", false, 22 * DAY),
    ]
    .into_iter()
    .map(|(id, alias, favorite, age)| ConnectionRecord {
        peer_id: peer(id),
        alias: (!alias.is_empty()).then(|| alias.to_owned()),
        last_connected_at: now_ms() - age,
        favorite,
        announced_name: alias.is_empty().then(|| "IT-1.OFFICE".to_owned()),
    })
    .collect();
    state
}

const HOUR: u64 = 60 * 60 * 1_000;
const DAY: u64 = 24 * HOUR;

/// The same clock the views read, so an age computed here and rendered there
/// differ by the microseconds between the two calls rather than by a timezone.
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .expect("a clock at or after the epoch")
}

// --- home --------------------------------------------------------------------

#[test]
fn home() {
    shoot_all("home", || lived_in(Route::Home));
}

#[test]
fn home_on_the_first_launch() {
    let mut state = base(Route::Home);
    state.link = LinkStatus::Connecting;
    shoot("home_empty", state);
}

#[test]
fn home_with_the_pointer_on_a_desk() {
    let mut harness = window(SIZE, lived_in(Route::Home));
    harness.hover_at(egui::pos2(260.0, 590.0));
    harness.run_steps(4);
    harness.snapshot("home_hover");
}

#[test]
fn home_while_naming_this_desk() {
    let state = || {
        let mut state = lived_in(Route::Home);
        state.name_draft = Some("IT-1.OFFICE".into());
        state
    };
    shots([
        shoot("home_naming", state()),
        shoot_light("home_naming", state()),
        shoot_narrow("home_naming", state()),
    ]);
}

fn calling() -> AppState {
    let mut state = lived_in(Route::Home);
    state.calling = Some(CallingUi {
        peer: peer(987_654_321),
        with_password: false,
    });
    state.link = LinkStatus::Asking;
    state
}

#[test]
fn home_while_a_call_rings() {
    shots([
        shoot("home_calling", calling()),
        shoot_narrow("home_calling", calling()),
    ]);
}

#[test]
fn home_after_a_password_was_refused() {
    let state = || {
        let mut state = lived_in(Route::Home);
        state.connect_id = "987 654 321".into();
        state.connect_password = "hunter2222".into();
        state.refused = Some(RefusedUi {
            text: "The password is not right. Clear the password to ask someone there instead."
                .into(),
            field: RefusedField::Password,
        });
        state
    };
    shots([
        shoot("home_wrong_password", state()),
        shoot_light("home_wrong_password", state()),
    ]);
}

#[test]
fn home_offline_with_an_id_that_was_replaced() {
    let mut state = lived_in(Route::Home);
    state.link = LinkStatus::Failed("Could not reach remu.guardyn.dev. Trying again.".into());
    state.desk_id.standing = IdStanding::Moved {
        from: peer(111_222_333),
    };
    shoot("home_new_id", state);
}

/// A Mac that has asked for screen recording and not yet reopened, so the
/// permission rows show the "Allow" button, the steps and "Reopen Remu".
fn needs_screen_recording(mut state: AppState) -> AppState {
    state.permissions.screen_recording = PermissionState::Denied;
    state.permissions.accessibility = PermissionState::Granted;
    state.mac_setup.location = AppLocation::Installed("/Applications/Remu.app".into());
    state.mac_setup.screen_recording_requested = true;
    state.autostart = Autostart::Known(remu_autostart::State::On);
    state
}

/// The card a Mac shows on the home screen until it can be controlled.
#[test]
fn mac_setup_card() {
    shoot_all("mac_setup", || {
        let mut state = needs_screen_recording(lived_in(Route::Home));
        state.permissions.accessibility = PermissionState::Denied;
        state
    });
}

/// Run from the disk image: the card asks for the move before anything else.
#[test]
fn mac_setup_from_the_disk_image() {
    let mut state = lived_in(Route::Home);
    state.permissions.screen_recording = PermissionState::Denied;
    state.permissions.accessibility = PermissionState::Denied;
    state.mac_setup.location = AppLocation::Transient("/Volumes/Remu/Remu.app".into());
    // After "Not now" on an earlier launch, so the line saying so is shown.
    state.saved.mac_setup_auto_open = false;
    state.settings.mac_setup_auto_open = false;
    shoot("mac_setup_disk_image", state);
}

// --- a newer version -----------------------------------------------------------

fn offered(how: How, step: Step) -> AppState {
    let mut state = lived_in(Route::Home);
    state.update.offer = Some(Offer {
        version: remu_update::Version::new(0, 4, 0),
        notes: vec![
            "Hear the other desk's sound".into(),
            "Copy pictures and files between the two, not only text".into(),
            "An installer for Windows, and updates like this one".into(),
        ],
        how,
    });
    state.update.step = step;
    state
}

#[test]
fn home_with_a_newer_version() {
    shoot_all("home_update", || {
        offered(How::Remu { forgets: true }, Step::Offered)
    });
}

/// The other things that card can say.
#[test]
fn home_while_an_update_is_under_way() {
    let by_remu = || How::Remu { forgets: false };
    let zip = "This copy came out of the zip and does not replace itself. The installer keeps \
               your ID, saved desks and settings, and updates by itself from then on.";
    let downloading = Step::Downloading {
        got: 8_600_000,
        size: 21_700_000,
    };
    let failed = "The connection to remu.guardyn.dev broke off: connection reset by peer.";
    shots([
        shoot("home_update_downloading", offered(by_remu(), downloading)),
        shoot(
            "home_update_installing",
            offered(by_remu(), Step::Installing),
        ),
        shoot(
            "home_update_failed",
            offered(by_remu(), Step::Failed(failed.into())),
        ),
        shoot(
            "home_update_by_hand",
            offered(How::ByHand(Some(zip)), Step::Offered),
        ),
    ]);
}

// --- desks and about -----------------------------------------------------------

#[test]
fn desks() {
    shoot_all("desks", || {
        let mut state = lived_in(Route::Desks);
        state.toasts = vec![Toast {
            id: 1,
            kind: ToastKind::Ok,
            text: "Removed Stock room".into(),
            expires_at: Instant::now() + Duration::from_secs(600),
            action: Some(("Undo", Box::new(Action::CloseDeskForm))),
        }];
        state
    });
}

#[test]
fn desks_while_adding_one() {
    let mut state = lived_in(Route::Desks);
    state.desk_form = Some(DeskForm::Add);
    state.new_contact_id = "115 640 982".into();
    let mut harness = window(SIZE, state);
    harness.hover_at(egui::pos2(400.0, 360.0));
    harness.run_steps(4);
    harness.snapshot("desks_add");
}

#[test]
fn desks_with_none_yet() {
    shoot("desks_empty", base(Route::Desks));
}

#[test]
fn about() {
    shots([
        shoot("about", lived_in(Route::About)),
        shoot_light("about", lived_in(Route::About)),
    ]);
}

#[test]
fn toasts_of_every_kind() {
    let mut state = lived_in(Route::Home);
    let toast = |id, kind, text: &str| Toast {
        id,
        kind,
        text: text.into(),
        expires_at: Instant::now() + Duration::from_secs(600),
        action: None,
    };
    state.toasts = vec![
        toast(1, ToastKind::Info, "The caller hung up"),
        toast(2, ToastKind::Ok, "ID copied"),
        toast(
            3,
            ToastKind::Error,
            "Could not reopen Remu (no such file). Quit it and open it again.",
        ),
    ];
    shoot("toasts", state);
}

// --- settings ------------------------------------------------------------------

fn settings_section(section: Section) -> AppState {
    let mut state = needs_screen_recording(lived_in(Route::Settings));
    state.section = section;
    state
}

#[test]
fn settings_general() {
    shoot_all("settings", || {
        let mut state = settings_section(Section::General);
        state.settings.alias = "Front office".into();
        state
    });
}

/// The part of General that is below the fold in an ordinary window.
#[test]
fn settings_updates() {
    let mut state = settings_section(Section::General);
    state.saved = state.settings.clone();
    state.update.checking = Checking::Done(now_ms() - 5 * HOUR / 2);
    let mut harness = window(egui::vec2(1180.0, 1320.0), state);
    harness.snapshot("settings_updates");
}

#[test]
fn settings_with_a_toast_over_unsaved_changes() {
    let mut state = settings_section(Section::General);
    state.settings.alias = "Front office".into();
    state.toasts = vec![Toast {
        id: 1,
        kind: ToastKind::Ok,
        text: "ID copied".into(),
        expires_at: Instant::now() + Duration::from_secs(600),
        action: None,
    }];
    shoot_narrow("settings_toast", state);
}

#[test]
fn settings_who_can_connect() {
    shoot_all("settings_access", || {
        let mut state = settings_section(Section::Access);
        state.settings.accept_policy = AcceptPolicy::PasswordOrPrompt;
        state.settings.unattended_password = "correct horse".into();
        state.saved = state.settings.clone();
        state
    });
}

/// The rows about notifications, on a Mac that has said no to them.
#[test]
fn settings_notifications() {
    let state = || {
        let mut state = settings_section(Section::General);
        state.notifications = Access::Refused;
        state
    };
    // Tall enough for all of it: a snapshot cannot scroll.
    let tall = |name: &str, width: f32, mut state: AppState, palette| {
        state.palette = palette;
        let mut harness = window(egui::vec2(width, 1180.0), state);
        harness.snapshot(name);
        harness.take_snapshot_results()
    };
    shots([
        tall("settings_notifications", 1180.0, state(), Palette::DARK),
        tall(
            "settings_notifications_light",
            1180.0,
            state(),
            Palette::LIGHT,
        ),
        tall(
            "settings_notifications_narrow",
            700.0,
            state(),
            Palette::DARK,
        ),
    ]);
}

/// The shorter sections, dark and light.
#[test]
fn settings_other_sections() {
    shots(
        [
            ("settings_picture", Section::Picture),
            ("settings_files", Section::Files),
            ("settings_network", Section::Network),
            ("settings_permissions", Section::Permissions),
        ]
        .into_iter()
        .flat_map(|(name, section)| {
            [
                shoot(name, settings_section(section)),
                shoot_light(name, settings_section(section)),
            ]
        }),
    );
}

#[test]
fn settings_with_wide_controls_in_a_narrow_window() {
    shots([
        shoot_narrow("settings_network", settings_section(Section::Network)),
        shoot_narrow("settings_files", settings_section(Section::Files)),
    ]);
}

// --- the question ----------------------------------------------------------------

fn asked_by(id: u32, claims: Option<&str>) -> AppState {
    let mut state = lived_in(Route::Home);
    state.saved.allow_files = false;
    state.incoming = Some(IncomingRequest {
        from: peer(id),
        from_alias: claims.map(str::to_owned),
        session_id: SessionId::random(),
        needs_password: false,
        hears_sound: true,
    });
    state
}

#[test]
fn asked_by_a_desk_that_is_saved() {
    shoot_all("incoming", || asked_by(115_640_982, Some("SITE-PC-2")));
}

#[test]
fn asked_by_a_stranger_with_a_name() {
    let state = || {
        let mut state = asked_by(555_666_777, Some("Reception PC"));
        state.saved.accept_policy = AcceptPolicy::PasswordOrPrompt;
        state.saved.unattended_password = "correct horse".into();
        if let Some(incoming) = state.incoming.as_mut() {
            incoming.needs_password = true;
        }
        state
    };
    shots([
        shoot("incoming_stranger", state()),
        shoot_light("incoming_stranger", state()),
    ]);
}

// --- sessions --------------------------------------------------------------------

fn display(n: u32, name: &str, accepts_input: bool) -> DisplayInfo {
    DisplayInfo {
        id: format!("display:{n}"),
        name: name.to_owned(),
        width: 1920,
        height: 1080,
        primary: n == 1,
        accepts_input,
        input_block: (!accepts_input).then_some(remu_proto::WatchOnly::PlaceUnknown),
        bounds: None,
    }
}

fn controlling() -> AppState {
    let mut state = lived_in(Route::Session);
    let mut session = SessionUi::new(peer(987_654_321), true);
    session.remote_alias = Some("Reception PC".to_owned());
    session.channels_open = true;
    session.pinned = true;
    session.host_os = Some(remu_proto::DeskOs::Windows);
    session.sound = SoundUi::On;
    session.stats = Some(remu_proto::SessionStats {
        fps: 58.0,
        bitrate_kbps: 4200,
        rtt_ms: 18,
        dropped_frames: 0,
    });
    // A laptop on the right of its monitor, and a projector over both.
    let standing = [
        (0, 0, 2560, 1440),
        (2560, 500, 1512, 982),
        (900, -1080, 1920, 1080),
    ];
    let displays = [
        ("Dell U2720Q", true),
        ("Built-in display", true),
        ("Projector", false),
    ]
    .into_iter()
    .zip(standing)
    .zip(1..)
    .map(
        |(((name, accepts_input), (x, y, width, height)), n)| DisplayInfo {
            bounds: Some(DisplayBounds {
                x,
                y,
                width,
                height,
            }),
            width,
            height,
            ..display(n, name, accepts_input)
        },
    )
    .collect();
    session.apply_display_list(displays, "display:1".into());
    state.session = Some(session);
    state.link = LinkStatus::Connected;
    state
}

fn files() -> Vec<TransferRow> {
    [
        (
            "screenshot.png",
            860_000,
            0,
            true,
            TransferPhase::Failed(TransferFailure::Peer(remu_proto::TransferError::Declined)),
        ),
        (
            "install-log.txt",
            40_960,
            12_288,
            false,
            TransferPhase::Cancelled { by_peer: true },
        ),
        (
            "site-survey-second-floor-with-measurements.mov",
            184_000_000,
            61_500_000,
            true,
            TransferPhase::Active,
        ),
        (
            "floor-plan.dwg",
            7_300_000,
            7_300_000,
            true,
            TransferPhase::Landed {
                folder: "Downloads".into(),
                name: "floor-plan.dwg".into(),
            },
        ),
        (
            "photos and 2 more",
            48_000_000,
            48_000_000,
            false,
            TransferPhase::OnClipboard,
        ),
        (
            "quarterly-report.pdf",
            2_400_000,
            2_400_000,
            false,
            TransferPhase::Saved("/Users/sam/Downloads/quarterly-report (2).pdf".into()),
        ),
        ("invoice-0419.pdf", 91_233, 0, false, TransferPhase::Offered),
    ]
    .into_iter()
    .enumerate()
    .map(
        |(n, (name, size, transferred, outgoing, phase))| TransferRow {
            transfer_id: uuid::Uuid::from_u128(n as u128 + 1),
            name: name.to_owned(),
            size,
            transferred,
            outgoing,
            phase,
        },
    )
    .collect()
}

fn chat() -> Vec<ChatLine> {
    [
        (false, "The printer says it is out of paper but it is not"),
        (false, "Can you look?"),
        (true, "Yes, give me a minute"),
        (
            true,
            "It was the second tray. I have set it to use the first one, try it now.",
        ),
        (false, "Printing. Thank you!"),
    ]
    .into_iter()
    .enumerate()
    .map(|(n, (mine, text))| ChatLine {
        mine,
        text: text.to_owned(),
        at: 1_700_000_000_000 + n as u64 * 40_000,
    })
    .collect()
}

fn with_session(mut state: AppState, change: impl FnOnce(&mut SessionUi)) -> AppState {
    change(state.session.as_mut().expect("a session"));
    state
}

#[test]
fn session() {
    shots([
        shoot("session", controlling()),
        shoot_narrow("session", controlling()),
    ]);
}

/// Wide enough for every word on the toolbar, and not for that beside the
/// window's own buttons.
#[test]
fn session_in_a_window_the_toolbar_just_fits() {
    let state = with_session(controlling(), |s| {
        // From a host that does not say where they stand.
        s.displays.iter_mut().for_each(|d| d.bounds = None);
    });
    let mut harness = window(egui::vec2(1000.0, 760.0), state);
    harness.snapshot("session_1000");
}

/// Files copied on the other desk wait to be fetched, and this Mac asks before
/// Remu can see what was copied here: the most the menu ever has to say.
#[test]
fn session_with_a_lot_on_the_clipboard() {
    use egui_kittest::kittest::Queryable;
    let files = remu_desk::state::Shared {
        kind: remu_proto::ClipboardKind::Files,
        size: 1_240_000_000,
        items: 3,
        label: "site survey".into(),
    };
    let picture = remu_desk::state::Shared {
        kind: remu_proto::ClipboardKind::Image,
        size: 1_800_000,
        items: 0,
        label: String::new(),
    };
    let state = with_session(controlling(), |s| {
        s.clipboard.last = Some((picture, true));
        s.clipboard.waiting = Some(files);
        s.clipboard.asks = true;
    });
    let mut harness = window(SIZE, state);
    harness.get_by_label("Clipboard").click();
    harness.run_steps(4);
    harness.snapshot("session_clipboard_full");
}

/// A Mac that has not let Remu use its keyboard: the picture is there and
/// nothing typed does anything.
#[test]
fn session_with_a_host_that_takes_no_input() {
    let state = with_session(controlling(), |s| {
        s.host_os = Some(remu_proto::DeskOs::Macos);
        s.input_blocked = Some(remu_proto::InputBlock::NotAllowed);
    });
    shoot("session_no_input", state);
}

/// The other desk's screens: pointed at, on the way to another, and where the
/// toolbar has no room to draw them.
#[test]
fn session_displays() {
    use egui_kittest::kittest::Queryable;
    let mut pointed = window(SIZE, controlling());
    pointed.get_by_label("Display 2: Built-in display").hover();
    pointed.run_steps(60);
    pointed.snapshot("session_displays");

    let mut going = window(
        SIZE,
        with_session(controlling(), |s| {
            s.pending_display = Some(PendingSwitch {
                display_id: "display:2".into(),
                since: Instant::now(),
            });
        }),
    );
    going.run_steps(3);
    going.snapshot("session_switching");

    let mut counted = window(egui::vec2(640.0, 640.0), controlling());
    counted.get_by_label("Display 1 of 3").click();
    counted.run_steps(4);
    counted.snapshot("session_displays_narrow");
    shots([pointed, going, counted].map(|mut h| h.take_snapshot_results()));
}

/// A Windows host before 0.4 gives its screens by their device paths, which are
/// nothing to show anybody.
#[test]
fn displays_named_by_their_device_paths() {
    use egui_kittest::kittest::Queryable;
    let mut listed = window(
        egui::vec2(640.0, 640.0),
        with_session(controlling(), |s| {
            for (n, display) in s.displays.iter_mut().enumerate() {
                display.name = format!(r"\\.\DISPLAY{}", n + 4);
            }
        }),
    );
    listed.get_by_label("Display 1 of 3").click();
    listed.run_steps(4);
    assert!(listed.query_by_label_contains("DISPLAY").is_none());
    listed.snapshot("session_displays_paths");
    shots([listed.take_snapshot_results()]);
}

/// The toolbar is away, and what must not be missed is on the handle.
#[test]
fn session_with_the_toolbar_away() {
    let state = with_session(controlling(), |s| {
        s.pinned = false;
        s.view_only = true;
    });
    let mut harness = window(SIZE, state);
    // It stays for a few seconds after the first picture.
    harness.run_steps(24);
    harness.snapshot("session_hidden");
}

/// A screen the other desk cannot place the mouse on: which it is and why, and
/// never in the words of the View only button.
fn on_the_projector() -> AppState {
    with_session(controlling(), |s| {
        s.active_display = "display:3".to_owned();
    })
}

#[test]
fn session_on_a_screen_that_can_only_be_watched() {
    shots([
        shoot("session_watch_only", on_the_projector()),
        shoot_narrow("session_watch_only", on_the_projector()),
    ]);
}

#[test]
fn session_on_a_screen_that_can_only_be_watched_with_the_toolbar_away() {
    let away = with_session(on_the_projector(), |s| s.pinned = false);
    let mut harness = window(SIZE, away);
    harness.run_steps(24);
    harness.snapshot("session_watch_only_hidden");
}

fn with_somebody_there(pinned: bool) -> AppState {
    with_session(controlling(), |s| {
        s.held_by_person = Some(remu_proto::InputDevice::Mouse);
        s.pinned = pinned;
    })
}

/// The person at the other desk has the mouse. It comes and goes by the second,
/// so the toolbar itself must not change size over it.
#[test]
fn session_while_the_person_there_uses_the_mouse() {
    shots([
        shoot("session_person_there", with_somebody_there(true)),
        shoot_narrow("session_person_there", with_somebody_there(true)),
    ]);
}

#[test]
fn session_while_the_person_there_uses_the_mouse_with_the_toolbar_away() {
    let mut harness = window(SIZE, with_somebody_there(false));
    harness.run_steps(24);
    harness.snapshot("session_person_there_hidden");
}

/// The menus open over the line under the toolbar, not beneath it.
#[test]
fn session_with_a_menu_open_while_the_person_there_uses_the_mouse() {
    use egui_kittest::kittest::Queryable;
    let mut harness = window(SIZE, with_somebody_there(true));
    harness.get_by_label("Clipboard").click();
    harness.run_steps(4);
    harness.snapshot("session_person_there_menu");
}

/// A system that never says when it is being used: the switch says so instead
/// of pretending.
#[test]
fn settings_where_the_mouse_and_keyboard_cannot_be_watched() {
    let mut state = settings_section(Section::Access);
    state.platform = "linux".to_owned();
    state.local_input_unseen =
        Some("Wayland does not tell an application when the mouse and keyboard are being used.");
    shoot("settings_access_wayland", state);
}

fn banner(panel: SidePanel, title: &str, body: &str) -> Banner {
    Banner {
        panel,
        title: title.into(),
        body: body.into(),
        more: 0,
        offer: None,
        saved: None,
        failed: false,
        until: Instant::now() + Duration::from_secs(600),
    }
}

/// A message and a file that came while neither was being looked at.
fn told(state: AppState) -> AppState {
    let mut state = with_session(state, |s| {
        s.unread = 3;
        s.transfers = files().split_off(4);
    });
    state.banners = vec![
        Banner {
            more: 2,
            ..banner(
                SidePanel::Chat,
                "Reception PC",
                "The printer says it is out of paper but it is not. Can you look?",
            )
        },
        Banner {
            offer: Some(uuid::Uuid::from_u128(5)),
            ..banner(
                SidePanel::Files,
                "Reception PC wants to send you a file",
                "invoice-0419.pdf, 89.1 KB",
            )
        },
    ];
    state
}

#[test]
fn session_with_news() {
    let mut full = told(controlling());
    full.fullscreen = true;
    if let Some(session) = full.session.as_mut() {
        session.pinned = false;
    }
    let mut full = window(egui::vec2(1280.0, 720.0), full);
    full.run_steps(60);
    full.snapshot("session_news_full");
    shots([
        shoot("session_news", told(controlling())),
        shoot_narrow("session_news", told(controlling())),
        full.take_snapshot_results(),
    ]);
}

/// A file that arrived, and under the toolbar why nothing done here has any
/// effect: the two never lie over each other.
#[test]
fn session_with_a_file_that_arrived_while_the_person_there_uses_the_mouse() {
    let mut state = with_somebody_there(true);
    state.banners = vec![Banner {
        saved: Some("/Users/ana/Downloads/budget.xlsx".into()),
        ..banner(
            SidePanel::Files,
            "A file from Reception PC arrived",
            "budget.xlsx, saved in Downloads",
        )
    }];
    shoot_narrow("session_file_arrived", state);
}

/// A file that failed, on the desk that is being controlled.
#[test]
fn being_controlled_with_news() {
    shoot_all("sharing_news", || {
        let mut state = told(being_controlled());
        state.banners[0].title = "Site office".into();
        state.banners[1] = Banner {
            failed: true,
            ..banner(
                SidePanel::Files,
                "A file did not arrive",
                "site-survey.mov: No space left on device",
            )
        };
        state
    });
}

/// News from a desk this user has not saved: the number, and the name it gives
/// itself as only that.
#[test]
fn being_controlled_with_news_from_a_stranger() {
    let mut state = with_session(being_controlled(), |s| {
        s.remote_alias = None;
        s.claims = Some("Reception PC".to_owned());
        s.unread = 1;
        s.transfers = files().split_off(4);
    });
    let who = state
        .session
        .as_ref()
        .map(SessionUi::who)
        .expect("a session");
    let news = [
        News::Message {
            text: "Can you accept the file I am sending?".to_owned(),
        },
        News::Offered {
            id: uuid::Uuid::from_u128(5),
            name: "invoice-0419.pdf".to_owned(),
            size: 91_239,
        },
    ];
    let scene = Scene {
        in_front: true,
        panel: SidePanel::None,
    };
    let wishes = Wishes::from(&state.saved);
    for news in &news {
        let effects =
            Attention::default().consider(news, &who, scene, wishes, None, Instant::now());
        state
            .banners
            .extend(effects.into_iter().filter_map(|e| match e {
                Effect::Banner(banner) => Some(banner),
                _ => None,
            }));
    }
    shoot("sharing_news_stranger", state);
}

/// The small window for a system that shows no notifications.
#[test]
fn popup() {
    let one = |name: &str, palette: Palette, topic, title: &str, body: &str| {
        let popup = Popup {
            topic,
            title: title.into(),
            body: body.into(),
            until: Instant::now(),
        };
        let ready = std::cell::Cell::new(false);
        let mut harness = Harness::builder()
            .with_size(views::popup::SIZE)
            .build_ui(move |ui| {
                if !ready.replace(true) {
                    remu_desk::fonts::install(ui.ctx());
                    theme::apply(ui.ctx(), palette);
                }
                let whole = ui.ctx().content_rect();
                let mut window = ui.new_child(egui::UiBuilder::new().max_rect(whole));
                window.set_clip_rect(whole);
                views::popup::show(&mut window, &palette, &popup, &mut Vec::new());
            });
        harness.run_steps(3);
        harness.snapshot(name);
        harness.take_snapshot_results()
    };
    shots([
        one(
            "popup",
            Palette::DARK,
            Topic::Chat,
            "Reception PC",
            "The printer says it is out of paper but it is not. Can you look?",
        ),
        one(
            "popup_light",
            Palette::LIGHT,
            Topic::Request,
            "555 666 777 wants to connect",
            "It calls itself \u{201c}Reception PC\u{201d}. Open Remu to accept or decline.",
        ),
    ]);
}

/// The picture has the whole screen: as it is entered, with the toolbar down,
/// and with something waiting while it is away.
#[test]
fn session_in_full_screen() {
    let full = |change: fn(&mut SessionUi)| {
        let mut state = with_session(controlling(), change);
        state.fullscreen = true;
        // The shape of the screen, as a monitor that is filled would be.
        window(egui::vec2(1280.0, 720.0), state)
    };
    let mut entered = full(|s| s.pinned = false);
    entered.run_steps(16);
    entered.snapshot("session_full");
    let mut down = full(|_| {});
    down.snapshot("session_full_toolbar");
    let mut waiting = full(|s| {
        s.pinned = false;
        s.unread = 2;
        s.unseen_files = 1;
    });
    waiting.run_steps(60);
    waiting.snapshot("session_full_news");
    shots([entered, down, waiting].map(|mut h| h.take_snapshot_results()));
}

#[test]
fn session_menus() {
    use egui_kittest::kittest::Queryable;
    let results = [
        ("Keys", "session_keys"),
        ("Fit", "session_view"),
        ("Clipboard", "session_clipboard"),
        ("Sound", "session_sound"),
    ]
    .map(|(tool, name)| {
        let mut harness = window(SIZE, controlling());
        harness.get_by_label(tool).click();
        harness.run_steps(4);
        harness.snapshot(name);
        harness.take_snapshot_results()
    });
    shots(results);
}

/// Muted, and with a reason not to hear anything in the first place.
#[test]
fn session_that_is_not_heard() {
    use egui_kittest::kittest::Queryable;
    let mut muted = controlling();
    muted.saved.sound_muted = true;
    muted.saved.sound_volume = 40;
    let deaf = with_session(controlling(), |s| {
        s.sound = SoundUi::Failed(remu_proto::SoundError::NoDevice);
    });
    let results = [
        ("Muted", "session_sound_muted", muted),
        ("Sound", "session_sound_none", deaf),
    ]
    .map(|(tool, name, state)| {
        let mut harness = window(SIZE, state);
        harness.get_by_label(tool).click();
        harness.run_steps(4);
        harness.snapshot(name);
        harness.take_snapshot_results()
    });
    shots(results);
}

#[test]
fn session_with_the_files_open() {
    let state = || {
        with_session(controlling(), |s| {
            s.transfers = files();
            s.panel = SidePanel::Files;
        })
    };
    shots([
        shoot("session_files", state()),
        shoot_narrow("session_files", state()),
    ]);
}

#[test]
fn session_with_the_chat_open() {
    let talking = |state| {
        with_session(state, |s| {
            s.chat = chat();
            s.panel = SidePanel::Chat;
        })
    };
    shots([
        shoot("session_chat", talking(controlling())),
        shoot_narrow("session_chat", talking(controlling())),
        shoot_light("sharing_chat", talking(being_controlled())),
    ]);
}

#[test]
fn session_before_its_first_picture() {
    let mut harness = window(SIZE, controlling());
    if let Some(session) = harness.state_mut().session.as_mut() {
        session.frame = None;
    }
    harness.run_steps(6);
    harness.snapshot("session_starting");
}

fn over(by: EndedBy, reconnect: Option<Reconnect>) -> AppState {
    let mut state = lived_in(Route::Session);
    state.ended = Some(EndedUi {
        remote: peer(987_654_321),
        alias: Some("Reception PC".to_owned()),
        controller: true,
        by,
        why: "The other desk went offline.".to_owned(),
        lasted: Duration::from_secs(12 * 60),
        reconnect,
        with_password: false,
        view_only: false,
        view_mode: remu_desk::stage_view::ViewMode::Fit,
        pinned: false,
        frame: None,
    });
    state
}

#[test]
fn session_being_got_back() {
    shoot(
        "session_reconnecting",
        over(EndedBy::Nobody, Some(Reconnect::Calling)),
    );
}

#[test]
fn session_that_ended() {
    shoot_all("session_ended", || over(EndedBy::You, None));
}

#[test]
fn session_that_was_lost() {
    let offered = Reconnect::Offered {
        note: Some("That desk is already in a session.".to_owned()),
        password_gone: true,
    };
    shoot("session_lost", over(EndedBy::Nobody, Some(offered)));
}

#[test]
fn session_that_ended_and_took_a_password() {
    let mut state = over(EndedBy::You, None);
    if let Some(ended) = state.ended.as_mut() {
        ended.with_password = true;
    }
    shoot("session_ended_password", state);
}

fn being_controlled() -> AppState {
    let mut state = lived_in(Route::Session);
    let mut session = SessionUi::new(peer(115_640_982), false);
    session.remote_alias = Some("Site office".to_owned());
    session.channels_open = true;
    session.permissions = state.saved.host_permissions();
    session.sound = SoundUi::On;
    session.apply_display_list(
        vec![display(1, "Built-in display", true)],
        "display:1".into(),
    );
    state.session = Some(session);
    state.link = LinkStatus::Connected;
    state
}

#[test]
fn being_controlled_by_another_desk() {
    shoot_all("sharing", being_controlled);
}

/// A stranger, on a Mac that cannot be typed on yet, with the files open.
#[test]
fn being_controlled_with_the_files_open() {
    let state = || {
        let mut state = with_session(being_controlled(), |s| {
            s.remote = peer(555_666_777);
            s.remote_alias = None;
            s.claims = Some("Reception PC".into());
            s.transfers = files();
            s.panel = SidePanel::Files;
        });
        state.permissions.accessibility = PermissionState::Denied;
        state
    };
    shots([
        shoot("sharing_files", state()),
        shoot_light("sharing_files", state()),
        shoot_narrow("sharing_files", state()),
    ]);
}
