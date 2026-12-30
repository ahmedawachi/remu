//! Which of the host's displays is shared, and whether the controller may
//! move the session to another.
//!
//! A switch request is where peer input meets the OS: the id in it came off
//! the wire, and acting on it opens a capture stream. So every rule is
//! checked here, in plain data, before anything is opened — above all that
//! the id is one this host announced itself. Junk from a peer never reaches
//! the OS, and a Linux host, which announces only the portal's one screen,
//! can never be made to reopen the portal dialog.

use std::time::{Duration, Instant};

use remu_capture::{DesktopRect, DisplayTarget, FitWithin};
use remu_input::ScreenGeometry;
use remu_proto::{DisplayInfo, DisplaySwitchError, WatchOnly};

/// Longest display id a request may carry. Real ones are `display:<u32>`.
pub const MAX_DISPLAY_ID_BYTES: usize = 64;

/// The least time between two switch requests the host acts on. Opening a
/// capture stream is not free, and a peer could otherwise ask for one per
/// message.
pub const MIN_SWITCH_INTERVAL: Duration = Duration::from_millis(250);

/// What the encoder can take, which is what a shared display has to fit.
pub const ENCODER_FIT: FitWithin = FitWithin {
    long_edge: remu_codec::MAX_LONG_EDGE,
    short_edge: remu_codec::MAX_SHORT_EDGE,
};

/// Where input for a display goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputTarget {
    /// The display's own rectangle, as the OS reported it when the display was
    /// listed. The other two are for asking where it is now.
    Display {
        id: String,
        output: Option<String>,
        listed: ScreenGeometry,
    },
    /// The primary display, measured by the input backend itself.
    Primary,
    /// Somewhere input cannot be placed: the display can be watched only.
    Unreachable(WatchOnly),
}

/// Where input goes while `target` is shared.
///
/// Only a display whose rectangle is known, or the primary one, can take
/// input. Anything else is announced as view only, and why, rather than taking
/// clicks meant for it onto another screen.
pub fn input_target(target: &DisplayTarget) -> InputTarget {
    target_among(target, remu_input::x11_monitors)
}

/// [`input_target`], given what X11 says its monitors are, where there is one.
fn target_among(
    target: &DisplayTarget,
    monitors: impl FnOnce() -> Option<Vec<ScreenGeometry>>,
) -> InputTarget {
    match target.desktop_rect {
        Some(rect) => InputTarget::Display {
            id: target.id.clone(),
            output: target.output.clone(),
            listed: geometry(rect),
        },
        None if target.id == remu_capture::PORTAL_DISPLAY_ID => {
            monitors().map_or(InputTarget::Primary, |all| picked_in_portal(target, &all))
        }
        None if target.primary => InputTarget::Primary,
        None => InputTarget::Unreachable(WatchOnly::PlaceUnknown),
    }
}

/// Which of `monitors` the user picked in the desktop portal's dialog.
///
/// The portal hands over a picture and not where it is from, so its size is
/// all there is to go by. That settles it unless two monitors are the same
/// size, and it catches the user having picked a window instead, where every
/// click would land beside what it was aimed at.
fn picked_in_portal(shown: &DisplayTarget, monitors: &[ScreenGeometry]) -> InputTarget {
    if shown.width == 0 || shown.height == 0 {
        // Nothing has been captured yet; it is asked again at the first frame.
        return InputTarget::Primary;
    }
    let same = |monitor: &&ScreenGeometry| {
        monitor.width.abs_diff(shown.width) <= 1 && monitor.height.abs_diff(shown.height) <= 1
    };
    let at = |monitor: ScreenGeometry| InputTarget::Display {
        id: shown.id.clone(),
        output: shown.output.clone(),
        listed: monitor,
    };
    let mut alike = monitors.iter().filter(same);
    match (alike.next(), alike.next(), monitors) {
        (Some(only), None, _) => at(*only),
        (Some(_), Some(_), _) => InputTarget::Unreachable(WatchOnly::TwoAlike),
        // The only monitor there is, streamed at a scale of its own.
        (None, _, [only]) if same_shape(shown, only) => at(*only),
        (None, _, _) => InputTarget::Unreachable(WatchOnly::NotAScreen),
    }
}

fn same_shape(shown: &DisplayTarget, monitor: &ScreenGeometry) -> bool {
    let shape = |width: u32, height: u32| f64::from(width) / f64::from(height.max(1));
    let (a, b) = (
        shape(shown.width, shown.height),
        shape(monitor.width, monitor.height),
    );
    (a - b).abs() <= 0.01 * b
}

/// A rectangle from the capture side, in the injector's terms. Both are in the
/// units pointer events are placed in.
pub fn geometry(rect: DesktopRect) -> ScreenGeometry {
    ScreenGeometry {
        width: rect.width,
        height: rect.height,
        origin_x: rect.x,
        origin_y: rect.y,
    }
}

/// `target` as the controller is told about it: at the size it will be
/// streamed at, and whether it takes input.
pub fn display_info(target: &DisplayTarget) -> DisplayInfo {
    let blocked = match input_target(target) {
        InputTarget::Unreachable(why) => Some(why),
        InputTarget::Display { .. } | InputTarget::Primary => None,
    };
    remu_capture::to_display_info(target, Some(ENCODER_FIT), blocked)
}

/// Whether frames of this size can be streamed. A size of zero is one not
/// known until capture starts, and capture is left to find out.
pub fn fits_encoder(width: u32, height: u32) -> bool {
    width == 0 || height == 0 || remu_codec::check_encodable(width & !1, height & !1).is_ok()
}

fn streamable(target: &DisplayTarget) -> bool {
    let (width, height) = remu_capture::streamed_size(target, Some(ENCODER_FIT));
    fits_encoder(width, height)
}

/// The display a session starts on: the primary, if it can be streamed,
/// otherwise the first that can.
pub fn initial_display(targets: &[DisplayTarget]) -> Option<&DisplayTarget> {
    targets
        .iter()
        .find(|t| t.primary && streamable(t))
        .or_else(|| targets.iter().find(|t| streamable(t)))
}

/// Where a session goes when the display it was sharing is lost: by the same
/// rule as [`initial_display`], but never back to the one that went away.
pub fn fallback_display<'a>(targets: &'a [DisplayTarget], lost: &str) -> Option<&'a DisplayTarget> {
    let others = || targets.iter().filter(move |t| t.id != lost);
    others()
        .find(|t| t.primary && streamable(t))
        .or_else(|| others().find(|t| streamable(t)))
}

/// A requested id, as it may be sent back in a refusal: unchanged, unless it
/// is too long to be a real one, in which case it is not repeated at all.
pub fn echo(requested: &str) -> String {
    if requested.len() > MAX_DISPLAY_ID_BYTES {
        String::new()
    } else {
        requested.to_owned()
    }
}

/// What to do about a switch request that passed every check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwitchDecision {
    /// It asks for the display already shared: answer with the list.
    AlreadyShowing,
    /// Open this display and switch to it.
    Start(String),
}

/// The host's displays, as last announced, and the one being shared.
#[derive(Debug)]
pub struct HostDisplays {
    announced: Vec<DisplayTarget>,
    active: String,
    in_flight: Option<String>,
    last_request: Option<Instant>,
}

impl HostDisplays {
    pub fn new(announced: Vec<DisplayTarget>, active: String) -> Self {
        Self {
            announced,
            active,
            in_flight: None,
            last_request: None,
        }
    }

    /// Decides a request for `requested`. `permitted` is this host's own
    /// setting; the controller's view of it is never consulted.
    pub fn request(
        &mut self,
        requested: &str,
        permitted: bool,
        now: Instant,
    ) -> Result<SwitchDecision, DisplaySwitchError> {
        if !permitted {
            return Err(DisplaySwitchError::NotPermitted);
        }
        if requested.len() > MAX_DISPLAY_ID_BYTES {
            return Err(DisplaySwitchError::NoSuchDisplay);
        }
        if self.in_flight.is_some() {
            return Err(DisplaySwitchError::Busy);
        }
        if self
            .last_request
            .is_some_and(|at| now.saturating_duration_since(at) < MIN_SWITCH_INTERVAL)
        {
            return Err(DisplaySwitchError::Busy);
        }
        self.last_request = Some(now);
        if requested == self.active {
            return Ok(SwitchDecision::AlreadyShowing);
        }
        let Some(target) = self.announced.iter().find(|t| t.id == requested) else {
            return Err(DisplaySwitchError::NoSuchDisplay);
        };
        if !streamable(target) {
            return Err(DisplaySwitchError::TooLarge);
        }
        self.in_flight = Some(requested.to_owned());
        Ok(SwitchDecision::Start(requested.to_owned()))
    }

    /// `target` is now on the video track, and `listed`, when there is one,
    /// is the host's display list as of the change.
    pub fn showing(&mut self, target: DisplayTarget, listed: Option<Vec<DisplayTarget>>) {
        self.in_flight = None;
        self.active = target.id.clone();
        if let Some(list) = listed.filter(|l| !l.is_empty()) {
            self.announced = list;
        }
        match self.announced.iter_mut().find(|t| t.id == target.id) {
            // A placeholder the first frame has since measured keeps what it
            // learned, rather than going back to "unknown".
            Some(entry) if entry.width == 0 || entry.height == 0 => {
                entry.width = target.width;
                entry.height = target.height;
            }
            Some(_) => {}
            None => self.announced.push(target),
        }
    }

    /// The switch in flight did not happen; the old display is still shared.
    pub fn failed(&mut self) {
        self.in_flight = None;
    }

    /// The list and the active id, as the controller is told them.
    pub fn announcement(&self) -> (Vec<DisplayInfo>, String) {
        (
            self.announced.iter().map(display_info).collect(),
            self.active.clone(),
        )
    }

    pub fn active_target(&self) -> Option<&DisplayTarget> {
        self.announced.iter().find(|t| t.id == self.active)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn display(n: u32, width: u32, height: u32, primary: bool) -> DisplayTarget {
        DisplayTarget {
            id: format!("display:{n}"),
            name: format!("Display {n}"),
            output: None,
            width,
            height,
            primary,
            desktop_rect: None,
        }
    }

    /// Two that fit, and one — a 5K panel — that only a scaling OS can share.
    fn three() -> Vec<DisplayTarget> {
        vec![
            display(1, 3024, 1964, true),
            display(2, 1920, 1080, false),
            display(3, 5120, 2880, false),
        ]
    }

    fn hosting() -> HostDisplays {
        HostDisplays::new(three(), "display:1".into())
    }

    fn start() -> Instant {
        Instant::now()
    }

    #[test]
    fn a_switch_to_the_display_already_shared_changes_nothing() {
        let mut displays = hosting();
        assert_eq!(
            displays.request("display:1", true, start()),
            Ok(SwitchDecision::AlreadyShowing)
        );
        assert_eq!(displays.in_flight, None);
        assert_eq!(displays.announcement().1, "display:1");
    }

    #[test]
    fn a_switch_is_refused_when_the_host_does_not_allow_it() {
        let mut displays = hosting();
        for id in ["display:2", "junk", ""] {
            assert_eq!(
                displays.request(id, false, start()),
                Err(DisplaySwitchError::NotPermitted),
                "{id:?}"
            );
        }
        assert_eq!(displays.in_flight, None);
    }

    #[test]
    fn an_id_the_host_never_announced_is_no_such_display() {
        let now = start();
        for (n, id) in [
            "",
            "display:",
            "display:abc",
            "../../etc/passwd",
            "window:7",
            "\u{0}",
            "portal",
            "display:7",
        ]
        .into_iter()
        .enumerate()
        {
            let mut displays = hosting();
            let at = now + MIN_SWITCH_INTERVAL * n as u32;
            assert_eq!(
                displays.request(id, true, at),
                Err(DisplaySwitchError::NoSuchDisplay),
                "{id:?}"
            );
            assert_eq!(displays.in_flight, None, "{id:?}");
        }
    }

    #[test]
    fn an_oversized_id_is_refused_without_being_echoed() {
        let huge = "d".repeat(64 * 1024);
        assert_eq!(
            hosting().request(&huge, true, start()),
            Err(DisplaySwitchError::NoSuchDisplay)
        );
        assert_eq!(echo(&huge), "");
        assert_eq!(echo("display:1"), "display:1");
    }

    #[test]
    fn a_second_switch_while_one_is_in_flight_is_busy() {
        let mut displays = hosting();
        let now = start();
        assert_eq!(
            displays.request("display:2", true, now),
            Ok(SwitchDecision::Start("display:2".into()))
        );
        assert_eq!(
            displays.request("display:1", true, now + Duration::from_secs(5)),
            Err(DisplaySwitchError::Busy)
        );
    }

    #[test]
    fn a_flood_of_switch_requests_starts_exactly_one_switch() {
        let mut displays = hosting();
        let now = start();
        let outcomes: Vec<_> = (0..1000)
            .map(|n| {
                displays.request(
                    if n % 2 == 0 { "display:2" } else { "display:1" },
                    true,
                    now,
                )
            })
            .collect();
        let started = outcomes
            .iter()
            .filter(|o| matches!(o, Ok(SwitchDecision::Start(_))))
            .count();
        let busy = outcomes
            .iter()
            .filter(|o| **o == Err(DisplaySwitchError::Busy))
            .count();
        assert_eq!((started, busy), (1, 999));
    }

    #[test]
    fn back_to_back_switches_are_rate_limited() {
        let mut displays = hosting();
        let now = start();
        displays
            .request("display:2", true, now)
            .expect("the first starts");
        displays.showing(display(2, 1920, 1080, false), None);
        assert_eq!(
            displays.request("display:1", true, now + Duration::from_millis(100)),
            Err(DisplaySwitchError::Busy)
        );
        assert_eq!(
            displays.request("display:1", true, now + MIN_SWITCH_INTERVAL),
            Ok(SwitchDecision::Start("display:1".into()))
        );
    }

    #[test]
    fn a_display_larger_than_the_encoder_is_refused_unless_the_host_can_scale_it() {
        let mut displays = hosting();
        let outcome = displays.request("display:3", true, start());
        if remu_capture::scales_to_fit() {
            assert_eq!(outcome, Ok(SwitchDecision::Start("display:3".into())));
        } else {
            assert_eq!(outcome, Err(DisplaySwitchError::TooLarge));
        }
    }

    #[test]
    fn a_display_whose_size_is_unknown_is_left_to_capture_to_measure() {
        let mut displays = HostDisplays::new(
            vec![display(1, 1920, 1080, true), display(2, 0, 0, false)],
            "display:1".into(),
        );
        assert_eq!(
            displays.request("display:2", true, start()),
            Ok(SwitchDecision::Start("display:2".into()))
        );
    }

    #[test]
    fn a_failed_switch_keeps_the_old_display_and_frees_the_next_request() {
        let mut displays = hosting();
        let now = start();
        displays.request("display:2", true, now).expect("started");
        displays.failed();
        assert_eq!(displays.announcement().1, "display:1");
        assert_eq!(
            displays.request("display:2", true, now + MIN_SWITCH_INTERVAL),
            Ok(SwitchDecision::Start("display:2".into()))
        );
    }

    #[test]
    fn a_finished_switch_announces_the_new_display_as_active() {
        let mut displays = hosting();
        displays
            .request("display:2", true, start())
            .expect("started");
        let mut relisted = three();
        relisted[1].desktop_rect = Some(DesktopRect {
            x: 1512,
            y: 0,
            width: 1920,
            height: 1080,
        });
        displays.showing(relisted[1].clone(), Some(relisted));
        let (list, active) = displays.announcement();
        assert_eq!(active, "display:2");
        assert_eq!(list.len(), 3);
        assert!(list[0].accepts_input, "the primary takes input");
        assert!(
            list[1].accepts_input,
            "a display with a rectangle takes input"
        );
        assert!(
            !list[2].accepts_input,
            "a secondary the system did not place is view only"
        );
        assert_eq!(
            displays.active_target().map(|t| t.id.as_str()),
            Some("display:2")
        );
    }

    #[test]
    fn a_relisted_placeholder_keeps_the_size_the_first_frame_revealed() {
        let mut displays = HostDisplays::new(vec![portal(0, 0)], "portal".into());
        displays.showing(portal(2560, 1440), Some(vec![portal(0, 0)]));
        let (list, _) = displays.announcement();
        assert_eq!((list[0].width, list[0].height), (2560, 1440));
    }

    #[test]
    fn a_linux_host_never_reopens_the_portal_for_a_peer() {
        let mut displays = HostDisplays::new(vec![portal(0, 0)], "portal".into());
        let now = start();
        assert_eq!(
            displays.request("portal", true, now),
            Ok(SwitchDecision::AlreadyShowing)
        );
        assert_eq!(
            displays.request("display:1", true, now + MIN_SWITCH_INTERVAL),
            Err(DisplaySwitchError::NoSuchDisplay)
        );
    }

    #[test]
    fn a_primary_too_large_to_stream_gives_way_to_one_that_fits() {
        assert_eq!(
            initial_display(&three()).map(|t| t.id.as_str()),
            Some("display:1")
        );

        let big_primary = vec![display(1, 6016, 3384, true), display(2, 1920, 1080, false)];
        let chosen = initial_display(&big_primary).map(|t| t.id.as_str());
        if remu_capture::scales_to_fit() {
            assert_eq!(chosen, Some("display:1"), "scaled down to fit");
        } else {
            assert_eq!(chosen, Some("display:2"));
            assert_eq!(initial_display(&big_primary[..1]), None, "nothing fits");
        }
    }

    #[test]
    fn a_lost_display_falls_back_to_the_primary_and_never_to_itself() {
        let list = three();
        assert_eq!(
            fallback_display(&list, "display:2").map(|t| t.id.as_str()),
            Some("display:1")
        );
        assert_eq!(
            fallback_display(&list, "display:1").map(|t| t.id.as_str()),
            Some("display:2")
        );
        assert_eq!(fallback_display(&list[..1], "display:1"), None);
    }

    #[test]
    fn input_goes_to_a_displays_own_rectangle_only_when_the_os_reports_one() {
        let mut with_rect = display(2, 3840, 2160, false);
        with_rect.desktop_rect = Some(DesktopRect {
            x: -1920,
            y: 0,
            width: 1920,
            height: 1080,
        });
        assert_eq!(
            input_target(&with_rect),
            InputTarget::Display {
                id: "display:2".into(),
                output: None,
                listed: ScreenGeometry {
                    width: 1920,
                    height: 1080,
                    origin_x: -1920,
                    origin_y: 0
                }
            }
        );
        assert!(display_info(&with_rect).accepts_input);
        assert_eq!(
            input_target(&display(1, 1920, 1080, true)),
            InputTarget::Primary
        );
        let secondary = display(2, 1920, 1080, false);
        assert_eq!(
            input_target(&secondary),
            InputTarget::Unreachable(WatchOnly::PlaceUnknown)
        );
        let told = display_info(&secondary);
        assert!(!told.accepts_input);
        assert_eq!(told.input_block, Some(WatchOnly::PlaceUnknown));
    }

    fn portal(width: u32, height: u32) -> DisplayTarget {
        DisplayTarget {
            id: remu_capture::PORTAL_DISPLAY_ID.into(),
            name: "Screen".into(),
            output: None,
            width,
            height,
            primary: true,
            desktop_rect: None,
        }
    }

    fn monitor(width: u32, height: u32, origin_x: i32) -> ScreenGeometry {
        ScreenGeometry {
            width,
            height,
            origin_x,
            origin_y: 0,
        }
    }

    fn among(shown: &DisplayTarget, monitors: &[ScreenGeometry]) -> InputTarget {
        target_among(shown, || Some(monitors.to_vec()))
    }

    #[test]
    fn a_screen_picked_on_x11_is_found_by_its_size() {
        let two = [monitor(1920, 1080, 0), monitor(2560, 1440, 1920)];
        let at = |target: InputTarget| match target {
            InputTarget::Display { listed, .. } => listed.origin_x,
            other => panic!("not placed: {other:?}"),
        };
        assert_eq!(at(among(&portal(2560, 1440), &two)), 1920, "the second");
        assert_eq!(at(among(&portal(1920, 1080), &two)), 0, "the first");
        // A driver that hands over an even-sized picture of an odd panel.
        assert_eq!(
            at(among(
                &portal(1366, 768),
                &[monitor(1367, 768, 7), two[0], two[1]]
            )),
            7
        );
        // The one monitor there is, streamed at half its size.
        assert_eq!(at(among(&portal(1920, 1080), &[monitor(3840, 2160, 0)])), 0);
    }

    #[test]
    fn a_picture_that_could_be_of_two_screens_or_of_none_takes_no_input() {
        let twins = [monitor(1920, 1080, 0), monitor(1920, 1080, 1920)];
        assert_eq!(
            among(&portal(1920, 1080), &twins),
            InputTarget::Unreachable(WatchOnly::TwoAlike)
        );
        for monitors in [&twins[..], &twins[..1]] {
            assert_eq!(
                among(&portal(800, 600), monitors),
                InputTarget::Unreachable(WatchOnly::NotAScreen),
                "a window"
            );
        }
    }

    #[test]
    fn a_screen_picked_in_the_portal_goes_by_the_primary_until_it_is_measured() {
        let two = [monitor(1920, 1080, 0), monitor(1920, 1080, 1920)];
        assert_eq!(among(&portal(0, 0), &two), InputTarget::Primary);
        // No X11 to ask, which is Wayland: nothing better is known.
        assert_eq!(
            target_among(&portal(1920, 1080), || None),
            InputTarget::Primary
        );
    }

    #[test]
    fn frames_fit_the_encoder_by_the_encoders_own_rule() {
        assert!(fits_encoder(3840, 2160));
        assert!(fits_encoder(1921, 1081), "cropped to even first");
        assert!(fits_encoder(0, 0), "unknown until capture starts");
        assert!(!fits_encoder(3456, 2234));
        assert!(!fits_encoder(5120, 2880));
    }

    /// On real hardware: the main display's rectangle, in points, has to be
    /// the geometry the injector would have measured for the primary itself,
    /// or clicks on it would land scaled.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "needs a real display and the Accessibility permission; run with --ignored"]
    fn the_main_display_rectangle_matches_the_injectors_primary_geometry() {
        let targets = remu_capture::list_displays().expect("displays");
        let main = targets.iter().find(|t| t.primary).expect("a main display");
        let rect = main
            .desktop_rect
            .expect("macOS reports the main display's bounds");
        let measured = remu_input::primary_geometry().expect("the injector measures the primary");
        assert_eq!(
            (rect.x, rect.y),
            (0, 0),
            "the main display holds the origin"
        );
        assert_eq!((rect.width, rect.height), (measured.width, measured.height));
    }

    /// The test to run on a Windows PC with two monitors: every display that
    /// is announced as taking input is one the pointer really gets to.
    #[test]
    #[ignore = "moves the real pointer over every display; run with --ignored"]
    fn the_pointer_reaches_the_corners_of_every_display() {
        use remu_proto::InputEvent;
        let mut injector = remu_input::InputInjector::new().expect("permission to inject input");
        for target in remu_capture::list_displays().expect("displays") {
            let InputTarget::Display { listed, .. } = input_target(&target) else {
                panic!("{target:?} cannot be placed");
            };
            for (x, y) in [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0), (0.5, 0.5)] {
                injector
                    .inject(&InputEvent::MouseMove { x, y }, listed)
                    .expect("the move to be accepted");
                std::thread::sleep(Duration::from_millis(50));
                let wanted = remu_input::absolute_position(x, y, listed);
                let got = injector.pointer().expect("where the pointer is");
                assert!(
                    got.0.abs_diff(wanted.0) <= 2 && got.1.abs_diff(wanted.1) <= 2,
                    "{}: wanted {wanted:?}, got {got:?}",
                    target.name
                );
            }
        }
    }
}
