//! The local clock, told to the model at the start of each turn. Without it
//! the model guessed the date and wrote times in UTC, or in a zone it did not
//! name, and the person read them as local time.

use chrono::{DateTime, Local, TimeZone};

/// The note for the current local time.
pub(crate) fn note_now() -> String {
    note(&Local::now())
}

pub(crate) fn note<Tz: TimeZone>(now: &DateTime<Tz>) -> String
where
    Tz::Offset: std::fmt::Display,
{
    format!(
        "[clock] Local time now: {}. Write the times you report (logs, device \
         clocks, schedules) in this zone, or name the zone of each one: a device \
         or a log often runs on UTC.",
        now.format("%Y-%m-%d %H:%M (%A), UTC%:z")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::FixedOffset;

    #[test]
    fn the_note_carries_date_time_weekday_and_offset() {
        let brt = FixedOffset::west_opt(3 * 3600).unwrap();
        let now = brt.with_ymd_and_hms(2026, 12, 9, 14, 32, 5).unwrap();
        let n = note(&now);
        assert!(n.contains("2026-12-09 14:32 (Wednesday), UTC-03:00"), "{n}");
        assert!(n.contains("name the zone"), "{n}");
    }
}
