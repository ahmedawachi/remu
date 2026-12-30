//! One desk on a Windows desktop with two monitors, the other wherever this
//! runs, and the public relay between them.
use remu_clipboard::fake::FakeClipboard;
use remu_desk::clipboard::{ClipboardWorker, Content, Picture};
use remu_desk::runtime::{Command, Runtime, Update};
use remu_desk::shelf::Shelf;
use remu_proto::{AcceptPolicy, InputEvent, KeyCode, KeyModifiers, MouseButton, PeerId, Settings};
use std::time::{Duration, Instant};

const RELAY: &str = "wss://remu.guardyn.dev";

fn key() -> Option<std::sync::Arc<remu_proto::DeskSecret>> {
    // None: a relay lends an ID to a desk with no key, and keeps nothing.
    None
}

#[test]
#[ignore]
fn the_computer_that_is_called() {
    remu_input::enable_high_dpi_awareness();
    let _ = tracing_subscriber::fmt()
        .with_env_filter("remu_desk=debug,remu_session=info,remu_input=debug,remu_audio=debug,warn")
        .try_init();
    let password = std::fs::read_to_string(std::env::var("PROBE_PASSWORD").unwrap()).unwrap();
    let out = std::path::PathBuf::from(std::env::var("PROBE_OUT").unwrap());
    let desk = Runtime::start(
        Settings {
            relay_url: RELAY.into(),
            alias: "Two monitors".into(),
            accept_policy: AcceptPolicy::PasswordOrPrompt,
            unattended_password: password.trim().into(),
            download_dir: out.join("downloads").to_string_lossy().into_owned(),
            ..Settings::default()
        },
        key(),
        || {},
    );
    let deadline = Instant::now() + Duration::from_secs(900);
    let mut sessions = 0;
    while Instant::now() < deadline {
        for update in desk.drain() {
            if matches!(update, Update::Stats(_)) {
                continue;
            }
            println!("{update:?}");
            match update {
                Update::MyId(id) => std::fs::write(out.join("id.txt"), id.to_string()).unwrap(),
                Update::SessionEnded(_) => sessions += 1,
                _ => {}
            }
        }
        if sessions == 1 {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

struct Caller {
    desk: Runtime,
    started: Instant,
    frames: usize,
    size: (u32, u32),
    last: Option<Vec<u8>>,
    active: String,
}

impl Caller {
    fn look(&mut self, mut on: impl FnMut(&Update)) {
        for update in self.desk.drain().collect::<Vec<_>>() {
            match &update {
                Update::FrameReady { width, height } => {
                    self.frames += 1;
                    self.size = (*width, *height);
                    if let Some(frame) = self.desk.take_frame() {
                        self.last = Some(frame.rgba.to_vec());
                    }
                }
                Update::Stats(stats) => println!("  {stats:?}"),
                Update::Displays { active, .. } => self.active.clone_from(active),
                other => println!("  +{:.2?} {other:?}", self.started.elapsed()),
            }
            on(&update);
        }
    }

    fn until(&mut self, what: &str, seconds: u64, mut done: impl FnMut(&Self, Option<&Update>) -> bool) -> Duration {
        let began = Instant::now();
        loop {
            let mut updates = Vec::new();
            self.look(|u| updates.push(format!("{u:?}").len()));
            if done(self, None) {
                println!("{what}: {:.2?}", began.elapsed());
                return began.elapsed();
            }
            assert!(began.elapsed() < Duration::from_secs(seconds), "timed out: {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn rest(&mut self, ms: u64) {
        let until = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < until {
            self.look(|_| {});
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn input(&self, event: InputEvent) {
        self.desk.send(Command::RemoteInput(event));
    }

    fn click(&mut self, x: f32, y: f32) {
        self.input(InputEvent::MouseMove { x, y });
        self.rest(60);
        self.input(InputEvent::MouseDown { button: MouseButton::Left, x, y });
        self.rest(40);
        self.input(InputEvent::MouseUp { button: MouseButton::Left, x, y });
        self.rest(200);
    }

    fn press(&mut self, code: KeyCode) {
        let modifiers = KeyModifiers::NONE;
        self.input(InputEvent::KeyDown { code, modifiers });
        self.rest(30);
        self.input(InputEvent::KeyUp { code, modifiers });
        self.rest(30);
    }

    fn chord(&mut self, code: KeyCode) {
        self.input(InputEvent::KeyDown { code: KeyCode::ControlLeft, modifiers: KeyModifiers::NONE });
        self.rest(30);
        self.press(code);
        self.input(InputEvent::KeyUp { code: KeyCode::ControlLeft, modifiers: KeyModifiers::NONE });
        self.rest(300);
    }

    fn paste(&mut self) {
        let modifiers = KeyModifiers::NONE;
        let down = |code| InputEvent::KeyDown { code, modifiers };
        let up = |code| InputEvent::KeyUp { code, modifiers };
        self.desk.send(Command::Paste {
            text: None,
            keys: vec![down(KeyCode::ControlLeft), down(KeyCode::V), up(KeyCode::V), up(KeyCode::ControlLeft)],
        });
    }

    fn save(&self, name: &str) {
        let (w, h) = self.size;
        let picture = Picture::from_pixels(w as usize, h as usize, self.last.as_ref().expect("a picture"))
            .expect("the right size");
        let path = std::path::Path::new(&std::env::var("PROBE_OUT").unwrap()).join(name);
        std::fs::write(path, picture.png()).unwrap();
    }
}

/// Everything it writes on the other computer lands in two text boxes there,
/// one on each monitor, and in a log that comes back afterwards.
#[test]
#[ignore]
fn the_computer_that_calls() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("remu_desk=info,remu_session=info,warn")
        .try_init();
    let id: PeerId = std::env::var("PROBE_ID").unwrap().trim().parse().expect("an ID");
    let password = std::env::var("PROBE_PASSWORD_TEXT").unwrap();
    let folder = tempfile::tempdir().unwrap();
    // In memory: nobody's own clipboard is read or written here.
    let clipboard = FakeClipboard::new();
    let desk = Runtime::start_with(
        Settings {
            relay_url: RELAY.into(),
            alias: "The caller".into(),
            sound_muted: true,
            download_dir: folder.path().join("in").to_string_lossy().into_owned(),
            ..Settings::default()
        },
        key(),
        ClipboardWorker::with(clipboard.clone()),
        Shelf::at(folder.path().join("shelf")),
        || {},
    );
    let mut c = Caller {
        desk,
        started: Instant::now(),
        frames: 0,
        size: (0, 0),
        last: None,
        active: String::new(),
    };
    c.rest(3000);
    c.started = Instant::now();
    c.desk.send(Command::Connect { peer: id, password });
    let displays = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let began = Instant::now();
    while displays.borrow().is_empty() || c.frames == 0 {
        let displays = displays.clone();
        c.look(move |u| {
            if let Update::Displays { displays: d, .. } = u {
                displays.borrow_mut().clone_from(d);
            }
        });
        assert!(began.elapsed() < Duration::from_secs(60), "no picture");
        std::thread::sleep(Duration::from_millis(5));
    }
    println!("connected, first picture after {:.2?}", began.elapsed());
    let displays = displays.borrow().clone();
    println!("{displays:#?}");
    assert!(displays.len() >= 2 && displays.iter().all(|d| d.accepts_input));
    c.desk.send(Command::ClipboardFocus(true));
    c.rest(1500);

    for (n, shown) in displays.iter().enumerate() {
        println!("== {} {}x{}", shown.name, shown.width, shown.height);
        if c.active != shown.id {
            c.desk.send(Command::SwitchDisplay(shown.id.clone()));
            c.until("switched", 20, |c, _| c.active == shown.id);
            c.until("its picture", 20, |c, _| c.size == (shown.width, shown.height));
        }
        c.rest(700);
        c.click(0.5, 0.5);
        for letter in [KeyCode::H, KeyCode::E, KeyCode::L, KeyCode::L, KeyCode::O, KeyCode::Space] {
            c.press(letter);
        }
        c.input(InputEvent::Text { value: format!("\u{645}\u{631}\u{62d}\u{628}\u{627} on {n} ") });
        c.rest(300);
        // Held: what a keyboard that repeats sends.
        for _ in 0..12 {
            c.input(InputEvent::KeyDown { code: KeyCode::X, modifiers: KeyModifiers::NONE });
            c.rest(33);
        }
        c.input(InputEvent::KeyUp { code: KeyCode::X, modifiers: KeyModifiers::NONE });
        c.rest(300);
        let copied = format!(" [pasted on {n} \u{1F600}]");
        clipboard.copy(Content::Text(copied.clone()));
        c.paste();
        c.rest(1500);
        c.save(&format!("seen-{n}.png"));
        c.chord(KeyCode::A);
        c.chord(KeyCode::C);
        c.until("what was copied there, here", 20, |_, _| {
            matches!(clipboard.content(), Some(Content::Text(t)) if t.contains("hello") && t.contains(&copied))
        });
        println!("copied there: {:?}", clipboard.content());
        // Leaves the text as it was, and nothing selected.
        c.press(KeyCode::End);
    }

    let mut pixels = Vec::new();
    for i in 0..640 * 360u32 {
        pixels.extend([(i % 251) as u8, (i / 640 % 256) as u8, 90, 255]);
    }
    clipboard.copy(Content::Picture(Picture::from_pixels(640, 360, &pixels).unwrap()));
    c.rest(3000);
    let file = folder.path().join("from the caller.txt");
    std::fs::write(&file, vec![b'r'; 1_500_000]).unwrap();
    clipboard.copy(Content::Files(vec![file]));
    c.paste();
    c.rest(6000);

    let before = c.frames;
    for n in 0..200 {
        let t = n as f32 / 200.0;
        c.input(InputEvent::MouseMove { x: 0.2 + 0.6 * t, y: 0.5 });
        c.rest(16);
    }
    println!("{} pictures in 3.2 s of moving the pointer", c.frames - before);
    c.save("seen-last.png");
    c.desk.send(Command::EndSession);
    c.rest(1500);
}
