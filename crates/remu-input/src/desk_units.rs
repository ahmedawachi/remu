//! Naming a pixel of the Windows desktop the way `SendInput` wants it named.
//!
//! An absolute move is given in 65536ths of an area: of the primary monitor
//! unless `MOUSEEVENTF_VIRTUALDESK` says of all of them. Enigo leaves the flag
//! out, which is why a click meant for a second monitor used to land on the
//! first. With it, the area is the rectangle around every monitor, whose
//! corner is negative as soon as one stands left of or above the primary.

use crate::ScreenGeometry;

/// How many parts Windows divides the desktop into.
const PARTS: i64 = 65_536;

/// The pixel `at`, in 65536ths of `desk`, the rectangle around every monitor.
///
/// It names the pixel's middle. Windows cuts the fraction off when it turns
/// this back into pixels, so the middle comes back as the same pixel, where a
/// value on its edge comes back as its neighbour half the time — which between
/// two monitors means the wrong monitor.
pub(crate) fn units(at: (i32, i32), desk: ScreenGeometry) -> (i32, i32) {
    (
        axis(at.0, desk.origin_x, desk.width),
        axis(at.1, desk.origin_y, desk.height),
    )
}

fn axis(at: i32, origin: i32, extent: u32) -> i32 {
    let extent = i64::from(extent.max(1));
    let offset = (i64::from(at) - i64::from(origin)).clamp(0, extent - 1);
    let middle = (2 * offset + 1) * PARTS / (2 * extent);
    // Below 65536 by construction; the conversion cannot fail.
    i32::try_from(middle.min(PARTS - 1)).unwrap_or(i32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What Windows does with the units it is given.
    fn pixel(units: i32, origin: i32, extent: u32) -> i32 {
        origin + ((i64::from(units) * i64::from(extent)) >> 16) as i32
    }

    fn lands(at: (i32, i32), desk: ScreenGeometry) -> (i32, i32) {
        let (x, y) = units(at, desk);
        (
            pixel(x, desk.origin_x, desk.width),
            pixel(y, desk.origin_y, desk.height),
        )
    }

    fn desk(origin_x: i32, origin_y: i32, width: u32, height: u32) -> ScreenGeometry {
        ScreenGeometry {
            width,
            height,
            origin_x,
            origin_y,
        }
    }

    #[test]
    fn every_pixel_of_a_desktop_comes_back_as_itself() {
        // One monitor; two side by side; one to the left; a 4K at 150% beside
        // a laptop at 200%, one of them above; a wall of three 4K.
        for area in [
            desk(0, 0, 1920, 1080),
            desk(0, 0, 3840, 1080),
            desk(-2560, 0, 4480, 1440),
            desk(-3840, -1187, 6720, 3347),
            desk(0, 0, 11520, 2160),
        ] {
            for x in 0..area.width as i32 {
                let at = area.origin_x + x;
                assert_eq!(
                    pixel(
                        axis(at, area.origin_x, area.width),
                        area.origin_x,
                        area.width
                    ),
                    at,
                    "x {at} of {area:?}"
                );
            }
            for y in 0..area.height as i32 {
                let at = area.origin_y + y;
                assert_eq!(
                    pixel(
                        axis(at, area.origin_y, area.height),
                        area.origin_y,
                        area.height
                    ),
                    at,
                    "y {at} of {area:?}"
                );
            }
        }
    }

    #[test]
    fn a_second_monitors_corners_stay_on_the_second_monitor() {
        // Primary 1920x1080, and a 2560x1440 to its left, 200 higher.
        let all = desk(-2560, -200, 4480, 1440);
        let second = desk(-2560, -200, 2560, 1440);
        for (x, y) in [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0), (0.5, 0.5)] {
            let at = crate::absolute_position(x, y, second);
            let landed = lands(at, all);
            assert_eq!(landed, at);
            assert!((-2560..0).contains(&landed.0), "{landed:?}");
            assert!((-200..1240).contains(&landed.1), "{landed:?}");
        }
    }

    #[test]
    fn the_edge_between_two_monitors_is_never_crossed() {
        let all = desk(0, 0, 3840, 1080);
        assert_eq!(lands((1919, 500), all), (1919, 500));
        assert_eq!(lands((1920, 500), all), (1920, 500));
    }

    #[test]
    fn a_place_outside_the_desktop_is_its_nearest_edge() {
        let all = desk(-1920, 0, 3840, 1080);
        assert_eq!(lands((-9999, -9999), all), (-1920, 0));
        assert_eq!(lands((9999, i32::MAX), all), (1919, 1079));
        assert_eq!(lands((i32::MIN, 5), all), (-1920, 5));
    }

    #[test]
    fn a_desktop_with_no_size_does_not_divide_by_it() {
        let (x, y) = units((10, 10), desk(0, 0, 0, 0));
        assert!((0..65_536).contains(&x) && (0..65_536).contains(&y));
    }
}
