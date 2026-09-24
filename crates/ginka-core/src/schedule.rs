//! Cron expressions: five fields, read in a time zone.
//!
//! `minute hour day-of-month month day-of-week`, with `*`, lists, ranges,
//! steps, English month and weekday names, and `@hourly`, `@daily`, `@weekly`
//! and `@monthly`. As in every cron, a day matches when *either* day field
//! does if both are restricted.

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Datelike, Days, NaiveDate, NaiveTime, TimeDelta, TimeZone};

/// Far enough to reach the next 29 February from anywhere, including across
/// a century that skips one.
const HORIZON_DAYS: u64 = 366 * 8 + 31;

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];
const WEEKDAYS: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

/// A parsed expression. Each field is a bit per value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Schedule {
    minutes: u64,
    hours: u64,
    days: u64,
    months: u64,
    weekdays: u64,
    /// Whether the day field was `*`, which changes how the two combine.
    any_day: bool,
    any_weekday: bool,
}

impl Schedule {
    /// Read an expression.
    pub fn parse(text: &str) -> Result<Self> {
        let text = text.trim();
        let expanded = match text {
            "@hourly" => "0 * * * *",
            "@daily" => "0 0 * * *",
            "@weekly" => "0 0 * * 0",
            "@monthly" => "0 0 1 * *",
            other => other,
        };
        let fields: Vec<&str> = expanded.split_whitespace().collect();
        let [minute, hour, day, month, weekday] = fields[..] else {
            bail!("a schedule is five fields, like `0 9 * * 1-5`; `{text}` is not");
        };
        // Both 0 and 7 are Sunday.
        let weekdays = field(weekday, 0, 7, &WEEKDAYS, 0).map_err(within("day of week"))?;
        Ok(Self {
            minutes: field(minute, 0, 59, &[], 0).map_err(within("minute"))?,
            hours: field(hour, 0, 23, &[], 0).map_err(within("hour"))?,
            days: field(day, 1, 31, &[], 0).map_err(within("day of month"))?,
            months: field(month, 1, 12, &MONTHS, 1).map_err(within("month"))?,
            weekdays: (weekdays | (weekdays >> 7)) & 0x7f,
            any_day: day.starts_with('*'),
            any_weekday: weekday.starts_with('*'),
        })
    }

    fn matches_day(&self, date: NaiveDate) -> bool {
        let day = has(self.days, date.day());
        let weekday = has(self.weekdays, date.weekday().num_days_from_sunday());
        has(self.months, date.month())
            && if self.any_day || self.any_weekday {
                day && weekday
            } else {
                day || weekday
            }
    }

    /// The first time strictly after `after`, or `None` for a date that does
    /// not exist, like 30 February.
    ///
    /// A time the clocks skip in spring runs as soon as they have; one they
    /// repeat in autumn runs the first time only.
    pub fn next<Z: TimeZone>(&self, after: &DateTime<Z>) -> Option<DateTime<Z>> {
        let zone = after.timezone();
        let first = after.date_naive();
        for offset in 0..HORIZON_DAYS {
            let date = first.checked_add_days(Days::new(offset))?;
            if !self.matches_day(date) {
                continue;
            }
            for hour in (0..24).filter(|hour| has(self.hours, *hour)) {
                for minute in (0..60).filter(|minute| has(self.minutes, *minute)) {
                    let naive = date.and_time(NaiveTime::from_hms_opt(hour, minute, 0)?);
                    let at = zone.from_local_datetime(&naive).earliest().or_else(|| {
                        // Skipped: the same distance past the gap's start.
                        let before = zone
                            .from_local_datetime(&(naive - TimeDelta::hours(3)))
                            .earliest()?;
                        Some(before + TimeDelta::hours(3))
                    });
                    if let Some(at) = at
                        && at > *after
                    {
                        return Some(at);
                    }
                }
            }
        }
        None
    }
}

fn has(bits: u64, value: u32) -> bool {
    bits & (1 << value) != 0
}

/// Name the field in the message itself: a client is shown only the outermost
/// error.
fn within(part: &'static str) -> impl Fn(anyhow::Error) -> anyhow::Error {
    move |error| anyhow!("{part}: {error:#}")
}

/// One field's values as bits. `names` stand for numbers from `first` up.
fn field(text: &str, low: u32, high: u32, names: &[&str], first: u32) -> Result<u64> {
    let value = |text: &str| -> Result<u32> {
        let named = names
            .iter()
            .position(|name| text.eq_ignore_ascii_case(name))
            .map(|at| at as u32 + first);
        let value = match named {
            Some(value) => value,
            None => text
                .parse()
                .with_context(|| format!("`{text}` is not a value"))?,
        };
        if !(low..=high).contains(&value) {
            bail!("{value} is not between {low} and {high}");
        }
        Ok(value)
    };
    let mut bits = 0;
    for part in text.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((range, step)) => (range, Some(step)),
            None => (part, None),
        };
        let (from, to) = match range.split_once('-') {
            _ if range == "*" => (low, high),
            Some((from, to)) => (value(from)?, value(to)?),
            // `5/15` is every fifteenth from five.
            None if step.is_some() => (value(range)?, high),
            None => (value(range)?, value(range)?),
        };
        if from > to {
            bail!("`{range}` runs backwards");
        }
        let step: u32 = match step {
            None => 1,
            Some(step) => step
                .parse()
                .ok()
                .filter(|step| *step > 0)
                .with_context(|| format!("`{step}` is not a step"))?,
        };
        for value in (from..=to).step_by(step as usize) {
            bits |= 1 << value;
        }
    }
    Ok(bits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono_tz::{America::New_York, Asia::Tokyo, Tz};

    fn next(schedule: &str, zone: Tz, after: &str) -> String {
        let after = chrono::NaiveDateTime::parse_from_str(after, "%Y-%m-%d %H:%M").unwrap();
        let after = zone.from_local_datetime(&after).earliest().unwrap();
        match Schedule::parse(schedule).unwrap().next(&after) {
            Some(at) => at.format("%Y-%m-%d %H:%M %a").to_string(),
            None => "never".into(),
        }
    }

    #[test]
    fn the_next_time_is_strictly_later_and_local() {
        // 2027-01-02 is a Saturday.
        let after = "2027-01-02 09:00";
        for (schedule, expected) in [
            ("0 9 * * *", "2027-01-03 09:00 Sun"),
            ("*/15 * * * *", "2027-01-02 09:15 Sat"),
            ("5/20 * * * *", "2027-01-02 09:05 Sat"),
            ("0 9 * * 1-5", "2027-01-04 09:00 Mon"),
            ("0 9 * * mon,WED", "2027-01-04 09:00 Mon"),
            ("30 8,18 * * *", "2027-01-02 18:30 Sat"),
            ("0 0 1 mar *", "2027-03-01 00:00 Mon"),
            ("0 0 * * 7", "2027-01-03 00:00 Sun"),
            ("@hourly", "2027-01-02 10:00 Sat"),
            ("@monthly", "2027-02-01 00:00 Mon"),
            ("0 0 29 2 *", "2028-02-29 00:00 Tue"),
            ("0 0 30 2 *", "never"),
        ] {
            assert_eq!(next(schedule, Tokyo, after), expected, "{schedule}");
        }
    }

    #[test]
    fn two_restricted_day_fields_match_either_and_a_star_matches_both() {
        let after = "2027-01-02 09:00";
        assert_eq!(
            next("0 0 13 * fri", Tokyo, after),
            "2027-01-08 00:00 Fri",
            "the Friday comes before the 13th"
        );
        assert_eq!(next("0 0 13 * *", Tokyo, after), "2027-01-13 00:00 Wed");
    }

    #[test]
    fn a_skipped_hour_runs_after_the_gap_and_a_repeated_one_runs_once() {
        // New York: 02:00 to 03:00 is skipped on 14 March 2027, and 01:00 to
        // 02:00 happens twice on 7 November.
        assert_eq!(
            next("30 2 * * *", New_York, "2027-03-13 12:00"),
            "2027-03-14 03:30 Sun"
        );
        let schedule = Schedule::parse("30 1 * * *").unwrap();
        let before = New_York
            .with_ymd_and_hms(2027, 11, 6, 12, 0, 0)
            .single()
            .unwrap();
        let first = schedule.next(&before).unwrap();
        let second = schedule.next(&first).unwrap();
        assert_eq!(first.date_naive().day(), 7);
        assert_eq!(second.date_naive().day(), 8);
    }

    #[test]
    fn what_is_not_a_schedule_says_which_part() {
        for (schedule, reason) in [
            ("0 9 * *", "five fields"),
            ("60 9 * * *", "minute: 60 is not between 0 and 59"),
            ("0 24 * * *", "hour"),
            ("0 0 0 * *", "day of month"),
            ("0 0 * foo *", "month"),
            ("0 0 * * 5-1", "backwards"),
            ("*/0 * * * *", "step"),
            ("1,,2 * * * *", "minute"),
        ] {
            let error = Schedule::parse(schedule).unwrap_err().to_string();
            assert!(error.contains(reason), "{schedule}: {error}");
        }
    }
}
