//! A real session, all the way through.
//!
//! Two engines, a real relay on an ephemeral port, real signalling, real
//! WebRTC, real screen capture, real H.264. One machine hosts, the other
//! controls, and the test passes only when a decoded frame comes out the far
//! end.
//!
//! Every other test in this workspace checks one layer. This is the only one
//! that can catch the layers disagreeing — an SDP that negotiates but carries
//! no video, a capture loop feeding an encoder the wrong stride, a decoder
//! handed Annex-B it cannot parse.
//!
//! It needs a real display and screen-recording permission, so it is ignored by
//! default:
//!
//! ```text
//! cargo test -p remu-desk --test end_to_end -- --ignored --nocapture
//! ```
//!
//! Set `REMU_E2E_RELAY` to a relay URL (for example `wss://remu.guardyn.dev`)
//! to run the same session through that relay and its ICE servers instead of
//! the local one: the check that a release works against the real server.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use remu_desk::runtime::{Command, Runtime, Update};
use remu_desk::state::{LinkStatus, TransferPhase};
use remu_proto::{PeerId, Settings};
use remu_relay::{Relay, RelayConfig};

/// Generous: ICE gathering, DTLS and the first keyframe all have to happen.
const SESSION_TIMEOUT: Duration = Duration::from_secs(45);

/// Polls `drain` until `want` matches an update or the deadline passes.
///
/// Returns every update seen, so a failure can say what *did* arrive rather
/// than only that the thing wanted did not.
fn wait_for<T>(
    engine: &Runtime,
    label: &str,
    timeout: Duration,
    mut want: impl FnMut(&Update) -> Option<T>,
    seen: &mut Vec<String>,
) -> T {
    let deadline = Instant::now() + timeout;
    loop {
        for update in engine.drain() {
            seen.push(format!("{update:?}"));
            if let Some(value) = want(&update) {
                return value;
            }
        }
        if Instant::now() > deadline {
            panic!(
                "timed out waiting for {label}.\nupdates seen:\n  {}",
                seen.join("\n  ")
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Each engine is a desk of its own.
fn a_key() -> Option<std::sync::Arc<remu_proto::DeskSecret>> {
    Some(std::sync::Arc::new(remu_proto::DeskSecret::generate()))
}

fn settings_for(url: &str, alias: &str, downloads: &Path) -> Settings {
    Settings {
        relay_url: url.to_owned(),
        alias: alias.to_owned(),
        // Accept without a human: there is nobody to click the prompt.
        accept_policy: remu_proto::AcceptPolicy::Always,
        download_dir: downloads.to_string_lossy().into_owned(),
        ..Settings::default()
    }
}

/// A file that is not a whole number of chunks, so the last one is short.
fn file_to_send(dir: &Path, name: &str, seed: u8) -> (PathBuf, Vec<u8>) {
    let bytes: Vec<u8> = (0..3 * 16 * 1024 + 17)
        .map(|n: u32| (n as u8).wrapping_mul(31).wrapping_add(seed))
        .collect();
    let path = dir.join(name);
    std::fs::write(&path, &bytes).expect("write a file to send");
    (path, bytes)
}

fn transfer_phase<'a>(update: &'a Update, name: &str) -> Option<&'a TransferPhase> {
    match update {
        Update::Transfer(row) if row.name == name => Some(&row.phase),
        _ => None,
    }
}

#[test]
#[ignore = "needs a real display and screen-recording permission; run with --ignored"]
fn two_engines_complete_a_session_and_a_frame_arrives() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| "remu_session=debug,remu_desk=debug,warn".into());
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();

    // --- a relay on a port the OS picks ---
    let relay_rt = tokio::runtime::Runtime::new().expect("relay runtime");
    let relay = relay_rt.block_on(async {
        Relay::bind(RelayConfig {
            port: 0,
            ..RelayConfig::default()
        })
        .await
        .expect("bind the relay")
    });
    let url = std::env::var("REMU_E2E_RELAY")
        .ok()
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| format!("ws://127.0.0.1:{}", relay.local_addr().port()));
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel();
    relay_rt.spawn(async move {
        let _ = relay
            .serve_with_shutdown(async {
                let _ = stop_rx.await;
            })
            .await;
    });

    // --- two engines, as two people on two machines ---
    let host_downloads = tempfile::tempdir().expect("the host's download folder");
    let controller_downloads = tempfile::tempdir().expect("the controller's download folder");
    let outbox = tempfile::tempdir().expect("files to send");
    let host = Runtime::start(
        settings_for(&url, "host", host_downloads.path()),
        a_key(),
        || {},
    );
    let controller = Runtime::start(
        settings_for(&url, "controller", controller_downloads.path()),
        a_key(),
        || {},
    );

    let mut host_seen = Vec::new();
    let mut ctrl_seen = Vec::new();

    let host_id: PeerId = wait_for(
        &host,
        "the host's desk ID",
        Duration::from_secs(15),
        |u| match u {
            Update::MyId(id) => Some(*id),
            _ => None,
        },
        &mut host_seen,
    );
    let controller_id: PeerId = wait_for(
        &controller,
        "the controller's desk ID",
        Duration::from_secs(15),
        |u| match u {
            Update::MyId(id) => Some(*id),
            _ => None,
        },
        &mut ctrl_seen,
    );
    assert_ne!(host_id, controller_id, "the relay handed out one ID twice");
    println!("host={host_id} controller={controller_id}");

    // --- connect ---
    controller.send(Command::Connect {
        peer: host_id,
        password: String::new(),
    });

    // The host accepts on its own (AcceptPolicy::Always), so the controller
    // should see the session come up without anyone clicking anything.
    let remote = wait_for(
        &controller,
        "the session to start on the controller",
        SESSION_TIMEOUT,
        |u| match u {
            Update::SessionStarted { remote, .. } => Some(*remote),
            _ => None,
        },
        &mut ctrl_seen,
    );
    assert_eq!(remote, host_id);

    wait_for(
        &host,
        "the session to start on the host",
        SESSION_TIMEOUT,
        |u| matches!(u, Update::SessionStarted { .. }).then_some(()),
        &mut host_seen,
    );

    wait_for(
        &controller,
        "the link to report connected",
        SESSION_TIMEOUT,
        |u| matches!(u, Update::Link(LinkStatus::Connected)).then_some(()),
        &mut ctrl_seen,
    );

    // --- the whole point: a real picture of the host's screen ---
    let (width, height) = wait_for(
        &controller,
        "a decoded video frame",
        SESSION_TIMEOUT,
        |u| match u {
            Update::FrameReady { width, height } => Some((*width, *height)),
            _ => None,
        },
        &mut ctrl_seen,
    );
    // The pixels travel through the frame slot, not the update queue.
    let frame = controller
        .take_frame()
        .expect("a FrameReady leaves a frame in the slot");
    assert_eq!((frame.width, frame.height), (width, height));
    let bytes = frame.rgba.len();
    println!("decoded a {width}x{height} frame ({bytes} bytes)");
    assert!(width >= 320 && height >= 240, "implausible frame size");
    assert_eq!(
        bytes,
        width as usize * height as usize * 4,
        "frame is not tightly packed RGBA"
    );

    // --- and it keeps going, rather than delivering one keyframe and dying ---
    let mut frames = 1;
    let deadline = Instant::now() + Duration::from_secs(10);
    while frames < 5 && Instant::now() < deadline {
        for update in controller.drain() {
            if matches!(update, Update::FrameReady { .. }) {
                frames += 1;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        frames >= 5,
        "only {frames} frame(s) arrived; the stream stalled"
    );

    // --- clipboard: text pasted on the controller lands on the host ---
    // Both engines share this machine's clipboard, and the host engine is what
    // writes the probe. A sentinel goes in first so that every read here sees
    // text this process wrote: reading another app's copy is what raises
    // macOS's paste alert, and it would also make the test depend on whatever
    // the developer last copied.
    let io = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("a runtime for the clipboard reads");
    let clipboard = remu_desk::clipboard::ClipboardWorker::spawn();
    io.block_on(clipboard.set(
        "remu end-to-end sentinel".into(),
        remu_desk::clipboard::SET_TIMEOUT,
    ))
    .expect("the test can write the clipboard");

    let probe = format!("remu end-to-end clipboard {}", std::process::id());
    controller.send(Command::ShareClipboard(probe.clone()));
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut seen = None;
    while Instant::now() < deadline {
        seen = io.block_on(clipboard.read()).ok().flatten();
        if seen.as_deref() == Some(probe.as_str()) {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(
        seen.as_deref(),
        Some(probe.as_str()),
        "the controller's paste text never reached the host's clipboard"
    );
    println!("clipboard text crossed from the controller to the host");

    // --- a file, controller to host ---
    // The host let this session in without asking, so it takes the file
    // without asking too.
    let (to_host, sent_bytes) = file_to_send(outbox.path(), "to-host.bin", 1);
    controller.send(Command::SendFiles(vec![to_host]));
    let saved = wait_for(
        &host,
        "the host to save the controller's file",
        SESSION_TIMEOUT,
        |u| match transfer_phase(u, "to-host.bin") {
            Some(TransferPhase::Saved(path)) => Some(path.clone()),
            Some(TransferPhase::Failed(why)) => panic!("the host failed the file: {why:?}"),
            _ => None,
        },
        &mut host_seen,
    );
    assert!(
        saved.starts_with(host_downloads.path()),
        "{}",
        saved.display()
    );
    assert_eq!(std::fs::read(&saved).expect("read it back"), sent_bytes);
    wait_for(
        &controller,
        "the controller to report its file sent",
        SESSION_TIMEOUT,
        |u| match transfer_phase(u, "to-host.bin") {
            Some(TransferPhase::Sent) => Some(()),
            Some(TransferPhase::Failed(why)) => panic!("the controller failed the file: {why:?}"),
            _ => None,
        },
        &mut ctrl_seen,
    );
    println!("a file crossed from the controller to the host");

    // --- a file, host to controller ---
    // The controller always asks.
    let (to_controller, sent_bytes) = file_to_send(outbox.path(), "to-controller.bin", 2);
    host.send(Command::SendFiles(vec![to_controller]));
    let offered = wait_for(
        &controller,
        "the host's file to be offered to the controller",
        SESSION_TIMEOUT,
        |u| match u {
            Update::Transfer(row)
                if row.name == "to-controller.bin" && row.phase == TransferPhase::Offered =>
            {
                Some(row.transfer_id)
            }
            _ => None,
        },
        &mut ctrl_seen,
    );
    controller.send(Command::AcceptFile(offered));
    let saved = wait_for(
        &controller,
        "the controller to save the host's file",
        SESSION_TIMEOUT,
        |u| match transfer_phase(u, "to-controller.bin") {
            Some(TransferPhase::Saved(path)) => Some(path.clone()),
            Some(TransferPhase::Failed(why)) => panic!("the controller failed the file: {why:?}"),
            _ => None,
        },
        &mut ctrl_seen,
    );
    assert!(
        saved.starts_with(controller_downloads.path()),
        "{}",
        saved.display()
    );
    assert_eq!(std::fs::read(&saved).expect("read it back"), sent_bytes);
    wait_for(
        &host,
        "the host to report its file sent",
        SESSION_TIMEOUT,
        |u| match transfer_phase(u, "to-controller.bin") {
            Some(TransferPhase::Sent) => Some(()),
            _ => None,
        },
        &mut host_seen,
    );
    println!("a file crossed from the host to the controller, after the controller accepted it");

    // --- teardown ---
    controller.send(Command::EndSession);
    wait_for(
        &host,
        "the host to notice the session ended",
        Duration::from_secs(20),
        |u| matches!(u, Update::SessionEnded(_)).then_some(()),
        &mut host_seen,
    );

    drop(controller);
    drop(host);
    let _ = stop_tx.send(());
}
