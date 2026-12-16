//! Time and duration text, in the forms the panel prints.

use jiff::{SignedDuration, Zoned};

/// Whole minutes in `d`, truncated toward zero (Go `int(d.Minutes())`).
fn whole_minutes(d: SignedDuration) -> i64 {
    d.as_secs() / 60
}

/// Whether two times fall on the same calendar date, each in its own zone.
pub(crate) fn same_day(a: &Zoned, b: &Zoned) -> bool {
    a.date() == b.date()
}

/// A wall time in the panel's clock format: "3:04 PM" or "15:04".
///
/// The 12-hour form has no leading zero and always carries the meridiem: a
/// bare "4:33" is ambiguous on a display read from across a room.
pub(crate) fn format_clock(t: &Zoned, clock24: bool) -> String {
    if clock24 {
        t.strftime("%H:%M").to_string()
    } else {
        t.strftime("%-I:%M %p").to_string()
    }
}

/// A start and end as one span, e.g. "10:30 – 11:00 AM".
///
/// The start drops its meridiem when both ends share it, which keeps the line
/// short enough for a stacked row.
pub(crate) fn format_range(start: &Zoned, end: &Zoned, clock24: bool) -> String {
    if clock24 {
        return format!(
            "{} – {}",
            format_clock(start, true),
            format_clock(end, true)
        );
    }
    let s = if start.strftime("%p").to_string() == end.strftime("%p").to_string() {
        start.strftime("%-I:%M").to_string()
    } else {
        format_clock(start, false)
    };
    format!("{s} – {}", format_clock(end, false))
}

/// A date as the clock shows it: "Tue, Aug 25".
pub(crate) fn format_short_date(t: &Zoned) -> String {
    t.strftime("%a, %b %-d").to_string()
}

/// A duration the way the cards show it: "45m", "2h", "1h30m". Under a minute
/// reads as "1m": a badge saying "0M LEFT" looks broken.
pub(crate) fn short_duration(d: SignedDuration) -> String {
    let m = whole_minutes(d).max(1);
    if m < 60 {
        return format!("{m}m");
    }
    let (h, rem) = (m / 60, m % 60);
    if rem == 0 {
        format!("{h}h")
    } else {
        format!("{h}h{rem}m")
    }
}

/// The FREE FOR headline: "34 min", "2 hr", "1 hr 20 min". Spelled out because
/// it is the largest text on the panel.
pub(crate) fn long_duration(d: SignedDuration) -> String {
    let m = whole_minutes(d).max(1);
    if m < 60 {
        return format!("{m} min");
    }
    let (h, rem) = (m / 60, m % 60);
    if rem == 0 {
        format!("{h} hr")
    } else {
        format!("{h} hr {rem} min")
    }
}

/// A span the way a person says it, rounded to the minute: "45m", "1h",
/// "1h 30m". A span that is not positive reads as "—".
pub(crate) fn human_duration(d: SignedDuration) -> String {
    if d <= SignedDuration::ZERO {
        return "—".to_owned();
    }
    // Round half up to the minute (d is positive here).
    let total = (d.as_millis() + 30_000) / 60_000;
    let (h, m) = (total / 60, total % 60);
    match (h, m) {
        (0, m) => format!("{m}m"),
        (h, 0) => format!("{h}h"),
        (h, m) => format!("{h}h {m}m"),
    }
}

/// The wait until an event starts. Under a minute, or already started, reads
/// as "now": truncating would print "0m" for the whole final minute.
pub(crate) fn until_text(now: &Zoned, start: &Zoned) -> String {
    let d = start.duration_since(now);
    if d < SignedDuration::from_mins(1) {
        return "now".to_owned();
    }
    let mins = whole_minutes(d);
    if mins < 60 {
        return format!("{mins}m");
    }
    let (h, m) = (mins / 60, mins % 60);
    if m == 0 {
        format!("{h}h")
    } else {
        format!("{h}h{m:02}m")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::utc;

    #[test]
    fn clock_matches_go_layouts() {
        let t = utc(2026, 8, 25, 14, 5);
        assert_eq!(format_clock(&t, false), "2:05 PM");
        assert_eq!(format_clock(&t, true), "14:05");
        let m = utc(2026, 8, 25, 0, 7);
        assert_eq!(format_clock(&m, false), "12:07 AM");
        assert_eq!(format_clock(&m, true), "00:07");
        assert_eq!(format_short_date(&t), "Tue, Aug 25");
        assert_eq!(
            format_short_date(&utc(2026, 9, 1, 0, 0)),
            "Tue, Sep 1",
            "no leading zero on the day"
        );
    }

    #[test]
    fn range_drops_a_shared_meridiem() {
        let a = utc(2026, 8, 25, 10, 30);
        let b = utc(2026, 8, 25, 11, 0);
        let c = utc(2026, 8, 25, 13, 0);
        assert_eq!(format_range(&a, &b, false), "10:30 – 11:00 AM");
        assert_eq!(format_range(&a, &c, false), "10:30 AM – 1:00 PM");
        assert_eq!(format_range(&a, &c, true), "10:30 – 13:00");
    }

    #[test]
    fn durations() {
        let m = SignedDuration::from_mins;
        assert_eq!(short_duration(SignedDuration::from_secs(20)), "1m");
        assert_eq!(short_duration(m(45)), "45m");
        assert_eq!(short_duration(m(120)), "2h");
        assert_eq!(short_duration(m(90)), "1h30m");
        assert_eq!(long_duration(m(34)), "34 min");
        assert_eq!(long_duration(m(120)), "2 hr");
        assert_eq!(long_duration(m(80)), "1 hr 20 min");
        assert_eq!(human_duration(SignedDuration::ZERO), "—");
        assert_eq!(
            human_duration(SignedDuration::from_secs(29 * 60 + 30)),
            "30m"
        );
        assert_eq!(human_duration(m(60)), "1h");
        assert_eq!(human_duration(m(90)), "1h 30m");
    }

    #[test]
    fn until() {
        let now = utc(2026, 8, 25, 9, 0);
        let at = |mins: i64| now.saturating_add(SignedDuration::from_mins(mins));
        assert_eq!(until_text(&now, &at(-5)), "now");
        assert_eq!(
            until_text(&now, &now.saturating_add(SignedDuration::from_secs(30))),
            "now"
        );
        assert_eq!(until_text(&now, &at(20)), "20m");
        assert_eq!(until_text(&now, &at(120)), "2h");
        assert_eq!(until_text(&now, &at(65)), "1h05m");
    }
}
