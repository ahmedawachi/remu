//! The input thread of a hosted session: what the controller sends is applied
//! to this computer here, in order and off the engine's loop.
//!
//! It is also where the person at this computer comes first. While they use
//! its mouse or keyboard the controller's input is dropped, not kept, and what
//! it was holding down is let go; a moment after they stop it counts again.
//! Whose turn it is, is [`Priority`]'s to say, and what may pass afterwards is
//! [`Gate`]'s; this ties the two to the hardware and to the session.
//!
//! The thread is thin. Everything it decides is in [`Worker`], which is handed
//! the time and a [`Desktop`] and can be run without either being real.

use std::any::Any;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use remu_capture::Located;
use remu_input::gate::Gate;
use remu_input::priority::Priority;
use remu_input::watch::{Sink, Watch, WatchError};
use remu_input::{InputError, InputInjector, ScreenGeometry};
use remu_proto::{ControlMessage, InputBlock, InputDevice, InputEvent, WatchOnly};
use remu_session::PeerSession;

use crate::displays::{geometry, InputTarget};
use crate::input_reach::{self, Reach};

/// Input events queued for the thread before new ones are dropped. A release
/// is never dropped: it is what lifts a key or button already down.
const QUEUE: usize = 256;

/// How long a display is taken to be where it was last found. Short enough
/// that a click made after moving a monitor in the system's settings lands on
/// it, and long enough that a stream of moves does not ask for each one.
const RELOCATE: Duration = Duration::from_millis(250);

/// How often a primary display the input backend could not measure is measured
/// again, so that granting the permission mid-session is enough.
const REMEASURE: Duration = Duration::from_millis(500);

/// How often watching the hardware is tried again after it was refused, for
/// the same reason. Only while the controller is sending something: until then
/// there is nobody to go first of.
const REWATCH: Duration = Duration::from_secs(3);

/// A watch, for as long as it is kept.
type Watching = Box<dyn Any + Send>;

/// This computer, as far as input is concerned.
trait Desktop {
    /// Asks the system, if it is time to, whether it lets input through.
    /// Answers when that is something else than it last was.
    fn check(&mut self, now: Instant) -> Option<Option<InputBlock>>;
    /// Does nothing on a system that has given no way in: what
    /// [`check`](Self::check) said about that is what there is to say.
    fn inject(&mut self, event: &InputEvent, screen: ScreenGeometry) -> Result<(), InputError>;
    /// Lifts every key and button still held down for the controller.
    fn release_all(&mut self) -> Result<(), InputError>;
    fn primary(&mut self) -> Result<ScreenGeometry, InputError>;
    fn locate(&mut self, display: &str, output: Option<&str>) -> Located;
    /// Starts telling `sink` what the hardware does, until what is returned is
    /// dropped.
    fn watch(&mut self, sink: Sink) -> Result<Watching, WatchError>;
}

/// The real one. It connects when it is first told anything and goes on trying,
/// so that a session begun before macOS allowed it works as soon as it does.
#[derive(Default)]
struct ThisDesktop {
    reach: Reach<InputInjector>,
}

impl Desktop for ThisDesktop {
    fn check(&mut self, now: Instant) -> Option<Option<InputBlock>> {
        self.reach
            .check(now, input_reach::open, input_reach::blocked)
    }

    fn inject(&mut self, event: &InputEvent, screen: ScreenGeometry) -> Result<(), InputError> {
        let way_in = self.reach.injector();
        way_in.map_or(Ok(()), |i| i.inject(event, screen))
    }

    fn release_all(&mut self) -> Result<(), InputError> {
        self.reach.injector().map_or(Ok(()), |i| i.release_all())
    }

    fn primary(&mut self) -> Result<ScreenGeometry, InputError> {
        remu_input::primary_geometry()
    }

    fn locate(&mut self, display: &str, output: Option<&str>) -> Located {
        remu_capture::locate(display, output)
    }

    fn watch(&mut self, sink: Sink) -> Result<Watching, WatchError> {
        Ok(Box::new(Watch::start(sink)?))
    }
}

enum Command {
    Event(InputEvent),
    /// Where input goes from here on: the display now shared.
    Target(InputTarget),
    /// Whether the person here goes first.
    PersonFirst(bool),
    /// Say again how it stands, to a controller that could not hear it before.
    Announce,
    /// The person here started using it; [`Priority`] has the rest.
    Look,
}

/// What the thread has to tell the session.
#[derive(Debug)]
enum Notice {
    /// The controller's input is being dropped because of what the person here
    /// is using, or no longer is.
    Held(Option<InputDevice>),
    /// This system throws the controller's input away, and why, or no longer
    /// does.
    Blocked(Option<InputBlock>),
    /// This computer will not say when it is being used, so the controller is
    /// not going to wait for anybody.
    CannotTell(WatchError),
}

/// The engine's end of the input thread. Dropping the last one ends the
/// thread, which releases whatever is still held on this computer and stops
/// watching the hardware.
#[derive(Clone)]
pub struct HostInput {
    /// Shared rather than cloned, so that the watch can send without being a
    /// reason for the thread to go on: it only has a weak one.
    tx: Arc<mpsc::Sender<Command>>,
    queued: Arc<AtomicUsize>,
    priority: Arc<Mutex<Priority>>,
}

impl HostInput {
    /// Starts the thread for a session with `peer`, which is told whenever the
    /// person here takes over and stops, and whenever this system stops letting
    /// its input through and starts again. `complain` is for this computer's own
    /// user, in words.
    pub fn start(
        peer: Arc<PeerSession>,
        complain: impl Fn(String) + Send + 'static,
    ) -> Result<Self, String> {
        // One task sends all of it, so that the last thing the controller hears
        // is the last thing that happened.
        let (notices, mut told) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Some(notice) = told.recv().await {
                let message = match notice {
                    Notice::Held(by) => ControlMessage::InputHeld { by },
                    Notice::Blocked(blocked) => ControlMessage::InputStatus { blocked },
                    Notice::CannotTell(err) => {
                        complain(format!(
                            "Remote control won't pause while you use this computer: {err}"
                        ));
                        continue;
                    }
                };
                // Before the channels are open this fails, and it is announced
                // again when they are.
                if let Err(err) = peer.send_control(&message).await {
                    tracing::debug!(%err, "could not say how input stands");
                }
            }
        });
        let notify = move |notice| {
            let _ = notices.send(notice);
        };

        let (input, commands) = Self::unstarted();
        let mut worker = Worker::new(ThisDesktop::default(), &input, Box::new(notify));
        let queued = Arc::clone(&input.queued);
        std::thread::Builder::new()
            .name("remu-input".into())
            .spawn(move || run(&commands, &queued, &mut worker))
            .map_err(|e| format!("could not start the input thread: {e}"))?;
        Ok(input)
    }

    fn unstarted() -> (Self, mpsc::Receiver<Command>) {
        let (tx, commands) = mpsc::channel();
        let input = Self {
            tx: Arc::new(tx),
            queued: Arc::new(AtomicUsize::new(0)),
            priority: Arc::new(Mutex::new(Priority::new())),
        };
        (input, commands)
    }

    pub fn event(&self, event: InputEvent) {
        let lifts = matches!(
            event,
            InputEvent::ReleaseAll | InputEvent::KeyUp { .. } | InputEvent::MouseUp { .. }
        );
        if !lifts && self.queued.load(Ordering::Acquire) >= QUEUE {
            tracing::trace!("the injector is behind; dropping an input event");
            return;
        }
        self.queued.fetch_add(1, Ordering::AcqRel);
        if self.tx.send(Command::Event(event)).is_err() {
            self.queued.fetch_sub(1, Ordering::AcqRel);
        }
    }

    pub fn target(&self, target: InputTarget) {
        let _ = self.tx.send(Command::Target(target));
    }

    /// Whether the controller waits while the person here uses this computer.
    /// Off, the hardware is not watched at all.
    pub fn person_first(&self, on: bool) {
        let _ = self.tx.send(Command::PersonFirst(on));
    }

    /// The controller can hear from now on: tell it, if there is anything that
    /// keeps its input from counting.
    pub fn announce(&self) {
        let _ = self.tx.send(Command::Announce);
    }

    /// Whether the controller's input is being dropped right now.
    pub fn held_back(&self) -> bool {
        lock(&self.priority).held_by().is_some()
    }
}

/// A thread that panicked while holding this left nothing half done in it:
/// every change is one assignment.
fn lock(priority: &Mutex<Priority>) -> MutexGuard<'_, Priority> {
    priority.lock().unwrap_or_else(PoisonError::into_inner)
}

fn run<D: Desktop>(
    commands: &mpsc::Receiver<Command>,
    queued: &AtomicUsize,
    worker: &mut Worker<D>,
) {
    loop {
        // While nobody is waited for there is no clock running here either.
        let command = match worker.wake_at() {
            None => commands.recv().map_err(|_| RecvTimeoutError::Disconnected),
            Some(at) => commands.recv_timeout(at.saturating_duration_since(Instant::now())),
        };
        match command {
            Ok(command) => {
                if matches!(command, Command::Event(_)) {
                    queued.fetch_sub(1, Ordering::AcqRel);
                }
                worker.handle(command, Instant::now());
            }
            Err(RecvTimeoutError::Timeout) => worker.look(Instant::now()),
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    worker.finish();
}

/// Where input is placed, kept as fresh as the desktop it is placed on.
struct Placement {
    target: InputTarget,
    at: Option<ScreenGeometry>,
    asked: Option<Instant>,
    /// Its input being dropped has been logged.
    said: bool,
}

impl Placement {
    fn new() -> Self {
        Self {
            target: InputTarget::Unreachable(WatchOnly::PlaceUnknown),
            at: None,
            asked: None,
            said: false,
        }
    }

    fn aim(&mut self, target: InputTarget) {
        *self = Self {
            target,
            ..Self::new()
        };
    }

    /// The rectangle to place input in now, if there is one.
    fn screen(&mut self, desktop: &mut impl Desktop, now: Instant) -> Option<ScreenGeometry> {
        let older_than = |age| {
            self.asked
                .is_none_or(|at| now.saturating_duration_since(at) >= age)
        };
        match &self.target {
            InputTarget::Display { id, output, listed } if older_than(RELOCATE) => {
                self.asked = Some(now);
                self.at = match desktop.locate(id, output.as_deref()) {
                    Located::At(rect) => Some(geometry(rect)),
                    Located::Unknown => Some(*listed),
                    // Unplugged. The capture side finds out as well and shows
                    // another display; until then a click has nowhere to go.
                    Located::Gone => None,
                };
            }
            InputTarget::Primary if self.at.is_none() && older_than(REMEASURE) => {
                self.asked = Some(now);
                self.at = desktop
                    .primary()
                    .inspect_err(|err| tracing::debug!(%err, "cannot measure the primary display"))
                    .ok();
            }
            _ => {}
        }
        if self.at.is_none() && !std::mem::replace(&mut self.said, true) {
            tracing::debug!(target = ?self.target, "the shared display has no place; dropping input");
        }
        self.at
    }
}

/// What the thread does with each command.
struct Worker<D> {
    desktop: D,
    placement: Placement,
    gate: Gate,
    /// Whose turn it is, as the hardware has it. The watch changes it from a
    /// thread of its own, so that the turn passes the moment they touch
    /// something and not when this thread gets round to it.
    priority: Arc<Mutex<Priority>>,
    /// What this thread, the gate and the controller were last told of it.
    held: Option<InputDevice>,
    /// What the controller was last told about this system letting it in.
    blocked: Option<InputBlock>,
    /// Whether the person here goes first, by the settings.
    person_first: bool,
    watching: Option<Watching>,
    /// When watching was last refused.
    refused: Option<Instant>,
    complained: bool,
    /// For the watch to wake this thread with.
    waker: Weak<mpsc::Sender<Command>>,
    notify: Box<dyn Fn(Notice) + Send>,
}

impl<D: Desktop> Worker<D> {
    fn new(desktop: D, input: &HostInput, notify: Box<dyn Fn(Notice) + Send>) -> Self {
        Self {
            desktop,
            placement: Placement::new(),
            gate: Gate::new(),
            priority: Arc::clone(&input.priority),
            held: None,
            blocked: None,
            person_first: false,
            watching: None,
            refused: None,
            complained: false,
            waker: Arc::downgrade(&input.tx),
            notify,
        }
    }

    /// When [`look`](Self::look) is needed next, if nothing else happens.
    fn wake_at(&self) -> Option<Instant> {
        lock(&self.priority).wake_at()
    }

    fn handle(&mut self, command: Command, now: Instant) {
        // Whatever it is: a turn that has changed hands since comes first.
        self.look(now);
        // Also for the first command, which names the display: the controller
        // is told before it has pressed anything.
        if let Some(blocked) = self.desktop.check(now) {
            self.blocked = blocked;
            (self.notify)(Notice::Blocked(blocked));
        }
        match command {
            Command::Target(target) => self.placement.aim(target),
            Command::Event(event) => self.event(&event, now),
            Command::PersonFirst(on) => self.set_person_first(on, now),
            Command::Announce => {
                if self.blocked.is_some() {
                    (self.notify)(Notice::Blocked(self.blocked));
                }
                if self.held.is_some() {
                    (self.notify)(Notice::Held(self.held));
                }
            }
            Command::Look => {}
        }
    }

    /// Catches up with whose turn it is.
    fn look(&mut self, now: Instant) {
        let held = {
            let mut priority = lock(&self.priority);
            priority.tick(now);
            priority.held_by()
        };
        match (self.held, held) {
            (None, Some(_)) => {
                self.gate.close();
                self.release_all();
            }
            (Some(_), None) => self.gate.open(),
            // Theirs all along, or nobody's.
            _ => return,
        }
        self.held = held;
        (self.notify)(Notice::Held(held));
    }

    fn event(&mut self, event: &InputEvent, now: Instant) {
        if self.person_first && self.watching.is_none() {
            self.watch(now);
        }
        if !self.gate.admits(event) {
            return;
        }
        // Needs no place, and has to work when there is none.
        if matches!(event, InputEvent::ReleaseAll) {
            self.release_all();
            return;
        }
        let Some(screen) = self.placement.screen(&mut self.desktop, now) else {
            return;
        };
        if let Err(err) = self.desktop.inject(event, screen) {
            tracing::debug!(%err, "input injection failed");
        }
    }

    fn set_person_first(&mut self, on: bool, now: Instant) {
        if on == self.person_first {
            return;
        }
        self.person_first = on;
        self.refused = None;
        if on {
            self.watch(now);
        } else {
            self.watching = None;
            *lock(&self.priority) = Priority::new();
            self.look(now);
        }
    }

    /// Starts watching the hardware, unless that was refused a moment ago.
    fn watch(&mut self, now: Instant) {
        if self
            .refused
            .is_some_and(|at| now.saturating_duration_since(at) < REWATCH)
        {
            return;
        }
        let (priority, waker) = (Arc::clone(&self.priority), self.waker.clone());
        let sink = move |activity| {
            let changed = lock(&priority).saw(activity, Instant::now()).is_some();
            // Only a change is worth waking anybody for: a mouse reports up to
            // eight thousand times a second.
            if let (true, Some(waker)) = (changed, waker.upgrade()) {
                let _ = waker.send(Command::Look);
            }
        };
        match self.desktop.watch(Box::new(sink)) {
            Ok(watching) => self.watching = Some(watching),
            Err(err) => {
                tracing::debug!(%err, "cannot tell when this computer is being used");
                self.refused = Some(now);
                // The other two are not news here: without Accessibility
                // nobody is controlling anything, and Settings says what this
                // system cannot do.
                let news = matches!(err, WatchError::Refused(_));
                if news && !std::mem::replace(&mut self.complained, true) {
                    (self.notify)(Notice::CannotTell(err));
                }
            }
        }
    }

    fn release_all(&mut self) {
        if let Err(err) = self.desktop.release_all() {
            tracing::debug!(%err, "releasing held input failed");
        }
    }

    /// The session is over.
    fn finish(&mut self) {
        self.watching = None;
        // Enigo releases on drop as well; saying it here does not depend on
        // that default.
        self.release_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use remu_capture::DesktopRect;
    use remu_input::priority::{Activity, QUIET};
    use remu_proto::{KeyCode, KeyModifiers, MouseButton};

    const HD: ScreenGeometry = ScreenGeometry {
        width: 1920,
        height: 1080,
        origin_x: 0,
        origin_y: 0,
    };

    #[derive(Default)]
    struct Fake {
        injected: Vec<(InputEvent, ScreenGeometry)>,
        released: usize,
        /// Where each display is, `None` for one that has been unplugged.
        /// Not listed at all is a platform that does not say.
        places: Vec<(String, Option<ScreenGeometry>)>,
        located: usize,
        primary: Option<ScreenGeometry>,
        measured: usize,
        /// What this system says about letting input in, from its next word.
        blocked: Option<InputBlock>,
        said: Option<InputBlock>,
        hand: Hand,
        /// Refuse to be watched, this many times.
        refusals: usize,
        watches: usize,
    }

    /// The person at the computer: what they do goes to whoever is watching.
    #[derive(Clone, Default)]
    struct Hand(Arc<Mutex<Option<Sink>>>);

    impl Hand {
        fn does(&self, activity: Activity) {
            if let Some(sink) = self.0.lock().unwrap().as_mut() {
                sink(activity);
            }
        }

        fn is_watched(&self) -> bool {
            self.0.lock().unwrap().is_some()
        }
    }

    /// The fake's watch: over once it is dropped, as a real one is.
    struct Watched(Hand);

    impl Drop for Watched {
        fn drop(&mut self) {
            *self.0 .0.lock().unwrap() = None;
        }
    }

    impl Desktop for Fake {
        fn check(&mut self, _now: Instant) -> Option<Option<InputBlock>> {
            let was = std::mem::replace(&mut self.said, self.blocked);
            (was != self.blocked).then_some(self.blocked)
        }

        fn inject(&mut self, event: &InputEvent, screen: ScreenGeometry) -> Result<(), InputError> {
            self.injected.push((event.clone(), screen));
            Ok(())
        }

        fn release_all(&mut self) -> Result<(), InputError> {
            self.released += 1;
            Ok(())
        }

        fn primary(&mut self) -> Result<ScreenGeometry, InputError> {
            self.measured += 1;
            self.primary.ok_or(InputError::InvalidGeometry {
                width: 0,
                height: 0,
            })
        }

        fn locate(&mut self, display: &str, _output: Option<&str>) -> Located {
            self.located += 1;
            match self.places.iter().find(|(id, _)| id == display) {
                Some((_, Some(at))) => Located::At(DesktopRect {
                    x: at.origin_x,
                    y: at.origin_y,
                    width: at.width,
                    height: at.height,
                }),
                Some((_, None)) => Located::Gone,
                None => Located::Unknown,
            }
        }

        fn watch(&mut self, sink: Sink) -> Result<Watching, WatchError> {
            self.watches += 1;
            if self.refusals > 0 {
                self.refusals -= 1;
                return Err(WatchError::Refused("no".into()));
            }
            *self.hand.0.lock().unwrap() = Some(sink);
            Ok(Box::new(Watched(self.hand.clone())))
        }
    }

    /// A worker on `desktop`, what it has told the session, and the end that
    /// keeps it going.
    struct Rig {
        worker: Worker<Fake>,
        told: Arc<Mutex<Vec<String>>>,
        input: HostInput,
        commands: mpsc::Receiver<Command>,
    }

    fn rig(desktop: Fake) -> Rig {
        let (input, commands) = HostInput::unstarted();
        let told = Arc::new(Mutex::new(Vec::new()));
        let saying = Arc::clone(&told);
        let notify = move |notice: Notice| {
            saying.lock().unwrap().push(match notice {
                Notice::Held(Some(by)) => format!("held by {by:?}"),
                Notice::Held(None) => "free".to_owned(),
                Notice::Blocked(Some(why)) => format!("blocked: {why:?}"),
                Notice::Blocked(None) => "let in".to_owned(),
                Notice::CannotTell(why) => format!("cannot tell: {why}"),
            });
        };
        Rig {
            worker: Worker::new(desktop, &input, Box::new(notify)),
            told,
            input,
            commands,
        }
    }

    impl Rig {
        /// Hosting on the only screen, with the person here first.
        fn hosting(desktop: Fake) -> Self {
            let mut rig = rig(desktop);
            let now = Instant::now();
            rig.worker
                .handle(Command::Target(display("portal", HD)), now);
            rig.worker.handle(Command::PersonFirst(true), now);
            rig
        }

        fn hand(&self) -> Hand {
            self.worker.desktop.hand.clone()
        }

        /// What of `events` was injected, sent at `now`.
        fn sends(&mut self, now: Instant, events: &[InputEvent]) -> Vec<InputEvent> {
            self.worker.desktop.injected.clear();
            for event in events {
                self.worker.handle(Command::Event(event.clone()), now);
            }
            let injected = self.worker.desktop.injected.drain(..);
            injected.map(|(event, _)| event).collect()
        }

        fn told(&self) -> Vec<String> {
            std::mem::take(&mut *self.told.lock().unwrap())
        }
    }

    fn at(origin_x: i32, origin_y: i32) -> ScreenGeometry {
        ScreenGeometry {
            origin_x,
            origin_y,
            ..HD
        }
    }

    fn display(id: &str, listed: ScreenGeometry) -> InputTarget {
        InputTarget::Display {
            id: id.into(),
            output: None,
            listed,
        }
    }

    const MOVE: InputEvent = InputEvent::MouseMove { x: 0.5, y: 0.5 };

    /// The screens a run of moves, one every `apart`, was placed in.
    fn screens(worker: &mut Worker<Fake>, from: Instant, apart: Duration, n: u32) -> Vec<i32> {
        worker.desktop.injected.clear();
        for i in 0..n {
            worker.handle(Command::Event(MOVE), from + apart * i);
        }
        let placed = worker.desktop.injected.iter();
        placed.map(|(_, screen)| screen.origin_x).collect()
    }

    #[test]
    fn input_follows_a_display_that_is_moved_while_it_is_shared() {
        let mut worker = rig(Fake {
            places: vec![("display:2".into(), Some(at(1920, 0)))],
            ..Fake::default()
        })
        .worker;
        let now = Instant::now();
        worker.handle(Command::Target(display("display:2", at(1920, 0))), now);
        let ms = Duration::from_millis;
        assert_eq!(screens(&mut worker, now, ms(10), 3), [1920; 3]);

        // Dragged to the other side in the system's settings.
        worker.desktop.places[0].1 = Some(at(-1920, 0));
        assert_eq!(
            screens(&mut worker, now + RELOCATE, ms(10), 2),
            [-1920, -1920]
        );
    }

    #[test]
    fn a_stream_of_moves_asks_where_the_display_is_a_few_times_a_second() {
        let mut worker = rig(Fake {
            places: vec![("display:2".into(), Some(HD))],
            ..Fake::default()
        })
        .worker;
        let now = Instant::now();
        worker.handle(Command::Target(display("display:2", HD)), now);
        assert_eq!(
            screens(&mut worker, now, Duration::from_millis(1), 1000).len(),
            1000
        );
        assert_eq!(worker.desktop.located, 4);
    }

    #[test]
    fn a_display_that_is_gone_takes_no_clicks_and_neither_does_the_one_beside_it() {
        let mut worker = rig(Fake {
            places: vec![("display:2".into(), None)],
            ..Fake::default()
        })
        .worker;
        let now = Instant::now();
        worker.handle(Command::Target(display("display:2", at(1920, 0))), now);
        assert!(screens(&mut worker, now, Duration::ZERO, 3).is_empty());

        // The capture side has moved the session on.
        worker.handle(Command::Target(display("display:1", HD)), now);
        assert_eq!(screens(&mut worker, now, Duration::ZERO, 1), [0]);
    }

    #[test]
    fn a_platform_that_does_not_say_where_a_display_is_now_keeps_where_it_was_listed() {
        let mut worker = rig(Fake::default()).worker;
        let now = Instant::now();
        worker.handle(Command::Target(display("portal", at(1920, 0))), now);
        assert_eq!(
            screens(&mut worker, now, Duration::from_secs(1), 2),
            [1920, 1920]
        );
    }

    #[test]
    fn a_primary_that_cannot_be_measured_is_tried_again_until_it_can() {
        let mut worker = rig(Fake::default()).worker;
        let now = Instant::now();
        worker.handle(Command::Target(InputTarget::Primary), now);
        assert!(screens(&mut worker, now, Duration::from_millis(1), 100).is_empty());
        assert_eq!(worker.desktop.measured, 1, "not once per event");

        // The permission is granted while the session is up.
        worker.desktop.primary = Some(HD);
        let later = now + REMEASURE;
        assert_eq!(
            screens(&mut worker, later, Duration::from_millis(1), 2),
            [0, 0]
        );
        assert_eq!(worker.desktop.measured, 2, "measured once, then known");
    }

    #[test]
    fn a_display_that_cannot_be_placed_never_asks_the_system_and_still_lets_go() {
        let mut worker = rig(Fake {
            primary: Some(HD),
            ..Fake::default()
        })
        .worker;
        let now = Instant::now();
        let nowhere = InputTarget::Unreachable(WatchOnly::PlaceUnknown);
        worker.handle(Command::Target(nowhere), now);
        assert!(screens(&mut worker, now, Duration::from_secs(1), 5).is_empty());
        assert_eq!((worker.desktop.measured, worker.desktop.located), (0, 0));

        worker.handle(Command::Event(InputEvent::ReleaseAll), now);
        assert_eq!(worker.desktop.released, 1);
    }

    #[test]
    fn a_flooded_thread_still_takes_the_events_that_lift_a_key() {
        let (input, commands) = HostInput::unstarted();
        input.queued.store(QUEUE, Ordering::Release);
        input.event(MOVE);
        input.event(InputEvent::KeyUp {
            code: KeyCode::A,
            modifiers: KeyModifiers::default(),
        });
        input.event(InputEvent::ReleaseAll);
        let got: Vec<_> = commands
            .try_iter()
            .map(|command| match command {
                Command::Event(event) => event,
                _ => panic!("only events were sent"),
            })
            .collect();
        assert_eq!(
            got.len(),
            2,
            "the move is dropped, the release and key-up are not"
        );
        assert!(matches!(got[0], InputEvent::KeyUp { .. }));
        assert!(matches!(got[1], InputEvent::ReleaseAll));
    }

    fn press() -> InputEvent {
        InputEvent::MouseDown {
            button: MouseButton::Left,
            x: 0.5,
            y: 0.5,
        }
    }

    fn lift() -> InputEvent {
        InputEvent::MouseUp {
            button: MouseButton::Left,
            x: 0.9,
            y: 0.9,
        }
    }

    #[test]
    fn the_person_here_takes_over_mid_drag_and_the_controller_goes_on_from_nothing_held() {
        let mut rig = Rig::hosting(Fake::default());
        let now = Instant::now();
        assert_eq!(rig.sends(now, &[MOVE, press(), MOVE]).len(), 3);
        assert_eq!(rig.worker.desktop.released, 0);
        assert_eq!(rig.worker.wake_at(), None, "no clock runs for nobody");

        rig.hand().does(Activity::Moved { dx: 40.0, dy: 0.0 });
        assert!(rig.input.held_back(), "at once, before the thread has run");
        assert!(matches!(rig.commands.try_recv(), Ok(Command::Look)));
        let now = Instant::now();
        assert!(rig
            .sends(
                now,
                &[
                    MOVE,
                    lift(),
                    press(),
                    InputEvent::Wheel { dx: 0.0, dy: 1.0 }
                ]
            )
            .is_empty());
        assert_eq!(rig.worker.desktop.released, 1, "the button came up here");
        assert_eq!(rig.told(), ["held by Mouse"]);

        // They stop. Over there the button is still down.
        let later = now + QUIET;
        assert!(rig.worker.wake_at().is_some_and(|at| at <= later));
        rig.worker.look(later);
        assert_eq!(rig.told(), ["free"]);
        assert!(!rig.input.held_back());
        assert_eq!(rig.worker.wake_at(), None);
        assert_eq!(rig.sends(later, &[MOVE, lift()]), [MOVE]);
        assert_eq!(rig.sends(later, &[press(), lift()]).len(), 2);
    }

    #[test]
    fn an_event_that_beats_the_wake_up_finds_the_turn_already_passed() {
        let mut rig = Rig::hosting(Fake::default());
        rig.hand().does(Activity::Key);
        // Sent before the thread saw anything, handled after.
        assert!(rig.sends(Instant::now(), &[press()]).is_empty());
        assert_eq!(rig.told(), ["held by Keyboard"]);
        assert_eq!(rig.worker.desktop.released, 1);
    }

    #[test]
    fn a_long_turn_is_told_once_and_nothing_is_said_for_a_trembling_mouse() {
        let mut rig = Rig::hosting(Fake::default());
        for _ in 0..500 {
            rig.hand().does(Activity::Moved { dx: 1.0, dy: 0.0 });
            rig.hand().does(Activity::Moved { dx: -1.0, dy: 0.0 });
        }
        assert!(rig.commands.try_recv().is_err(), "nobody was woken");
        for _ in 0..500 {
            rig.hand().does(Activity::Moved { dx: 5.0, dy: 5.0 });
        }
        assert_eq!(rig.commands.try_iter().count(), 1);
        rig.worker.look(Instant::now());
        rig.worker.look(Instant::now());
        assert_eq!(rig.told(), ["held by Mouse"]);
    }

    #[test]
    fn a_controller_that_connects_during_a_turn_is_told_and_otherwise_hears_nothing() {
        let mut rig = Rig::hosting(Fake::default());
        let now = Instant::now();
        rig.worker.handle(Command::Announce, now);
        assert!(rig.told().is_empty());
        rig.hand().does(Activity::Button { down: true });
        rig.worker.look(now);
        rig.told();
        rig.worker.handle(Command::Announce, now);
        assert_eq!(rig.told(), ["held by Mouse"]);
    }

    #[test]
    fn a_system_that_lets_nothing_in_is_reported_before_a_key_is_pressed_and_when_it_does() {
        let mut rig = rig(Fake {
            blocked: Some(InputBlock::NotAllowed),
            ..Fake::default()
        });
        let now = Instant::now();
        rig.worker
            .handle(Command::Target(display("portal", HD)), now);
        assert_eq!(rig.told(), ["blocked: NotAllowed"]);
        // Said into a channel that was not open yet.
        rig.worker.handle(Command::Announce, now);
        assert_eq!(rig.told(), ["blocked: NotAllowed"]);
        rig.sends(now, &[MOVE, MOVE]);
        assert!(rig.told().is_empty(), "once is enough");

        rig.worker.desktop.blocked = None;
        rig.sends(now, &[MOVE]);
        assert_eq!(rig.told(), ["let in"]);
        rig.worker.handle(Command::Announce, now);
        assert!(rig.told().is_empty(), "nothing is in the way any more");
    }

    #[test]
    fn a_window_that_keeps_input_out_is_reported_while_the_person_here_uses_it() {
        let mut rig = Rig::hosting(Fake::default());
        let now = Instant::now();
        // They started something as administrator, with the mouse.
        rig.hand().does(Activity::Button { down: true });
        rig.worker.desktop.blocked = Some(InputBlock::Elevated);
        assert!(rig.sends(now, &[MOVE]).is_empty());
        assert_eq!(rig.told(), ["held by Mouse", "blocked: Elevated"]);
        rig.worker.handle(Command::Announce, now);
        assert_eq!(rig.told(), ["blocked: Elevated", "held by Mouse"]);
    }

    #[test]
    fn switching_it_off_gives_control_back_and_stops_watching() {
        let mut rig = Rig::hosting(Fake::default());
        let now = Instant::now();
        assert!(rig.hand().is_watched());
        rig.hand().does(Activity::Key);
        rig.worker.look(now);
        rig.told();

        rig.worker.handle(Command::PersonFirst(false), now);
        assert!(!rig.hand().is_watched());
        assert_eq!(rig.told(), ["free"]);
        assert_eq!(rig.sends(now, &[MOVE]), [MOVE]);
        assert_eq!(rig.worker.desktop.watches, 1, "and does not start again");

        rig.worker.handle(Command::PersonFirst(true), now);
        assert!(rig.hand().is_watched());
    }

    #[test]
    fn nothing_is_watched_unless_the_person_here_goes_first() {
        let mut rig = rig(Fake::default());
        let now = Instant::now();
        rig.worker
            .handle(Command::Target(display("portal", HD)), now);
        assert_eq!(rig.sends(now, &[MOVE]), [MOVE]);
        assert_eq!(rig.worker.desktop.watches, 0);
    }

    #[test]
    fn a_computer_that_cannot_tell_is_controlled_as_before_and_says_so_once() {
        let mut rig = Rig::hosting(Fake {
            refusals: 2,
            ..Fake::default()
        });
        let now = Instant::now();
        assert_eq!(rig.sends(now, &[press(), lift()]).len(), 2);
        assert_eq!(rig.worker.desktop.watches, 1, "not asked for every event");
        assert_eq!(rig.sends(now + REWATCH, &[MOVE]).len(), 1);
        assert_eq!(rig.worker.desktop.watches, 2);
        assert_eq!(rig.told(), ["cannot tell: the system refused: no"]);

        // The third time it works.
        assert_eq!(rig.sends(now + REWATCH * 3, &[MOVE]).len(), 1);
        assert!(rig.hand().is_watched());
    }

    /// Runs the thread's loop to its end, which it only reaches if nothing but
    /// the engine's own handle keeps it going: a watch that could still send
    /// would be there for ever, and with it the hook on the mouse.
    #[test]
    fn the_thread_ends_with_the_session_lets_go_and_stops_watching() {
        let hand = Hand::default();
        let Rig {
            mut worker,
            input,
            commands,
            ..
        } = rig(Fake {
            hand: hand.clone(),
            ..Fake::default()
        });
        input.target(display("portal", HD));
        input.person_first(true);
        input.event(MOVE);
        let queued = Arc::clone(&input.queued);
        let watched = {
            let hand = hand.clone();
            std::thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(5);
                while !hand.is_watched() && Instant::now() < deadline {
                    std::thread::yield_now();
                }
                let seen = hand.is_watched();
                drop(input);
                seen
            })
        };
        run(&commands, &queued, &mut worker);
        assert!(watched.join().unwrap(), "it was watching");
        assert!(!hand.is_watched());
        assert_eq!(worker.desktop.injected.len(), 1);
        assert_eq!(worker.desktop.released, 1);
        assert_eq!(queued.load(Ordering::Acquire), 0);
    }
}
