#![cfg(target_os = "windows")]
//! A real session on a Windows desktop with two monitors.
use remu_capture::DesktopRect;
use remu_desk::runtime::{Command, Runtime, Update};
use remu_proto::{InputEvent, Settings};
use remu_relay::{Relay, RelayConfig};
use std::time::{Duration, Instant};

static PICTURED: std::sync::Mutex<Option<(u32, u32)>> = std::sync::Mutex::new(None);

fn until<T>(engine: &Runtime, what: &str, seconds: u64, mut want: impl FnMut(&Update) -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut seen = Vec::new();
    loop {
        for update in engine.drain() {
            if let Update::FrameReady { width, height } = update {
                *PICTURED.lock().unwrap() = Some((width, height));
            }
            if !matches!(update, Update::FrameReady { .. } | Update::Stats(_)) {
                println!("    {update:?}");
            }
            seen.push(format!("{update:?}"));
            if let Some(value) = want(&update) {
                return value;
            }
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}: {seen:#?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn every_monitor_is_seen_and_controlled() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("remu_desk=debug,remu_capture=debug,warn")
        .try_init();
    remu_input::enable_high_dpi_awareness();
    let real = remu_capture::list_displays().expect("displays");
    println!("{real:#?}");
    assert!(real.len() >= 2, "there is only one monitor here");

    let rt = tokio::runtime::Runtime::new().unwrap();
    let relay = rt.block_on(Relay::bind(RelayConfig { port: 0, ..RelayConfig::default() })).unwrap();
    let url = format!("ws://127.0.0.1:{}", relay.local_addr().port());
    rt.spawn(async move { drop(relay.serve_with_shutdown(std::future::pending()).await) });
    let desk = |alias: &str| {
        let settings = Settings {
            relay_url: url.clone(),
            alias: alias.into(),
            accept_policy: remu_proto::AcceptPolicy::Always,
            ..Settings::default()
        };
        let key = std::sync::Arc::new(remu_proto::DeskSecret::generate());
        Runtime::start(settings, Some(key), || {})
    };
    let (host, controller) = (desk("host"), desk("controller"));
    let id = until(&host, "an ID", 15, |u| match u {
        Update::MyId(id) => Some(*id),
        _ => None,
    });
    until(&controller, "an ID", 15, |u| matches!(u, Update::MyId(_)).then_some(()));
    controller.send(Command::Connect { peer: id, password: String::new() });
    let (displays, mut active) = until(&controller, "the displays", 45, |u| match u {
        Update::Displays { displays, active } => Some((displays.clone(), active.clone())),
        _ => None,
    });
    println!("{displays:#?} active {active}");
    assert!(displays.iter().all(|d| d.accepts_input), "a monitor is view only");
    until(&controller, "a picture", 45, |u| matches!(u, Update::FrameReady { .. }).then_some(()));

    let looker = remu_input::InputInjector::new().unwrap();
    // There and back, so each one is also switched to from the other.
    let mut wrong = Vec::new();
    for round in 0..2 {
        for shown in &displays {
            if active != shown.id {
                controller.send(Command::SwitchDisplay(shown.id.clone()));
                active = until(&controller, "the switch", 20, |u| match u {
                    Update::Displays { active, .. } if *active == shown.id => Some(active.clone()),
                    _ => None,
                });
            }
            let size = (shown.width, shown.height);
            // A still screen may have sent its only picture already.
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut pictured = *PICTURED.lock().unwrap();
            while pictured != Some(size) && Instant::now() < deadline {
                for u in controller.drain() {
                    if let Update::FrameReady { width, height } = u {
                        pictured = Some((width, height));
                    }
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            println!("round {round}: {} {size:?}, picture {pictured:?}", shown.name);
            let DesktopRect { x, y, width, height } =
                real.iter().find(|d| d.id == shown.id).unwrap().desktop_rect.expect("a rectangle");
            for (fx, fy) in [(0.5, 0.5), (0.01, 0.01), (0.99, 0.01), (0.99, 0.99), (0.01, 0.99), (0.3, 0.7)] {
                controller.send(Command::RemoteInput(InputEvent::MouseMove { x: fx, y: fy }));
                std::thread::sleep(Duration::from_millis(250));
                let got = looker.pointer().unwrap();
                let want = (
                    x + (fx * width as f32) as i32,
                    y + (fy * height as f32) as i32,
                );
                let ok = got.0.abs_diff(want.0) <= 2 && got.1.abs_diff(want.1) <= 2;
                println!("  {fx},{fy}: pointer {got:?}, wanted about {want:?} {}", if ok { "ok" } else { "WRONG" });
                if !ok {
                    wrong.push((round, shown.name.clone(), got, want));
                }
            }
        }
    }
    println!("host said:");
    for u in host.drain() {
        if !matches!(u, Update::FrameReady { .. } | Update::Stats(_)) {
            println!("    {u:?}");
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
