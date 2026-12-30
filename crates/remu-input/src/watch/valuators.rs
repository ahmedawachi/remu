//! Reading how far a mouse moved out of a raw XInput 2 event.

/// A 32.32 fixed-point number, as the X server sends it.
pub(super) type Fixed = (i32, u32);

/// The movement along the first two axes, or `None` for an event about others:
/// a scroll wheel reports itself as a third and fourth.
///
/// `mask` has a bit for every axis the event is about, and `values` holds only
/// those, in order.
pub(super) fn movement(mask: &[u32], values: &[Fixed]) -> Option<(f64, f64)> {
    let first = mask.first().copied().unwrap_or(0);
    let mut values = values
        .iter()
        .map(|(whole, part)| f64::from(*whole) + f64::from(*part) / (f64::from(u32::MAX) + 1.0));
    let dx = (first & 1 != 0).then(|| values.next()).flatten();
    let dy = (first & 2 != 0).then(|| values.next()).flatten();
    (dx.is_some() || dy.is_some()).then(|| (dx.unwrap_or(0.0), dy.unwrap_or(0.0)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HALF: u32 = 1 << 31;

    #[test]
    fn reads_the_axes_that_are_there_and_leaves_the_wheel_alone() {
        assert_eq!(movement(&[0b11], &[(3, 0), (-2, HALF)]), Some((3.0, -1.5)));
        assert_eq!(movement(&[0b10], &[(7, 0)]), Some((0.0, 7.0)));
        assert_eq!(movement(&[0b01], &[(-7, 0)]), Some((-7.0, 0.0)));
        assert_eq!(movement(&[0b1000], &[(15, 0)]), None, "scrolling");
        assert_eq!(
            movement(&[0b1011], &[(1, 0), (2, 0), (15, 0)]),
            Some((1.0, 2.0))
        );
    }

    #[test]
    fn an_event_that_says_less_than_it_claims_is_not_read_past() {
        assert_eq!(movement(&[], &[]), None);
        assert_eq!(movement(&[0b11], &[]), None);
        assert_eq!(movement(&[0b11], &[(4, 0)]), Some((4.0, 0.0)));
    }
}
