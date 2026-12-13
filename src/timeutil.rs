//! Small time helpers.

use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, TimeZone, Timelike};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Parses an RFC 3339 timestamp to unix seconds.
pub fn parse_rfc3339(s: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(s.trim())
        .ok()
        .map(|d| d.timestamp())
}

/// Remaining time until a timestamp: "3d 4h", "4h 11m", "12m" or "now".
pub fn until(ts: i64) -> String {
    countdown(ts - now_unix())
}

fn countdown(diff: i64) -> String {
    if diff <= 0 {
        return "now".into();
    }
    let d = diff / 86_400;
    let h = (diff % 86_400) / 3600;
    let m = (diff % 3600) / 60;
    if d > 0 {
        format!("{d}d {h}h")
    } else if h > 0 {
        format!("{h}h {m}m")
    } else {
        format!("{m}m")
    }
}

/// Time since a past timestamp: "28m" or "2h 5m".
pub fn age(ts: i64) -> String {
    let diff = (now_unix() - ts).max(0);
    if diff < 3600 {
        format!("{}m", diff / 60)
    } else {
        format!("{}h {}m", diff / 3600, (diff % 3600) / 60)
    }
}

/// Local wall-clock time of a timestamp: "today 11:40pm", "Wednesday 6am".
pub fn local_when(ts: i64) -> String {
    match Local.timestamp_opt(to_minute(ts), 0).single() {
        Some(t) => when(&t, Local::now().date_naive()),
        None => String::new(),
    }
}

fn when<Tz: TimeZone>(t: &DateTime<Tz>, today: NaiveDate) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let day = match (t.date_naive() - today).num_days() {
        0 => "today".to_string(),
        1 => "tomorrow".to_string(),
        2..=6 => t.format("%A").to_string(),
        _ => t.format("%a %-d %b").to_string(),
    };
    let time = if t.minute() == 0 {
        t.format("%-I%P")
    } else {
        t.format("%-I:%M%P")
    };
    format!("{day} {time}")
}

/// Coarse remaining time for long spans like a billing cycle: "11d", "7h", "12m"
/// or "now". Rounds down, so it never promises more time than is left.
pub fn until_short(ts: i64) -> String {
    short(ts - now_unix())
}

fn short(secs: i64) -> String {
    match secs {
        ..=0 => "now".into(),
        86_400.. => format!("{}d", secs / 86_400),
        3600.. => format!("{}h", secs / 3600),
        _ => format!("{}m", (secs / 60).max(1)),
    }
}

/// "5m ago" style age for a past timestamp.
pub fn ago(ts: i64) -> String {
    if now_unix() - ts < 60 {
        "just now".into()
    } else {
        format!("{} ago", age(ts))
    }
}

/// Time left until a future timestamp as dd:hh:mm.
pub fn window_until(ts: i64) -> String {
    window_countdown((ts - now_unix()).max(0))
}

/// Rounds to the nearest minute, so a reset at 19:59:59 reads as 8pm, not 7:59pm.
fn to_minute(ts: i64) -> i64 {
    (ts + 30).div_euclid(60) * 60
}

/// A reset date in the computer's time zone, as "Fri 16 Oct 2026, 2:30PM".
pub fn local_datetime(ts: i64) -> Option<String> {
    Local
        .timestamp_opt(to_minute(ts), 0)
        .single()
        .map(|date| format_datetime(&date.naive_local()))
}

fn format_datetime(date: &NaiveDateTime) -> String {
    date.format("%a %-d %b %Y, %-I:%M%p").to_string()
}

/// Local reset day and time for a weekly window, for example "Wed 2:30pm".
/// The weekday alone is enough because the window is at most a week long.
pub fn reset_date_time(ts: i64, clock_24h: bool) -> String {
    Local
        .timestamp_opt(to_minute(ts), 0)
        .single()
        .map(|t| {
            t.format(if clock_24h { "%a %H:%M" } else { "%a %-I:%M%P" })
                .to_string()
        })
        .unwrap_or_default()
}

/// dd:hh:mm, or hh:mm once under a day.
fn window_countdown(secs: i64) -> String {
    let (days, hours, mins) = (secs / 86_400, secs % 86_400 / 3600, secs % 3600 / 60);
    if days > 0 {
        format!("{days:02}:{hours:02}:{mins:02}")
    } else {
        format!("{hours:02}:{mins:02}")
    }
}

/// The visible "updated" age and time left both display whole minutes.
/// A refresh or reset can occur at any second of the minute.
pub enum MinuteTick {
    Age(i64),
    Countdown(i64),
    /// Relative calendar dates, and an optional timed renewal shown with `short`.
    Tooltip(Option<i64>),
}

impl MinuteTick {
    pub fn delay(&self) -> Duration {
        self.delay_at(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default(),
        )
    }

    fn delay_at(&self, now: Duration) -> Duration {
        let now_secs = now.as_secs() as i64;
        let seconds = match *self {
            Self::Age(updated) => 60 - (now_secs - updated).rem_euclid(60),
            // A floor-rounded countdown drops from 01:00 to 00:59 at 3599s.
            Self::Countdown(reset) if reset >= now_secs + 60 => (reset - now_secs) % 60 + 1,
            Self::Countdown(_) => return Duration::from_secs(60),
            Self::Tooltip(renewal) => {
                // A wall-clock minute catches midnight even on a stationary hover.
                let minute = 60 - now_secs.rem_euclid(60);
                let remaining = renewal.unwrap_or_default() - now_secs;
                let change = match remaining {
                    86_400.. => remaining % 86_400 + 1,
                    3600.. => remaining % 3600 + 1,
                    120.. => remaining % 60 + 1,
                    1.. => remaining, // "1m" persists until the renewal itself
                    _ => minute,
                };
                minute.min(change)
            }
        };
        Duration::from_secs(seconds as u64) - Duration::from_nanos(now.subsec_nanos().into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::FixedOffset;

    #[test]
    fn clock_ticks_at_the_next_visible_change() {
        let now = Duration::from_millis(83_250);
        let millis = |tick: MinuteTick| tick.delay_at(now).as_millis();
        assert_eq!(millis(MinuteTick::Age(83)), 59_750);
        assert_eq!(millis(MinuteTick::Age(24)), 750);
        assert_eq!(millis(MinuteTick::Countdown(143)), 750);
        assert_eq!(millis(MinuteTick::Countdown(202)), 59_750);
        assert_eq!(millis(MinuteTick::Countdown(142)), 60_000);
    }

    #[test]
    fn tooltip_tracks_midnight_and_short_renewals() {
        let midnight = Duration::from_millis(86_399_250);
        assert_eq!(
            MinuteTick::Tooltip(None).delay_at(midnight).as_millis(),
            750
        );
        let now = Duration::from_millis(83_250);
        let delay = |left| {
            MinuteTick::Tooltip(Some(83 + left))
                .delay_at(now)
                .as_millis()
        };
        for left in [86_400, 3600, 120, 1] {
            assert_ne!(short(left), short(left - 1));
            assert_eq!(delay(left), 750);
        }
        assert_eq!(delay(122), 2750);
        assert_eq!(delay(5), 4750);
        assert_eq!(delay(60), 36_750);
        assert_eq!(delay(0), 36_750);
    }

    #[test]
    fn dates() {
        assert_eq!(parse_rfc3339("2026-10-01T00:00:01Z"), Some(1_790_812_801));
        assert_eq!(
            parse_rfc3339("2026-10-01T02:00:00.123+02:00"),
            Some(1_790_812_800)
        );
        assert_eq!(
            parse_rfc3339("2026-09-15T20:00:00.838238+00:00"),
            Some(1_789_502_400)
        );
        assert_eq!(parse_rfc3339("nope"), None);
    }

    #[test]
    fn window_countdown_drops_days_under_a_day() {
        assert_eq!(window_countdown(86_400 + 2 * 3600 + 3 * 60 + 4), "01:02:03");
        assert_eq!(window_countdown(86_400), "01:00:00");
        assert_eq!(window_countdown(3 * 3600 + 29 * 60 + 59), "03:29");
        assert_eq!(window_countdown(42), "00:00");
    }

    #[test]
    fn formats_reset_time_as_12_hour() {
        let at = |h, m| {
            chrono::NaiveDate::from_ymd_opt(2026, 10, 16)
                .unwrap()
                .and_hms_opt(h, m, 0)
                .unwrap()
        };
        assert_eq!(format_datetime(&at(21, 11)), "Fri 16 Oct 2026, 9:11PM");
        assert_eq!(format_datetime(&at(0, 5)), "Fri 16 Oct 2026, 12:05AM");
        assert_eq!(format_datetime(&at(12, 0)), "Fri 16 Oct 2026, 12:00PM");
    }

    #[test]
    fn parses_rfc3339() {
        assert_eq!(parse_rfc3339("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_rfc3339("2026-10-13T02:35:28.308Z"),
            Some(1_791_858_928)
        );
        assert_eq!(
            parse_rfc3339("2026-10-13T12:35:28.943648+10:00"),
            Some(1_791_858_928)
        );
        assert_eq!(parse_rfc3339("not a time"), None);
    }

    #[test]
    fn local_times() {
        let tz = FixedOffset::east_opt(10 * 3600).unwrap();
        let today = NaiveDate::from_ymd_opt(2026, 9, 11).unwrap(); // a Friday
        let at = |s: &str| DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&tz);
        assert_eq!(when(&at("2026-09-11T13:40:00Z"), today), "today 11:40pm");
        assert_eq!(when(&at("2026-09-11T20:00:00Z"), today), "tomorrow 6am");
        assert_eq!(when(&at("2026-09-15T20:00:00Z"), today), "Wednesday 6am");
        assert_eq!(when(&at("2026-09-19T02:00:00Z"), today), "Sat 19 Sep 12pm");
    }

    #[test]
    fn short_countdowns() {
        let got: Vec<String> = [
            -5,
            0,
            30,
            59 * 60,
            3600,
            7 * 3600 + 59 * 60,
            86_400,
            11 * 86_400 + 22 * 3600,
        ]
        .into_iter()
        .map(short)
        .collect();
        assert_eq!(got, ["now", "now", "1m", "59m", "1h", "7h", "1d", "11d"]);
    }
}
