//! Payment dates: the day a payment is to arrive, and when it can no longer change.
//!
//! The Bank is in the US: its days are US Eastern days, and only weekdays count (no
//! holiday list). Every instruction has a **payment date**, a weekday, chosen by whoever
//! makes it:
//!
//! | Paid by          | Earliest date             | In progress from (its window)  |
//! |------------------|---------------------------|--------------------------------|
//! | anything electronic (book, ACH, Bacs, SEPA, wire) | the next weekday | the weekday before its date (book: the date itself) |
//! | check            | 5 weekdays from today     | 5 weekdays before its date     |
//!
//! A payment whose window hasn't opened yet can still be changed (its amount or date) or
//! cancelled. Once it's open the payment is being sent: the Settlement app may put it in
//! a file (book transfers are posted on their date), its money is checked then, and a
//! payment abroad gets its exchange rate then.

use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveDateTime, Utc, Weekday};

use crate::instructions::Rail;

/// How many weekdays before its date a check is mailed.
pub const CHECK_LEAD_DAYS: u32 = 5;

/// Today in US Eastern time.
///
/// In debug builds only, `PAYSYS_TODAY=YYYY-MM-DD` fixes it instead, so the regression
/// test can check the date rules on a known weekday or weekend day. Release builds (the
/// images) never look at it: nothing deployed can be told it's another day.
pub fn today() -> NaiveDate {
    #[cfg(debug_assertions)]
    if let Some(day) = fixed_today() {
        return day;
    }
    eastern_date(Utc::now())
}

/// The environment variable that fixes [`today`] in debug builds.
#[cfg(debug_assertions)]
pub const FIXED_TODAY_VAR: &str = "PAYSYS_TODAY";

/// `PAYSYS_TODAY`, read once. A value that isn't a date stops the process rather than
/// quietly running on the real date.
#[cfg(debug_assertions)]
fn fixed_today() -> Option<NaiveDate> {
    static FIXED: std::sync::OnceLock<Option<NaiveDate>> = std::sync::OnceLock::new();
    *FIXED.get_or_init(|| {
        let value = std::env::var(FIXED_TODAY_VAR).ok()?;
        let day = NaiveDate::parse_from_str(value.trim(), "%Y-%m-%d")
            .unwrap_or_else(|_| panic!("{FIXED_TODAY_VAR}={value:?} isn't a date (YYYY-MM-DD)"));
        tracing::warn!("{FIXED_TODAY_VAR}: today is fixed at {day} (debug build)");
        Some(day)
    })
}

/// The US Eastern date at `at`: UTC−5, or UTC−4 from the second Sunday in March (2:00
/// local) to the first Sunday in November (2:00 local), as US daylight saving time runs.
pub fn eastern_date(at: DateTime<Utc>) -> NaiveDate {
    eastern_time(at).date()
}

/// The US Eastern wall-clock time at `at` (see [`eastern_date`]).
pub fn eastern_time(at: DateTime<Utc>) -> NaiveDateTime {
    let year = at.year();
    // 2:00 EST = 7:00 UTC; 2:00 EDT = 6:00 UTC.
    let starts = nth_sunday(year, 3, 2).and_hms_opt(7, 0, 0).expect("a time");
    let ends = nth_sunday(year, 11, 1)
        .and_hms_opt(6, 0, 0)
        .expect("a time");
    let utc: NaiveDateTime = at.naive_utc();
    let offset = if utc >= starts && utc < ends { 4 } else { 5 };
    utc - Duration::hours(offset)
}

fn nth_sunday(year: i32, month: u32, n: u8) -> NaiveDate {
    NaiveDate::from_weekday_of_month_opt(year, month, Weekday::Sun, n).expect("a month has one")
}

/// Monday to Friday.
pub fn is_weekday(d: NaiveDate) -> bool {
    !matches!(d.weekday(), Weekday::Sat | Weekday::Sun)
}

/// `n` weekdays after `d` (or before, for negative `n`).
pub fn add_weekdays(d: NaiveDate, n: i32) -> NaiveDate {
    let step = if n < 0 { -1 } else { 1 };
    let mut left = n.unsigned_abs();
    let mut day = d;
    while left > 0 {
        day += Duration::days(step);
        if is_weekday(day) {
            left -= 1;
        }
    }
    day
}

/// Whether a payment on `rail` goes by check (mailed) rather than electronically.
pub fn by_check(rail: Rail) -> bool {
    rail == Rail::Check
}

/// The earliest payment date for a payment by check (`check`) or not, made `today`.
pub fn earliest(check: bool, today: NaiveDate) -> NaiveDate {
    add_weekdays(today, if check { CHECK_LEAD_DAYS as i32 } else { 1 })
}

/// The latest payment date for one made `today`: a year on.
pub fn latest(today: NaiveDate) -> NaiveDate {
    today + Duration::days(366)
}

/// The day a payment dated `date` on `rail` enters its window: from then on it's being
/// sent and can't change.
pub fn window_opens(rail: Rail, date: NaiveDate) -> NaiveDate {
    match rail {
        Rail::Book => date,
        Rail::Check => add_weekdays(date, -(CHECK_LEAD_DAYS as i32)),
        _ => add_weekdays(date, -1),
    }
}

/// Why `date` can't be a payment date for a payment by check (`check`) or not, made
/// `today`; `None` if it can.
pub fn refuse(check: bool, date: NaiveDate, today: NaiveDate) -> Option<String> {
    let first = earliest(check, today);
    if !is_weekday(date) {
        Some(format!(
            "the payment date {date} is a {}: pick a weekday",
            date.format("%A")
        ))
    } else if date < first {
        Some(if check {
            format!(
                "a check is mailed {CHECK_LEAD_DAYS} weekdays ahead: the earliest payment date \
                 is {first}"
            )
        } else {
            format!("the earliest payment date is {first}, the next weekday")
        })
    } else if date > latest(today) {
        Some("the payment date can be at most a year away".into())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    fn d(s: &str) -> NaiveDate {
        s.parse().unwrap()
    }

    #[test]
    fn eastern_days_follow_daylight_saving() {
        let at = |s: &str| Utc.from_utc_datetime(&s.parse::<NaiveDateTime>().unwrap());
        // Winter, UTC−5: 04:59 UTC is still the day before.
        assert_eq!(eastern_date(at("2026-12-01T04:59:00")), d("2026-11-30"));
        assert_eq!(eastern_date(at("2026-12-01T05:00:00")), d("2026-12-01"));
        // Summer, UTC−4.
        assert_eq!(eastern_date(at("2026-07-01T03:59:00")), d("2026-06-30"));
        assert_eq!(eastern_date(at("2026-07-01T04:00:00")), d("2026-07-01"));
        // 2026: DST from 8 March to 1 November.
        assert_eq!(eastern_date(at("2026-03-08T06:30:00")), d("2026-03-08"));
        assert_eq!(eastern_date(at("2026-03-08T04:30:00")), d("2026-03-07"));
    }

    #[test]
    fn weekdays_skip_weekends() {
        // 2026-11-27 is a Friday.
        assert_eq!(add_weekdays(d("2026-11-27"), 1), d("2026-11-30"));
        assert_eq!(add_weekdays(d("2026-11-30"), -1), d("2026-11-27"));
        assert_eq!(
            add_weekdays(d("2026-11-28"), 1),
            d("2026-11-30"),
            "from a Saturday"
        );
        assert_eq!(add_weekdays(d("2026-11-30"), 5), d("2026-12-07"));
        assert_eq!(add_weekdays(d("2026-11-30"), 0), d("2026-11-30"));
    }

    #[test]
    fn earliest_dates_and_windows() {
        let mon = d("2026-11-30");
        assert_eq!(earliest(false, mon), d("2026-12-01"));
        assert_eq!(earliest(true, mon), d("2026-12-07"));
        assert_eq!(
            earliest(false, d("2026-12-04")),
            d("2026-12-07"),
            "Friday: Monday"
        );
        // The earliest date's window opens today: it's sent at once.
        assert_eq!(window_opens(Rail::Ach, earliest(false, mon)), mon);
        assert_eq!(window_opens(Rail::Check, earliest(true, mon)), mon);
        assert_eq!(window_opens(Rail::Book, d("2026-12-01")), d("2026-12-01"));
        assert_eq!(window_opens(Rail::Wire, d("2026-12-07")), d("2026-12-04"));
    }

    #[test]
    fn refusals() {
        let mon = d("2026-11-30");
        assert!(
            refuse(false, d("2026-12-05"), mon)
                .unwrap()
                .contains("Saturday")
        );
        assert!(refuse(false, mon, mon).unwrap().contains("2026-12-01"));
        assert!(
            refuse(true, d("2026-12-04"), mon)
                .unwrap()
                .contains("2026-12-07")
        );
        assert!(refuse(true, d("2026-12-07"), mon).is_none());
        assert!(
            refuse(false, d("2028-01-03"), mon)
                .unwrap()
                .contains("a year")
        );
    }
}
