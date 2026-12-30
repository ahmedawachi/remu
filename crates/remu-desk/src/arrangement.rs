//! The other desk's displays, laid out the way they stand on it.
//!
//! A row of numbered boxes makes somebody with three monitors try each one. A
//! small drawing of the desktop does not: the one on the left is on the left.
//! Where they stand is what the host says, so none of it is trusted: numbers
//! no desktop could have, or displays on top of each other, are drawn as a
//! plain row instead.

use egui::{pos2, vec2, Rect, Vec2};
use remu_proto::{DisplayBounds, DisplayInfo};

/// What a display is taken to look like while its size is not known.
const USUAL: Vec2 = vec2(16.0, 10.0);
/// Kept clear between two displays that touch.
const SEAM: f32 = 3.0;
/// The furthest from the origin, and the largest, a display is believed to be.
const FURTHEST: i64 = 1 << 20;
/// How far apart two displays may stand and still share an edge, as a part of
/// the first one's size: nobody lines them up to the pixel.
const LINED_UP: f64 = 0.05;

/// How large the drawing may be.
#[derive(Debug, Clone, Copy)]
pub struct Room {
    pub size: Vec2,
    /// The most height one display takes, so that two of them side by side do
    /// not fill the toolbar.
    pub tallest: f32,
    /// Smaller than this and nobody can hit it.
    pub least: Vec2,
}

/// Where each display is drawn, in the order of the list, from a corner at
/// zero.
#[derive(Debug, Clone, PartialEq)]
pub struct Drawing {
    pub size: Vec2,
    pub screens: Vec<Rect>,
}

/// Lays `displays` out in `room`, or returns `None` when they would be too
/// small to press.
pub fn draw(displays: &[DisplayInfo], room: Room) -> Option<Drawing> {
    if displays.is_empty() {
        return None;
    }
    let stood = standing(displays).and_then(|bounds| as_they_stand(&bounds, room));
    stood.or_else(|| in_a_row(displays, room))
}

/// Where every display stands, if the host said so for all of them and it is
/// something a desktop can look like.
fn standing(displays: &[DisplayInfo]) -> Option<Vec<DisplayBounds>> {
    let bounds: Vec<DisplayBounds> = displays
        .iter()
        .map(|d| d.bounds.filter(believable))
        .collect::<Option<_>>()?;
    let apart = bounds
        .iter()
        .enumerate()
        .all(|(n, a)| bounds[n + 1..].iter().all(|b| !overlap(a, b)));
    apart.then_some(bounds)
}

fn believable(b: &DisplayBounds) -> bool {
    let size = |v: u32| v > 0 && i64::from(v) <= FURTHEST;
    let place = |v: i32| i64::from(v).abs() <= FURTHEST;
    size(b.width) && size(b.height) && place(b.x) && place(b.y)
}

fn right(b: &DisplayBounds) -> i64 {
    i64::from(b.x) + i64::from(b.width)
}

fn bottom(b: &DisplayBounds) -> i64 {
    i64::from(b.y) + i64::from(b.height)
}

/// Whether two displays cover each other by more than a rounding error, as
/// mirrored ones do.
fn overlap(a: &DisplayBounds, b: &DisplayBounds) -> bool {
    let across = right(a).min(right(b)) - i64::from(a.x.max(b.x));
    let down = bottom(a).min(bottom(b)) - i64::from(a.y.max(b.y));
    let least_across = i64::from(a.width.min(b.width));
    let least_down = i64::from(a.height.min(b.height));
    across > least_across / 20 && down > least_down / 20
}

fn as_they_stand(bounds: &[DisplayBounds], room: Room) -> Option<Drawing> {
    let left = bounds.iter().map(|b| i64::from(b.x)).min()?;
    let top = bounds.iter().map(|b| i64::from(b.y)).min()?;
    let width = (bounds.iter().map(right).max()? - left) as f32;
    let height = (bounds.iter().map(bottom).max()? - top) as f32;
    let tallest = bounds.iter().map(|b| b.height).max()? as f32;
    let scale = (room.size.x / width)
        .min(room.size.y / height)
        .min(room.tallest / tallest);
    let screens: Vec<Rect> = bounds
        .iter()
        .map(|b| {
            let at = pos2(
                (i64::from(b.x) - left) as f32 * scale,
                (i64::from(b.y) - top) as f32 * scale,
            );
            let size = vec2(b.width as f32, b.height as f32) * scale;
            Rect::from_min_size(at, size).shrink(SEAM / 2.0)
        })
        .collect();
    legible(&screens, room).then(|| Drawing {
        size: vec2(width, height) * scale,
        screens,
    })
}

fn in_a_row(displays: &[DisplayInfo], room: Room) -> Option<Drawing> {
    let shapes: Vec<f32> = displays
        .iter()
        .map(|d| {
            let known = d.width > 0 && d.height > 0;
            let size = if known {
                vec2(d.width as f32, d.height as f32)
            } else {
                USUAL
            };
            // A panorama or a sliver would leave no room for the others.
            (size.x / size.y).clamp(0.5, 2.4)
        })
        .collect();
    let seams = SEAM * (shapes.len() - 1) as f32;
    let widths: f32 = shapes.iter().sum();
    let height = room
        .tallest
        .min(room.size.y)
        .min((room.size.x - seams) / widths);
    let mut x = 0.0;
    let screens: Vec<Rect> = shapes
        .iter()
        .map(|shape| {
            let screen = Rect::from_min_size(pos2(x, 0.0), vec2(height * shape, height));
            x = screen.right() + SEAM;
            screen
        })
        .collect();
    legible(&screens, room).then(|| Drawing {
        size: vec2(x - SEAM, height),
        screens,
    })
}

fn legible(screens: &[Rect], room: Room) -> bool {
    let (long, short) = (room.least.max_elem(), room.least.min_elem());
    screens
        .iter()
        .all(|s| s.width().max(s.height()) >= long && s.width().min(s.height()) >= short)
}

/// Whether the host said where its displays stand, so there is an edge
/// between them to push against.
pub fn is_known(displays: &[DisplayInfo]) -> bool {
    displays.len() > 1 && standing(displays).is_some()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

/// The display that stands past `side` of the `active` one, where `along` is
/// how far down or across that side the pointer is, from 0 to 1.
pub fn beyond<'a>(
    displays: &'a [DisplayInfo],
    active: &str,
    side: Side,
    along: f32,
) -> Option<&'a DisplayInfo> {
    let bounds = standing(displays)?;
    let here = &bounds[displays.iter().position(|d| d.id == active)?];
    let along = f64::from(along.clamp(0.0, 1.0));
    let near = |a: i64, b: i64, size: u32| ((a - b).abs() as f64) <= f64::from(size) * LINED_UP;
    let spans = |from: i64, to: i64, at: f64| (from as f64) <= at && at <= to as f64;
    let y = f64::from(here.y) + along * f64::from(here.height);
    let x = f64::from(here.x) + along * f64::from(here.width);
    displays
        .iter()
        .zip(&bounds)
        .find(|(_, b)| {
            let (left, top) = (i64::from(b.x), i64::from(b.y));
            match side {
                Side::Right => near(left, right(here), here.width) && spans(top, bottom(b), y),
                Side::Left => {
                    near(right(b), i64::from(here.x), here.width) && spans(top, bottom(b), y)
                }
                Side::Bottom => near(top, bottom(here), here.height) && spans(left, right(b), x),
                Side::Top => {
                    near(bottom(b), i64::from(here.y), here.height) && spans(left, right(b), x)
                }
            }
        })
        .map(|(display, _)| display)
        .filter(|d| d.id != active)
}

/// How long the pointer is held against an edge before the picture moves on.
/// Shorter, and a menu at the side of the other desk could not be used.
const PUSH: f64 = 0.35;
/// How close to the edge of the picture counts as against it.
const INSIDE: f32 = 3.0;
/// How far out of the picture still does, where there is room beside it.
const OUTSIDE: f32 = 48.0;

/// Which edge of the picture the pointer is against, and how far along it.
pub fn against(picture: Rect, pointer: egui::Pos2) -> Option<(Side, f32)> {
    if !picture.expand(OUTSIDE).contains(pointer) || !picture.is_positive() {
        return None;
    }
    let along_x = ((pointer.x - picture.left()) / picture.width()).clamp(0.0, 1.0);
    let along_y = ((pointer.y - picture.top()) / picture.height()).clamp(0.0, 1.0);
    // The edge it is furthest past, so that a corner is one edge and not two.
    [
        (Side::Left, picture.left() - pointer.x, along_y),
        (Side::Right, pointer.x - picture.right(), along_y),
        (Side::Top, picture.top() - pointer.y, along_x),
        (Side::Bottom, pointer.y - picture.bottom(), along_x),
    ]
    .into_iter()
    .filter(|(_, past, _)| *past >= -INSIDE)
    .max_by(|a, b| a.1.total_cmp(&b.1))
    .map(|(side, _, along)| (side, along))
}

/// The pointer being pushed against an edge.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Push {
    since: Option<(Side, f64)>,
    /// It has moved on once, and has to be let go of first: the pointer is
    /// still at that edge when the next picture comes.
    spent: bool,
}

impl Push {
    /// `at` is the edge the pointer is against this frame, if any. Returns the
    /// edge once it has been pushed against for long enough.
    pub fn step(&mut self, at: Option<Side>, now: f64) -> Option<Side> {
        let Some(side) = at else {
            *self = Self::default();
            return None;
        };
        if self.spent {
            return None;
        }
        let since = match self.since {
            Some((before, since)) if before == side => since,
            _ => {
                self.since = Some((side, now));
                now
            }
        };
        if now - since < PUSH {
            return None;
        }
        self.spent = true;
        Some(side)
    }

    /// Nothing can be asked for just now. What was already pushed against stays
    /// so: the pointer that is still there afterwards has not pushed again.
    pub fn pause(&mut self) {
        self.since = None;
    }

    /// Whether it is waiting for the time to pass, on a screen nothing else
    /// may be repainting.
    pub fn waiting(&self) -> bool {
        self.since.is_some() && !self.spent
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOM: Room = Room {
        size: vec2(180.0, 42.0),
        tallest: 28.0,
        least: vec2(16.0, 11.0),
    };

    fn display(n: u32, bounds: Option<(i32, i32, u32, u32)>) -> DisplayInfo {
        DisplayInfo {
            id: format!("display:{n}"),
            name: format!("Display {n}"),
            width: 1920,
            height: 1080,
            primary: n == 1,
            accepts_input: true,
            input_block: None,
            bounds: bounds.map(|(x, y, width, height)| DisplayBounds {
                x,
                y,
                width,
                height,
            }),
        }
    }

    fn desk(all: &[(i32, i32, u32, u32)]) -> Vec<DisplayInfo> {
        all.iter()
            .enumerate()
            .map(|(n, b)| display(n as u32 + 1, Some(*b)))
            .collect()
    }

    /// A laptop with a monitor to its left and another above that.
    fn office() -> Vec<DisplayInfo> {
        desk(&[
            (0, 0, 1512, 982),
            (-1920, -98, 1920, 1080),
            (-1920, -1178, 1920, 1080),
        ])
    }

    fn fits(drawing: &Drawing) {
        let within = Rect::from_min_size(egui::Pos2::ZERO, ROOM.size).expand(0.01);
        for screen in &drawing.screens {
            assert!(within.contains_rect(*screen), "{screen:?}");
            assert!(screen.is_positive());
        }
        for (n, a) in drawing.screens.iter().enumerate() {
            for b in &drawing.screens[n + 1..] {
                assert!(!a.intersects(*b), "{a:?} covers {b:?}");
            }
        }
    }

    #[test]
    fn displays_are_drawn_the_way_they_stand() {
        let drawing = draw(&office(), ROOM).expect("three displays fit");
        fits(&drawing);
        let [laptop, left, above] = drawing.screens[..] else {
            panic!("{drawing:?}")
        };
        assert!(left.right() < laptop.left());
        assert!(above.bottom() < left.top());
        assert!((above.center().x - left.center().x).abs() < 0.01);
        assert!(
            laptop.height() < left.height(),
            "the smaller one is smaller"
        );
    }

    #[test]
    fn a_host_that_does_not_say_where_they_stand_gets_a_row() {
        let mut displays = office();
        displays[1].bounds = None;
        let drawing = draw(&displays, ROOM).expect("a row");
        fits(&drawing);
        let tops: Vec<f32> = drawing.screens.iter().map(|s| s.top()).collect();
        assert_eq!(tops, [0.0, 0.0, 0.0]);
        assert!(!is_known(&displays));
        assert!(is_known(&office()));
    }

    #[test]
    fn places_no_desktop_could_have_are_drawn_as_a_row() {
        let nonsense: [&[(i32, i32, u32, u32)]; 5] = [
            &[(0, 0, 0, 0), (1920, 0, 1920, 1080)],
            &[(i32::MIN, i32::MIN, 1920, 1080), (0, 0, 1920, 1080)],
            &[(0, 0, u32::MAX, u32::MAX), (0, 0, 1, 1)],
            // Mirrored.
            &[(0, 0, 1920, 1080), (0, 0, 1920, 1080)],
            // So far apart that both would be specks.
            &[(0, 0, 1920, 1080), (900_000, 0, 1920, 1080)],
        ];
        for bounds in nonsense {
            let drawing = draw(&desk(bounds), ROOM).expect("a row");
            fits(&drawing);
            assert!(
                drawing.screens.iter().all(|s| s.top() == 0.0),
                "{bounds:?}: {drawing:?}"
            );
        }
    }

    #[test]
    fn more_than_can_be_pressed_are_not_drawn_at_all() {
        let many: Vec<_> = (1..=16).map(|n| display(n, None)).collect();
        assert_eq!(draw(&many, ROOM), None);
        assert_eq!(draw(&[], ROOM), None);
        let mut unknown = display(1, None);
        (unknown.width, unknown.height) = (0, 0);
        fits(&draw(&[unknown], ROOM).expect("the usual shape"));
    }

    #[test]
    fn a_display_turned_on_its_side_is_drawn_that_way() {
        let drawing = draw(&desk(&[(0, 0, 1920, 1080), (1920, -400, 1080, 1920)]), ROOM);
        let screens = drawing.expect("two fit").screens;
        assert!(screens[1].height() > screens[1].width());
    }

    #[test]
    fn past_an_edge_is_whatever_stands_there() {
        let displays = office();
        let past = |active: &str, side, along| {
            beyond(&displays, active, side, along).map(|d| d.id.as_str())
        };
        assert_eq!(past("display:1", Side::Left, 0.5), Some("display:2"));
        assert_eq!(past("display:2", Side::Right, 0.5), Some("display:1"));
        assert_eq!(past("display:2", Side::Top, 0.5), Some("display:3"));
        assert_eq!(past("display:3", Side::Bottom, 0.1), Some("display:2"));
        assert_eq!(past("display:1", Side::Right, 0.5), None);
        assert_eq!(
            past("display:3", Side::Right, 0.1),
            None,
            "nothing up there"
        );
        assert_eq!(past("display:9", Side::Left, 0.5), None);
    }

    const PICTURE: Rect = Rect {
        min: pos2(100.0, 100.0),
        max: pos2(900.0, 600.0),
    };

    #[test]
    fn the_pointer_is_against_an_edge_on_it_or_just_past_it() {
        let side = |x, y| against(PICTURE, pos2(x, y)).map(|(side, _)| side);
        assert_eq!(side(500.0, 300.0), None);
        assert_eq!(side(899.0, 300.0), Some(Side::Right));
        assert_eq!(side(930.0, 300.0), Some(Side::Right));
        assert_eq!(side(990.0, 300.0), None, "nowhere near it any more");
        assert_eq!(side(100.0, 300.0), Some(Side::Left));
        assert_eq!(side(500.0, 80.0), Some(Side::Top));
        assert_eq!(side(905.0, 640.0), Some(Side::Bottom), "the further one");
        let along = against(PICTURE, pos2(899.0, 225.0)).unwrap().1;
        assert!((along - 0.25).abs() < 0.001);
    }

    #[test]
    fn an_edge_has_to_be_pushed_for_a_moment_and_only_moves_on_once() {
        let mut push = Push::default();
        let right = Some(Side::Right);
        assert_eq!(push.step(right, 10.0), None);
        assert!(push.waiting());
        assert_eq!(push.step(right, 10.2), None);
        assert_eq!(push.step(right, 10.4), right);
        for tenth in 0..50 {
            assert_eq!(push.step(right, 10.5 + f64::from(tenth) / 10.0), None);
        }
        assert_eq!(push.step(None, 16.0), None);
        assert_eq!(push.step(right, 17.0), None);
        assert_eq!(push.step(right, 17.5), right, "let go of, and pushed again");

        let mut brushed = Push::default();
        brushed.step(right, 20.0);
        brushed.step(None, 20.1);
        assert_eq!(brushed.step(right, 20.4), None, "it had left in between");
        assert_eq!(brushed.step(Some(Side::Top), 20.6), None, "another edge");
    }
}
