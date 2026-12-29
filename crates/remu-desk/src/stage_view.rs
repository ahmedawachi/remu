//! How the remote picture sits on the stage: fitted, or at its own size and
//! panned.
//!
//! Everything here ends in one rectangle, where the picture is drawn, which
//! may reach past the stage. The pointer is normalized against that same
//! rectangle, so a click lands where it looks like it lands in every mode.

use egui::{pos2, vec2, Pos2, Rect, Vec2};

use crate::widgets::picture_rect;

/// How the remote picture is sized.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ViewMode {
    /// As large as fits the stage, whole.
    #[default]
    Fit,
    /// One pixel of the picture to one pixel of this screen. What does not
    /// fit is reached by panning.
    Original,
}

/// How close to the edge of the stage the pointer has to be to pan.
const EDGE: f32 = 40.0;
/// Panning speed with the pointer right at the edge, in points a second.
const EDGE_SPEED: f32 = 1400.0;

/// Where a picture of `picture` pixels is drawn on `stage`.
///
/// `pan` is how far the picture is moved from centred, in points; it is
/// clamped here, so a pan kept from a larger picture or a smaller window can
/// never lose the picture.
pub fn place(
    stage: Rect,
    picture: [u32; 2],
    pixels_per_point: f32,
    mode: ViewMode,
    pan: Vec2,
) -> Rect {
    let usable = picture[0] > 0 && picture[1] > 0 && pixels_per_point > 0.0;
    if mode == ViewMode::Fit || !usable {
        return picture_rect(stage, picture);
    }
    let size = vec2(picture[0] as f32, picture[1] as f32) / pixels_per_point;
    let centre = stage.center() + clamp_pan(stage, size, pan);
    let corner = centre - size / 2.0;
    // On a whole pixel, or every pixel of the picture is blurred over two.
    let snap = |v: f32| (v * pixels_per_point).round() / pixels_per_point;
    Rect::from_min_size(pos2(snap(corner.x), snap(corner.y)), size)
}

/// The furthest `pan` may go: until the picture's edge meets the stage's.
/// Along an axis the picture fits in, it stays centred.
pub fn clamp_pan(stage: Rect, size: Vec2, pan: Vec2) -> Vec2 {
    let axis = |pan: f32, size: f32, stage: f32| {
        let slack = ((size - stage) / 2.0).max(0.0);
        if pan.is_finite() {
            pan.clamp(-slack, slack)
        } else {
            0.0
        }
    };
    vec2(
        axis(pan.x, size.x, stage.width()),
        axis(pan.y, size.y, stage.height()),
    )
}

/// Whether part of the drawn picture is outside the stage, so there is
/// somewhere to pan to.
pub fn overflows(stage: Rect, drawn: Rect) -> bool {
    drawn.width() > stage.width() + 1.0 || drawn.height() > stage.height() + 1.0
}

/// How far to pan this frame because the pointer is near an edge: towards
/// that edge, faster the closer it is. `dt` is the frame's length in seconds.
///
/// The wheel and the buttons belong to the other computer, so the edge is
/// what is left to steer the view with while controlling it.
pub fn edge_pan(stage: Rect, pointer: Pos2, dt: f32) -> Vec2 {
    let axis = |at: f32, low: f32, high: f32| {
        let edge = EDGE.min((high - low) / 4.0);
        if edge <= 0.0 {
            0.0
        } else if at < low + edge {
            ((low + edge - at) / edge).min(1.0)
        } else if at > high - edge {
            -((at - (high - edge)) / edge).min(1.0)
        } else {
            0.0
        }
    };
    // A stalled frame must not throw the view across the picture.
    let step = EDGE_SPEED * dt.clamp(0.0, 0.1);
    vec2(
        axis(pointer.x, stage.left(), stage.right()),
        axis(pointer.y, stage.top(), stage.bottom()),
    ) * step
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::normalize_in_picture;

    const STAGE: Rect = Rect {
        min: pos2(100.0, 50.0),
        max: pos2(900.0, 650.0),
    };

    fn near(a: (f32, f32), b: (f32, f32)) -> bool {
        (a.0 - b.0).abs() < 2e-3 && (a.1 - b.1).abs() < 2e-3
    }

    /// Where the picture's pixel at `at` is on screen.
    fn on_screen(drawn: Rect, ppp: f32, at: (f32, f32)) -> Pos2 {
        drawn.min + vec2(at.0, at.1) / ppp
    }

    #[test]
    fn original_size_draws_one_picture_pixel_per_screen_pixel() {
        for ppp in [1.0, 1.5, 2.0] {
            let drawn = place(STAGE, [1920, 1080], ppp, ViewMode::Original, Vec2::ZERO);
            assert!((drawn.width() * ppp - 1920.0).abs() < 0.01);
            assert!((drawn.height() * ppp - 1080.0).abs() < 0.01);
        }
    }

    #[test]
    fn a_click_maps_to_the_pixel_under_it_wherever_the_view_is_panned() {
        let picture = [3000, 2000];
        for ppp in [1.0, 2.0] {
            for pan in [
                Vec2::ZERO,
                vec2(250.0, -120.0),
                vec2(1e9, 1e9),
                vec2(-1e9, -1e9),
            ] {
                let drawn = place(STAGE, picture, ppp, ViewMode::Original, pan);
                for pixel in [(1400.0, 900.0), (10.0, 20.0), (2990.0, 1990.0)] {
                    let at = on_screen(drawn, ppp, pixel);
                    assert!(
                        near(
                            normalize_in_picture(drawn, at),
                            (pixel.0 / 3000.0, pixel.1 / 2000.0)
                        ),
                        "{pixel:?} at {ppp}x panned {pan:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn panning_reaches_every_corner_and_stops_there() {
        let picture = [3000, 2000];
        let far = place(STAGE, picture, 1.0, ViewMode::Original, vec2(1e9, 1e9));
        assert_eq!(far.min, STAGE.min, "the top left corner");
        let near_end = place(STAGE, picture, 1.0, ViewMode::Original, vec2(-1e9, -1e9));
        assert_eq!(near_end.max, STAGE.max, "the bottom right corner");
        assert!(overflows(STAGE, far));
    }

    #[test]
    fn a_picture_smaller_than_the_stage_stays_centred_and_does_not_pan() {
        let drawn = place(
            STAGE,
            [400, 300],
            1.0,
            ViewMode::Original,
            vec2(500.0, 500.0),
        );
        assert_eq!(drawn.center(), STAGE.center());
        assert!(!overflows(STAGE, drawn));
    }

    #[test]
    fn a_wide_picture_pans_sideways_only() {
        let drawn = place(STAGE, [3000, 300], 1.0, ViewMode::Original, vec2(-1e9, 1e9));
        assert_eq!(drawn.right(), STAGE.right());
        assert_eq!(drawn.center().y, STAGE.center().y);
    }

    #[test]
    fn fit_ignores_the_pan_and_keeps_the_whole_picture_on_the_stage() {
        let drawn = place(STAGE, [3000, 2000], 2.0, ViewMode::Fit, vec2(300.0, 300.0));
        assert_eq!(drawn, picture_rect(STAGE, [3000, 2000]));
        assert!(!overflows(STAGE, drawn));
    }

    #[test]
    fn the_view_moves_towards_the_edge_the_pointer_is_at_and_not_from_the_middle() {
        assert_eq!(edge_pan(STAGE, STAGE.center(), 0.016), Vec2::ZERO);
        // Moving the picture left is what brings its right side into view.
        let right = edge_pan(STAGE, pos2(STAGE.right() - 1.0, 350.0), 0.016);
        assert!(right.x < 0.0 && right.y == 0.0, "{right:?}");
        let top = edge_pan(STAGE, pos2(500.0, STAGE.top()), 0.016);
        assert!(top.y > 0.0 && top.x == 0.0, "{top:?}");
        let stalled = edge_pan(STAGE, STAGE.min, 30.0);
        assert!(stalled.x <= EDGE_SPEED * 0.1, "{stalled:?}");
    }

    #[test]
    fn a_picture_with_no_size_or_a_pan_that_is_not_a_number_still_places() {
        assert_eq!(
            place(STAGE, [0, 0], 1.0, ViewMode::Original, Vec2::ZERO),
            STAGE
        );
        let drawn = place(
            STAGE,
            [3000, 2000],
            1.0,
            ViewMode::Original,
            vec2(f32::NAN, f32::INFINITY),
        );
        assert_eq!(drawn.center(), STAGE.center());
    }
}
