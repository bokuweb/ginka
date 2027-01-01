//! Putting a workspace aside for a while: the times the row menu and the
//! palette offer, and how a snoozed row says when it comes back.

use chrono::{DateTime, Datelike, Days, Local, NaiveTime, TimeZone, Weekday};
use ginka_protocol::model::SNOOZED_INDEFINITELY;

/// Until when a workspace is put aside.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnoozeFor {
    /// This many hours from now.
    Hours(u32),
    /// Tomorrow at nine.
    Tomorrow,
    /// The next Monday at nine.
    NextWeek,
    /// Until the reader wakes it.
    UntilWoken,
}

impl SnoozeFor {
    /// The choices offered, in order.
    pub const CHOICES: [SnoozeFor; 5] = [
        SnoozeFor::Hours(1),
        SnoozeFor::Hours(3),
        SnoozeFor::Tomorrow,
        SnoozeFor::NextWeek,
        SnoozeFor::UntilWoken,
    ];

    /// When a snooze chosen at `now` ends, in Unix seconds.
    pub fn until(self, now: DateTime<Local>) -> i64 {
        let morning = |days: u64| {
            let nine = NaiveTime::from_hms_opt(9, 0, 0).unwrap_or_default();
            now.date_naive()
                .checked_add_days(Days::new(days))
                .and_then(|date| Local.from_local_datetime(&date.and_time(nine)).earliest())
                .map_or(now.timestamp() + 86_400 * days as i64, |at| at.timestamp())
        };
        match self {
            Self::Hours(hours) => now.timestamp() + i64::from(hours) * 3_600,
            Self::Tomorrow => morning(1),
            Self::NextWeek => morning(u64::from(7 - now.weekday().days_since(Weekday::Mon))),
            Self::UntilWoken => SNOOZED_INDEFINITELY,
        }
    }

    /// What the choice is called.
    pub fn label(self) -> String {
        match self {
            Self::Hours(hours) => rust_i18n::t!("snooze.hours", hours = hours),
            Self::Tomorrow => rust_i18n::t!("snooze.tomorrow"),
            Self::NextWeek => rust_i18n::t!("snooze.next_week"),
            Self::UntilWoken => rust_i18n::t!("snooze.until_woken"),
        }
        .to_string()
    }
}

/// When a row put aside comes back: the time today, or the day and time.
pub fn until_label(until: i64, now: DateTime<Local>) -> String {
    let at = (until != SNOOZED_INDEFINITELY)
        .then(|| Local.timestamp_opt(until, 0).single())
        .flatten();
    match at {
        None => rust_i18n::t!("snooze.until_woken").to_string(),
        Some(at) if at.date_naive() == now.date_naive() => at.format("%H:%M").to_string(),
        Some(at) => at.format("%m-%d %H:%M").to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(day: u32, hour: u32) -> DateTime<Local> {
        // 2027-01-04 is a Monday.
        Local.with_ymd_and_hms(2027, 1, day, hour, 30, 0).unwrap()
    }

    #[test]
    fn a_snooze_ends_where_its_name_says() {
        let now = at(6, 22);
        let ends = |choice: SnoozeFor| {
            Local
                .timestamp_opt(choice.until(now), 0)
                .unwrap()
                .format("%d %H:%M")
                .to_string()
        };
        assert_eq!(ends(SnoozeFor::Hours(1)), "06 23:30");
        assert_eq!(ends(SnoozeFor::Tomorrow), "07 09:00");
        assert_eq!(ends(SnoozeFor::NextWeek), "11 09:00");
        assert_eq!(SnoozeFor::UntilWoken.until(now), SNOOZED_INDEFINITELY);
        // On a Monday, next week is the Monday after.
        let monday = at(4, 8);
        assert_eq!(
            SnoozeFor::NextWeek.until(monday),
            Local
                .with_ymd_and_hms(2027, 1, 11, 9, 0, 0)
                .unwrap()
                .timestamp()
        );
    }

    #[test]
    fn a_row_names_the_day_only_when_it_is_another() {
        let now = at(6, 8);
        assert_eq!(until_label(at(6, 11).timestamp(), now), "11:30");
        assert_eq!(until_label(at(7, 9).timestamp(), now), "01-07 09:30");
    }
}
