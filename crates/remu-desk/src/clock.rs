//! The time of day, on this computer's clock.

const DAY: i64 = 24 * 60 * 60;

/// How far this computer's clock is ahead of UTC now, in seconds.
pub fn utc_offset() -> i32 {
    chrono::Local::now().offset().local_minus_utc()
}

/// "14:05", for Unix milliseconds on a clock `offset` seconds ahead of UTC.
pub fn time_of_day(ms: u64, offset: i32) -> String {
    let seconds = i64::try_from(ms / 1_000).unwrap_or(0);
    let minutes = (seconds + i64::from(offset)).rem_euclid(DAY) / 60;
    format!("{:02}:{:02}", minutes / 60, minutes % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_time_of_day_follows_the_offset_across_midnight() {
        // 14 November 2023, 22:13:20 UTC.
        let at = 1_700_000_000_000;
        assert_eq!(time_of_day(at, 0), "22:13");
        assert_eq!(time_of_day(at, 3 * 3_600), "01:13");
        assert_eq!(time_of_day(at, -(9 * 3_600 + 1_800)), "12:43");
        assert_eq!(time_of_day(0, -60), "23:59");
        assert_eq!(time_of_day(u64::MAX, 0).len(), 5);
    }

    #[test]
    fn this_computers_offset_is_one_a_time_zone_can_have() {
        assert!(utc_offset().abs() <= 15 * 3_600);
    }
}
