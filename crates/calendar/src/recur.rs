//! RRULE expansion (RFC 5545 section 3.3.10), for the subset that calendar
//! feeds use: FREQ DAILY/WEEKLY/MONTHLY/YEARLY with INTERVAL, COUNT, UNTIL,
//! BYDAY (with ordinals such as `3TU` and `-1FR`) and BYMONTHDAY.
//!
//! Occurrences are made from civil dates at the wall-clock time of DTSTART in
//! the zone of DTSTART, so a 09:00 series in a TZID zone stays at 09:00 across
//! a DST change. Iteration is bounded, so a malformed rule cannot loop
//! forever.

use jiff::{
    Span, Timestamp, Zoned,
    civil::{Date, DateTime, Time, Weekday},
    tz::TimeZone,
};

/// The bound on iterations of one rule.
const MAX_ITER: i64 = 100_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Freq {
    Daily,
    Weekly,
    Monthly,
    Yearly,
    /// HOURLY, MINUTELY, SECONDLY: only DTSTART is emitted.
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Until {
    Instant(Timestamp),
    /// A local time with no `Z`, read in the zone of DTSTART.
    Floating(DateTime),
    /// A date: the whole day is included.
    Date(Date),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ByDay {
    /// 0 for every matching weekday, else the n-th (negative from the end).
    ord: i8,
    weekday: Weekday,
}

/// A parsed RRULE.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Rule {
    freq: Option<Freq>,
    interval: i64,
    count: Option<u32>,
    until: Option<Until>,
    by_day: Vec<ByDay>,
    by_month_day: Vec<i8>,
}

impl Rule {
    /// Parses an RRULE value. Parts that do not parse are ignored.
    pub(crate) fn parse(rule: &str) -> Rule {
        let mut out = Rule {
            freq: None,
            interval: 1,
            count: None,
            until: None,
            by_day: Vec::new(),
            by_month_day: Vec::new(),
        };
        for part in rule.split(';') {
            let Some((key, val)) = part.split_once('=') else {
                continue;
            };
            let val = val.trim();
            match key.trim().to_ascii_uppercase().as_str() {
                "FREQ" => {
                    out.freq = Some(match val.to_ascii_uppercase().as_str() {
                        "DAILY" => Freq::Daily,
                        "WEEKLY" => Freq::Weekly,
                        "MONTHLY" => Freq::Monthly,
                        "YEARLY" => Freq::Yearly,
                        _ => Freq::Unsupported,
                    });
                }
                "INTERVAL" => {
                    if let Ok(n) = val.parse::<i64>()
                        && n > 0
                    {
                        out.interval = n;
                    }
                }
                "COUNT" => out.count = val.parse().ok(),
                "UNTIL" => out.until = parse_until(val),
                "BYDAY" => {
                    out.by_day = val.split(',').filter_map(parse_by_day).collect();
                }
                "BYMONTHDAY" => {
                    out.by_month_day = val
                        .split(',')
                        .filter_map(|s| s.trim().parse::<i8>().ok())
                        .filter(|d| *d != 0 && (-31..=31).contains(d))
                        .collect();
                }
                _ => {}
            }
        }
        out
    }

    fn until_passed(&self, occ: &Zoned) -> bool {
        match self.until {
            None => false,
            Some(Until::Instant(t)) => occ.timestamp() > t,
            Some(Until::Floating(dt)) => occ.datetime() > dt,
            Some(Until::Date(d)) => occ.date() > d,
        }
    }
}

fn parse_until(val: &str) -> Option<Until> {
    if let Some(s) = val.strip_suffix(['Z', 'z']) {
        let dt = parse_date_time(s)?;
        return dt
            .to_zoned(TimeZone::UTC)
            .ok()
            .map(|z| Until::Instant(z.timestamp()));
    }
    if val.len() == 8 {
        return parse_date(val).map(Until::Date);
    }
    parse_date_time(val).map(Until::Floating)
}

/// Parses `YYYYMMDD`.
pub(crate) fn parse_date(s: &str) -> Option<Date> {
    if s.len() != 8 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Date::new(
        s[..4].parse().ok()?,
        s[4..6].parse().ok()?,
        s[6..].parse().ok()?,
    )
    .ok()
}

/// Parses `YYYYMMDDTHHMMSS` (no zone suffix).
pub(crate) fn parse_date_time(s: &str) -> Option<DateTime> {
    let (date, time) = s.split_once(['T', 't'])?;
    if time.len() != 6 || !time.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let time = Time::new(
        time[..2].parse().ok()?,
        time[2..4].parse().ok()?,
        time[4..].parse().ok()?,
        0,
    )
    .ok()?;
    Some(parse_date(date)?.to_datetime(time))
}

/// Parses a BYDAY token such as `MO`, `3TU` or `-1FR`.
fn parse_by_day(tok: &str) -> Option<ByDay> {
    let tok = tok.trim().to_ascii_uppercase();
    let split = tok.len().checked_sub(2)?;
    let (ord, code) = tok.split_at(split);
    let weekday = match code {
        "SU" => Weekday::Sunday,
        "MO" => Weekday::Monday,
        "TU" => Weekday::Tuesday,
        "WE" => Weekday::Wednesday,
        "TH" => Weekday::Thursday,
        "FR" => Weekday::Friday,
        "SA" => Weekday::Saturday,
        _ => return None,
    };
    let ord = if ord.is_empty() {
        0
    } else {
        ord.parse::<i8>().ok().filter(|n| (-5..=5).contains(n))?
    };
    Some(ByDay { ord, weekday })
}

/// Counts and filters candidates, and hands the ones that pass to `f`.
struct Emitter<'a, F> {
    rule: &'a Rule,
    cutoff: Timestamp,
    emitted: u32,
    f: F,
}

impl<F: FnMut(Zoned)> Emitter<'_, F> {
    /// False when the series ends: COUNT, UNTIL, or past the cutoff.
    fn emit(&mut self, occ: Zoned) -> bool {
        self.emitted = self.emitted.saturating_add(1);
        if self.rule.count.is_some_and(|c| self.emitted > c)
            || self.rule.until_passed(&occ)
            || occ.timestamp() > self.cutoff
        {
            return false;
        }
        (self.f)(occ);
        true
    }
}

/// Expands `rule` from `dtstart` and calls `f` with each occurrence that
/// starts at or before `cutoff`, in order. COUNT is counted from DTSTART, so
/// the iteration always starts there; the caller removes occurrences that end
/// before its window.
pub(crate) fn expand(rule: &Rule, dtstart: &Zoned, cutoff: Timestamp, f: impl FnMut(Zoned)) {
    let Some(freq) = rule.freq else {
        return;
    };
    let tz = dtstart.time_zone().clone();
    let time = dtstart.time();
    let at = |date: Date| date.to_datetime(time).to_zoned(tz.clone()).ok();
    let add_days = |date: Date, n: i64| {
        Span::new()
            .try_days(n)
            .ok()
            .and_then(|s| date.checked_add(s).ok())
    };
    let d0 = dtstart.date();
    let start = dtstart.timestamp();
    let mut em = Emitter {
        rule,
        cutoff,
        emitted: 0,
        f,
    };

    match freq {
        Freq::Daily => {
            for i in 0..MAX_ITER {
                let Some(occ) = add_days(d0, i * rule.interval).and_then(at) else {
                    break;
                };
                if occ.timestamp() > cutoff {
                    break;
                }
                // BYDAY limits a daily rule ("every weekday").
                if !rule.by_day.is_empty()
                    && !rule.by_day.iter().any(|b| b.weekday == occ.weekday())
                {
                    continue;
                }
                if !em.emit(occ) {
                    break;
                }
            }
        }
        Freq::Weekly => {
            let mut days: Vec<Weekday> = rule.by_day.iter().map(|b| b.weekday).collect();
            if days.is_empty() {
                days.push(d0.weekday());
            }
            // In week order, so COUNT counts the earliest first.
            days.sort_by_key(|d| d.to_sunday_zero_offset());
            days.dedup();
            // Weeks start on Sunday. WKST matters only at INTERVAL > 1
            // boundaries; Sunday is right for the common weekly meeting.
            let Some(week_start) = add_days(d0, -i64::from(d0.weekday().to_sunday_zero_offset()))
            else {
                return;
            };
            for w in 0..MAX_ITER {
                let Some(base) = add_days(week_start, 7 * rule.interval * w) else {
                    return;
                };
                if at(base).is_none_or(|z| z.timestamp() > cutoff) {
                    return;
                }
                for wd in &days {
                    let offset = i64::from(wd.to_sunday_zero_offset());
                    let Some(occ) = add_days(base, offset).and_then(at) else {
                        continue;
                    };
                    if occ.timestamp() < start {
                        continue;
                    }
                    if !em.emit(occ) {
                        return;
                    }
                }
            }
        }
        Freq::Monthly => {
            let first = d0.first_of_month();
            for m in 0..MAX_ITER {
                // From the first of the month: adding months to the 31st
                // clamps, and the Go code then saw some months twice.
                let Some(month) = Span::new()
                    .try_months(m * rule.interval)
                    .ok()
                    .and_then(|s| first.checked_add(s).ok())
                else {
                    return;
                };
                if at(month).is_none_or(|z| z.timestamp() > cutoff) {
                    return;
                }
                for date in month_dates(rule, month, d0.day()) {
                    let Some(occ) = at(date) else { continue };
                    if occ.timestamp() < start {
                        continue;
                    }
                    if !em.emit(occ) {
                        return;
                    }
                }
            }
        }
        Freq::Yearly => {
            for y in 0..MAX_ITER {
                let Some(year) = i64::from(d0.year())
                    .checked_add(y * rule.interval)
                    .and_then(|y| i16::try_from(y).ok())
                else {
                    return;
                };
                // A date that does not exist this year (29 February) is
                // skipped, as RFC 5545 says.
                let Ok(date) = Date::new(year, d0.month(), d0.day()) else {
                    continue;
                };
                let Some(occ) = at(date) else { return };
                if !em.emit(occ) {
                    return;
                }
            }
        }
        Freq::Unsupported => {
            em.emit(dtstart.clone());
        }
    }
}

/// The dates a MONTHLY rule fires in the month that starts at `month`, in
/// order: by BYDAY, else by BYMONTHDAY, else on the day of DTSTART.
fn month_dates(rule: &Rule, month: Date, dtstart_day: i8) -> Vec<Date> {
    let days_in = month.days_in_month();
    let day = |d: i8| Date::new(month.year(), month.month(), d).ok();
    let mut out: Vec<Date> = if !rule.by_day.is_empty() {
        rule.by_day
            .iter()
            .flat_map(|b| {
                if b.ord == 0 {
                    // Every matching weekday of the month.
                    (1..=days_in)
                        .filter_map(day)
                        .filter(|d| d.weekday() == b.weekday)
                        .collect::<Vec<_>>()
                } else {
                    month
                        .nth_weekday_of_month(b.ord, b.weekday)
                        .ok()
                        .into_iter()
                        .collect()
                }
            })
            .collect()
    } else if !rule.by_month_day.is_empty() {
        rule.by_month_day
            .iter()
            .filter_map(|&dom| day(if dom < 0 { days_in + dom + 1 } else { dom }))
            .collect()
    } else {
        day(dtstart_day).into_iter().collect()
    };
    out.sort();
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(rule: &str, dtstart: &str, cutoff: &str) -> Vec<String> {
        let dtstart: Zoned = dtstart.parse().unwrap();
        let cutoff: Timestamp = cutoff.parse().unwrap();
        let mut out = Vec::new();
        expand(&Rule::parse(rule), &dtstart, cutoff, |z| {
            out.push(z.strftime("%Y-%m-%d %H:%M").to_string());
        });
        out
    }

    #[test]
    fn monthly_by_day_ordinals() {
        let got = run(
            "FREQ=MONTHLY;BYDAY=3TU",
            "2026-01-20T10:00:00+00:00[UTC]",
            "2026-04-30T00:00:00Z",
        );
        assert_eq!(
            got,
            [
                "2026-01-20 10:00",
                "2026-02-17 10:00",
                "2026-03-17 10:00",
                "2026-04-21 10:00"
            ]
        );
        let got = run(
            "FREQ=MONTHLY;BYDAY=-1FR;COUNT=2",
            "2026-01-30T10:00:00+00:00[UTC]",
            "2027-01-01T00:00:00Z",
        );
        assert_eq!(got, ["2026-01-30 10:00", "2026-02-27 10:00"]);
    }

    // BYDAY without an ordinal in a MONTHLY rule is every such weekday. The
    // Go code took the first one only.
    #[test]
    fn monthly_by_day_without_ordinal_is_every_weekday() {
        let got = run(
            "FREQ=MONTHLY;BYDAY=MO",
            "2026-06-01T09:00:00+00:00[UTC]",
            "2026-06-30T00:00:00Z",
        );
        assert_eq!(
            got,
            [
                "2026-06-01 09:00",
                "2026-06-08 09:00",
                "2026-06-15 09:00",
                "2026-06-22 09:00",
                "2026-06-29 09:00"
            ]
        );
    }

    // The Go code added months to DTSTART: 31 January + 1 month became
    // 3 March, so March was expanded twice.
    #[test]
    fn monthly_on_the_31st_skips_short_months_without_duplicates() {
        let got = run(
            "FREQ=MONTHLY",
            "2026-01-31T09:00:00+00:00[UTC]",
            "2026-06-01T00:00:00Z",
        );
        assert_eq!(
            got,
            ["2026-01-31 09:00", "2026-03-31 09:00", "2026-05-31 09:00"]
        );
    }

    #[test]
    fn monthly_by_month_day_from_the_end() {
        let got = run(
            "FREQ=MONTHLY;BYMONTHDAY=-1",
            "2026-01-31T09:00:00+00:00[UTC]",
            "2026-03-31T23:00:00Z",
        );
        assert_eq!(
            got,
            ["2026-01-31 09:00", "2026-02-28 09:00", "2026-03-31 09:00"]
        );
    }

    // The Go code ignored BYDAY in a DAILY rule, so "every weekday" also
    // showed on the weekend.
    #[test]
    fn daily_by_day_limits_the_days() {
        let got = run(
            "FREQ=DAILY;BYDAY=MO,TU,WE,TH,FR",
            "2026-08-28T09:00:00+00:00[UTC]", // a Friday
            "2026-09-01T23:00:00Z",
        );
        assert_eq!(
            got,
            ["2026-08-28 09:00", "2026-08-31 09:00", "2026-09-01 09:00"]
        );
    }

    #[test]
    fn weekly_interval_and_until() {
        let got = run(
            "FREQ=WEEKLY;INTERVAL=2;BYDAY=TU;UNTIL=20260915T235959Z",
            "2026-08-18T09:00:00+00:00[UTC]",
            "2027-01-01T00:00:00Z",
        );
        assert_eq!(
            got,
            ["2026-08-18 09:00", "2026-09-01 09:00", "2026-09-15 09:00"]
        );
    }

    // COUNT counts in date order even when BYDAY lists the days out of order.
    #[test]
    fn weekly_count_counts_in_date_order() {
        let got = run(
            "FREQ=WEEKLY;BYDAY=FR,MO;COUNT=2",
            "2026-08-24T09:00:00+00:00[UTC]", // a Monday
            "2027-01-01T00:00:00Z",
        );
        assert_eq!(got, ["2026-08-24 09:00", "2026-08-28 09:00"]);
    }

    // A floating UNTIL (no Z) was ignored by the Go code, so the series ran on.
    #[test]
    fn floating_and_date_until_end_the_series() {
        let got = run(
            "FREQ=DAILY;UNTIL=20260826T090000",
            "2026-08-24T09:00:00-04:00[America/New_York]",
            "2027-01-01T00:00:00Z",
        );
        assert_eq!(
            got,
            ["2026-08-24 09:00", "2026-08-25 09:00", "2026-08-26 09:00"]
        );
        let got = run(
            "FREQ=DAILY;UNTIL=20260825",
            "2026-08-24T09:00:00+00:00[UTC]",
            "2027-01-01T00:00:00Z",
        );
        assert_eq!(got, ["2026-08-24 09:00", "2026-08-25 09:00"]);
    }

    // A series in a TZID zone keeps its wall-clock time across a DST change.
    #[test]
    fn daily_keeps_wall_clock_across_dst() {
        let got = run(
            "FREQ=DAILY",
            "2026-10-31T09:00:00-04:00[America/New_York]",
            "2026-11-03T00:00:00Z",
        );
        assert_eq!(
            got,
            ["2026-10-31 09:00", "2026-11-01 09:00", "2026-11-02 09:00"]
        );
    }

    #[test]
    fn yearly_skips_a_missing_leap_day() {
        let got = run(
            "FREQ=YEARLY;COUNT=2",
            "2024-02-29T09:00:00+00:00[UTC]",
            "2030-01-01T00:00:00Z",
        );
        assert_eq!(got, ["2024-02-29 09:00", "2028-02-29 09:00"]);
    }

    #[test]
    fn no_freq_yields_nothing_and_unsupported_yields_dtstart() {
        assert!(
            run(
                "COUNT=3",
                "2026-08-24T09:00:00+00:00[UTC]",
                "2027-01-01T00:00:00Z"
            )
            .is_empty()
        );
        assert_eq!(
            run(
                "FREQ=HOURLY",
                "2026-08-24T09:00:00+00:00[UTC]",
                "2027-01-01T00:00:00Z"
            ),
            ["2026-08-24 09:00"]
        );
    }
}
