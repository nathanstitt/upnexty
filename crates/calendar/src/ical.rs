//! iCal (RFC 5545) feeds: parsing VEVENTs into concrete occurrences inside a
//! bounded window, with RRULE expansion, EXDATE exclusions and RECURRENCE-ID
//! overrides. No external iCal library.

use std::collections::{HashMap, HashSet};

use jiff::{SignedDuration, Span, Timestamp, Zoned, tz::TimeZone};

use crate::recur::{self, Rule};
use crate::{Event, Rsvp, keep_cancelled};

/// How far back occurrences are kept.
///
/// Wide enough to reach the start of any day, because the panel shows the
/// last thing that happened however long ago; [`crate::trim_past`] then cuts
/// the merged set to [`crate::KEEP_PAST`] slots.
pub(crate) const PAST_WINDOW: SignedDuration = SignedDuration::from_hours(24);

/// The window of occurrences a fetch returns: back [`PAST_WINDOW`] from now,
/// forward `days_ahead` calendar days in the configured zone.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Window {
    pub(crate) start: Timestamp,
    pub(crate) cutoff: Timestamp,
}

impl Window {
    pub(crate) fn new(now: Timestamp, days_ahead: u32, tz: &TimeZone) -> Window {
        let start = now.checked_sub(PAST_WINDOW).unwrap_or(Timestamp::MIN);
        let cutoff = now
            .to_zoned(tz.clone())
            .checked_add(
                Span::new()
                    .try_days(i64::from(days_ahead))
                    .unwrap_or_default(),
            )
            .map_or(Timestamp::MAX, |z| z.timestamp());
        Window { start, cutoff }
    }
}

/// One property line: its parameters (names upper-case) and its raw value.
#[derive(Debug, Clone, Default)]
struct Prop {
    params: HashMap<String, String>,
    value: String,
}

impl Prop {
    fn param(&self, name: &str) -> Option<&str> {
        self.params.get(name).map(String::as_str)
    }
}

/// The raw properties of one VEVENT. Every occurrence of a property is kept
/// (EXDATE and ATTENDEE repeat); [`VEvent::get`] returns the last one.
#[derive(Debug, Default)]
struct VEvent {
    props: HashMap<String, Vec<Prop>>,
}

impl VEvent {
    fn get(&self, key: &str) -> Option<&Prop> {
        self.props.get(key).and_then(|v| v.last())
    }

    fn val(&self, key: &str) -> &str {
        self.get(key).map_or("", |p| p.value.as_str())
    }

    fn all(&self, key: &str) -> &[Prop] {
        self.props.get(key).map_or(&[], Vec::as_slice)
    }
}

/// Expands an iCal feed into the occurrences in the window
/// `[now - 24h, now + days_ahead]`, sorted by start.
///
/// `tz` is the configured zone. It applies to every time without a TZID,
/// which includes every all-day date, and all returned times are in it.
/// `owner_email` finds the owner's ATTENDEE line for the RSVP; empty skips
/// that.
///
/// The result is not trimmed: it is one feed, and the panel wants the last
/// finished event across all of them (see [`crate::trim_past`]).
pub fn parse(
    body: &[u8],
    cal_name: &str,
    color: &str,
    now: Timestamp,
    days_ahead: u32,
    owner_email: &str,
    tz: &TimeZone,
) -> Vec<Event> {
    let text = String::from_utf8_lossy(body);
    let text = unfold(&text);
    let vevents = read_vevents(&text);

    // Overrides (VEVENTs with RECURRENCE-ID) by UID and the occurrence they
    // replace, so that the generated occurrence is left out.
    let overrides: HashSet<String> = vevents
        .iter()
        .filter_map(|ve| {
            let (t, all_day) = parse_time(ve.get("RECURRENCE-ID")?, tz)?;
            Some(override_key(ve.val("UID"), &occ_key(&t, all_day)))
        })
        .collect();

    let ctx = Ctx {
        cal_name,
        color,
        owner: owner_email,
        tz,
        window: Window::new(now, days_ahead, tz),
    };
    let mut events: Vec<Event> = vevents
        .iter()
        .flat_map(|ve| expand_vevent(ve, &ctx, &overrides))
        .collect();
    // By instant, not by text: text order breaks across offsets.
    events.sort_by_key(|e| e.start.timestamp());
    events
}

/// Joins folded lines (a line break followed by a space or a tab).
fn unfold(s: &str) -> String {
    s.replace("\r\n ", "")
        .replace("\r\n\t", "")
        .replace("\n ", "")
        .replace("\n\t", "")
}

/// Collects the VEVENT blocks. Lines outside a VEVENT (VTIMEZONE has its own
/// RRULE and DTSTART) and lines in a component nested in it (a VALARM has
/// its own DESCRIPTION, SUMMARY and ATTENDEE) are skipped.
fn read_vevents(text: &str) -> Vec<VEvent> {
    let mut out = Vec::new();
    let mut cur: Option<VEvent> = None;
    let mut nested = 0usize;
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if line.eq_ignore_ascii_case("BEGIN:VEVENT") {
            cur = Some(VEvent::default());
            nested = 0;
            continue;
        }
        if line.eq_ignore_ascii_case("END:VEVENT") {
            out.extend(cur.take());
            continue;
        }
        let Some(ve) = cur.as_mut() else { continue };
        let upper = line.get(..6).map(str::to_ascii_uppercase);
        if upper.as_deref() == Some("BEGIN:") {
            nested += 1;
            continue;
        }
        if line.len() >= 4 && line[..4].eq_ignore_ascii_case("END:") {
            nested = nested.saturating_sub(1);
            continue;
        }
        if nested > 0 {
            continue;
        }
        let Some((name, prop)) = parse_line(line) else {
            continue;
        };
        ve.props.entry(name).or_default().push(prop);
    }
    out
}

/// Splits `NAME;PARAM=V;PARAM="V":value`. A colon or semicolon inside a
/// quoted parameter value (`CN="Doe; Jane"`) does not split.
fn parse_line(line: &str) -> Option<(String, Prop)> {
    let mut in_quote = false;
    let mut fields = Vec::new();
    let mut field_start = 0;
    let mut value_start = None;
    for (i, c) in line.char_indices() {
        match c {
            '"' => in_quote = !in_quote,
            ';' if !in_quote => {
                fields.push(&line[field_start..i]);
                field_start = i + 1;
            }
            ':' if !in_quote => {
                fields.push(&line[field_start..i]);
                value_start = Some(i + 1);
                break;
            }
            _ => {}
        }
    }
    let value = &line[value_start?..];
    let (name, params) = fields.split_first()?;
    let params = params
        .iter()
        .filter_map(|p| {
            let (k, v) = p.split_once('=')?;
            // The value keeps its case: a TZID is case-sensitive.
            Some((k.to_ascii_uppercase(), v.trim_matches('"').to_owned()))
        })
        .collect();
    Some((
        name.to_ascii_uppercase(),
        Prop {
            params,
            value: value.to_owned(),
        },
    ))
}

/// The owner's email from a Google iCal URL,
/// `.../calendar/ical/<url-encoded email>/<private key>/basic.ics`. Empty
/// when the URL has another shape; the RSVP is then not read.
pub(crate) fn owner_from_url(url: &str) -> String {
    const MARKER: &str = "/ical/";
    let Some(i) = url.find(MARKER) else {
        return String::new();
    };
    let rest = &url[i + MARKER.len()..];
    let Some((email, _)) = rest.split_once('/') else {
        return String::new();
    };
    query_unescape(email).map_or_else(String::new, |e| e.to_lowercase())
}

/// Decodes `%XX` and `+`, as Go's `url.QueryUnescape` does.
fn query_unescape(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                let hex = s.get(i + 1..i + 3)?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

/// The owner's PARTSTAT, or [`Rsvp::None`] when the owner is not an
/// attendee (an event they organize, a personal calendar).
fn owner_status(ve: &VEvent, owner: &str) -> Rsvp {
    if owner.is_empty() {
        return Rsvp::None;
    }
    for a in ve.all("ATTENDEE") {
        let value = a.value.trim();
        let mail = value
            .get(..7)
            .filter(|p| p.eq_ignore_ascii_case("mailto:"))
            .map_or(value, |_| &value[7..]);
        let cn = a.param("CN").unwrap_or("");
        if mail.eq_ignore_ascii_case(owner) || cn.eq_ignore_ascii_case(owner) {
            return rsvp_from_partstat(a.param("PARTSTAT").unwrap_or(""));
        }
    }
    Rsvp::None
}

fn rsvp_from_partstat(s: &str) -> Rsvp {
    match s.to_ascii_uppercase().as_str() {
        "ACCEPTED" => Rsvp::Accepted,
        "NEEDS-ACTION" => Rsvp::NeedsAction,
        "TENTATIVE" => Rsvp::Tentative,
        "DECLINED" => Rsvp::Declined,
        _ => Rsvp::None,
    }
}

/// Resolves DTSTART, DTEND, RECURRENCE-ID or one EXDATE value, and reports
/// whether it is a date (all-day). `tz` applies when there is no TZID, which
/// is always the case for a date.
fn parse_time(p: &Prop, tz: &TimeZone) -> Option<(Zoned, bool)> {
    parse_value(p.value.trim(), p, tz)
}

fn parse_value(v: &str, p: &Prop, tz: &TimeZone) -> Option<(Zoned, bool)> {
    if p.param("VALUE")
        .is_some_and(|s| s.eq_ignore_ascii_case("DATE"))
        || v.len() == 8
    {
        let date = recur::parse_date(v)?;
        return Some((date.to_zoned(tz.clone()).ok()?, true));
    }
    if let Some(s) = v.strip_suffix(['Z', 'z']) {
        let dt = recur::parse_date_time(s)?;
        return Some((dt.to_zoned(TimeZone::UTC).ok()?, false));
    }
    let zone = p
        .param("TZID")
        .and_then(upnext_config::time_zone)
        .unwrap_or_else(|| tz.clone());
    let dt = recur::parse_date_time(v)?;
    Some((dt.to_zoned(zone).ok()?, false))
}

/// The key of one occurrence for EXDATE and RECURRENCE-ID matching. A time
/// is keyed in UTC, so an EXDATE in `Z` form matches an occurrence made in a
/// TZID zone.
fn occ_key(t: &Zoned, all_day: bool) -> String {
    if all_day {
        t.strftime("%Y%m%d").to_string()
    } else {
        t.timestamp().strftime("%Y%m%dT%H%M%SZ").to_string()
    }
}

fn override_key(uid: &str, occ: &str) -> String {
    format!("{uid}|{occ}")
}

/// iCal text unescaping (`\n`, `\N`, `\,`, `\;`, `\\`), in one pass: the Go
/// chain of replacements turned `\\n` (a backslash, then `n`) into a line
/// break.
fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n' | 'N') => out.push('\n'),
            Some(c @ (',' | ';' | '\\')) => out.push(c),
            Some(c) => {
                out.push('\\');
                out.push(c);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// The length of each occurrence.
#[derive(Debug, Clone, Copy)]
enum Length {
    /// All-day: calendar days, so a day across a DST change is still a day.
    Days(i64),
    Exact(SignedDuration),
}

impl Length {
    fn end(self, start: &Zoned) -> Option<Zoned> {
        match self {
            Length::Days(n) => start.checked_add(Span::new().try_days(n).ok()?).ok(),
            Length::Exact(d) => start.checked_add(d).ok(),
        }
    }
}

struct Ctx<'a> {
    cal_name: &'a str,
    color: &'a str,
    owner: &'a str,
    tz: &'a TimeZone,
    window: Window,
}

/// Turns one VEVENT into its occurrences in the window.
fn expand_vevent(ve: &VEvent, ctx: &Ctx<'_>, overrides: &HashSet<String>) -> Vec<Event> {
    let status = owner_status(ve, ctx.owner);
    // A declined event is not shown and not counted.
    if status == Rsvp::Declined {
        return Vec::new();
    }
    let cancelled = ve.val("STATUS").trim().eq_ignore_ascii_case("CANCELLED");
    if cancelled && !keep_cancelled(status) {
        return Vec::new();
    }
    let Some((start, all_day)) = ve.get("DTSTART").and_then(|p| parse_time(p, ctx.tz)) else {
        tracing::debug!(
            uid = ve.val("UID"),
            dtstart = ve.val("DTSTART"),
            "skipping a VEVENT with no usable DTSTART"
        );
        return Vec::new();
    };

    // DTEND - DTSTART; else 1 day for all-day, 1 hour for timed.
    let end = ve.get("DTEND").and_then(|p| parse_time(p, ctx.tz));
    let length = match (all_day, end) {
        (true, Some((end, _))) => {
            let days = start
                .date()
                .until(end.date())
                .ok()
                .map_or(0, |s| i64::from(s.get_days()));
            Length::Days(if days > 0 { days } else { 1 })
        }
        (true, None) => Length::Days(1),
        (false, Some((end, _))) if end.timestamp() > start.timestamp() => {
            Length::Exact(start.timestamp().duration_until(end.timestamp()))
        }
        (false, _) => Length::Exact(SignedDuration::from_hours(1)),
    };

    let title = match unescape(ve.val("SUMMARY")) {
        t if t.is_empty() => "(no title)".to_owned(),
        t => t,
    };
    let uid = ve.val("UID");
    let location = unescape(ve.val("LOCATION"));
    let description = unescape(ve.val("DESCRIPTION"));
    let make = |s: Zoned| -> Option<Event> {
        let e = length.end(&s)?;
        if e.timestamp() < ctx.window.start || s.timestamp() > ctx.window.cutoff {
            return None;
        }
        Some(Event {
            calendar: ctx.cal_name.to_owned(),
            color: ctx.color.to_owned(),
            title: title.clone(),
            uid: uid.to_owned(),
            location: location.clone(),
            description: description.clone(),
            start: s.with_time_zone(ctx.tz.clone()),
            end: e.with_time_zone(ctx.tz.clone()),
            all_day,
            status,
            cancelled,
        })
    };

    // An override VEVENT (RECURRENCE-ID) is one occurrence of its series;
    // the generated one was already left out through `overrides`.
    let rrule = ve.get("RRULE");
    if ve.get("RECURRENCE-ID").is_some() || rrule.is_none() {
        return make(start).into_iter().collect();
    }
    let rule = Rule::parse(rrule.map_or("", |p| p.value.as_str()));

    let excluded: HashSet<String> = ve
        .all("EXDATE")
        .iter()
        .flat_map(|ex| ex.value.split(',').map(move |v| (ex, v.trim())))
        .filter_map(|(ex, v)| parse_value(v, ex, ctx.tz))
        .map(|(t, ad)| occ_key(&t, ad))
        .collect();

    let mut out = Vec::new();
    recur::expand(&rule, &start, ctx.window.cutoff, |occ| {
        let key = occ_key(&occ, all_day);
        if excluded.contains(&key) || overrides.contains(&override_key(uid, &key)) {
            return;
        }
        out.extend(make(occ));
    });
    out
}

/// Used by the module tests and by `fetch` tests.
#[cfg(test)]
pub(crate) fn testdata(name: &str) -> Vec<u8> {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/");
    std::fs::read(format!("{path}{name}")).unwrap()
}

#[cfg(test)]
mod tests {
    use jiff::{ToSpan, civil::Weekday};

    use super::*;

    /// A fixed "now" in the fixture window: Mon 2026-08-24 08:00 UTC.
    fn reference() -> Timestamp {
        "2026-08-24T08:00:00Z".parse().unwrap()
    }

    fn parse_utc(name: &str, days: u32, owner: &str) -> Vec<Event> {
        parse(
            &testdata(name),
            "Work",
            "#fff",
            reference(),
            days,
            owner,
            &TimeZone::UTC,
        )
    }

    fn titles(evs: &[Event]) -> Vec<&str> {
        evs.iter().map(|e| e.title.as_str()).collect()
    }

    fn find<'a>(evs: &'a [Event], title: &str) -> &'a Event {
        evs.iter()
            .find(|e| e.title == title)
            .unwrap_or_else(|| panic!("{title} not found in {:?}", titles(evs)))
    }

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    #[test]
    fn single_event() {
        let evs = parse_utc("basic.ics", 7, "");
        let got = find(&evs, "Design Review");
        assert_eq!(got.start.timestamp(), ts("2026-08-26T14:00:00Z"));
        assert_eq!(got.location, "Conference Room B");
        assert!(!got.all_day);
        assert_eq!(
            (got.calendar.as_str(), got.color.as_str()),
            ("Work", "#fff")
        );
    }

    #[test]
    fn all_day_event() {
        let evs = parse_utc("basic.ics", 7, "");
        let got = find(&evs, "Company Holiday");
        assert!(got.all_day);
        assert_eq!(got.end.timestamp(), ts("2026-08-28T00:00:00Z"));
    }

    #[test]
    fn unfolds_long_lines() {
        let evs = parse_utc("basic.ics", 7, "");
        find(
            &evs,
            "A meeting with a very long title that RFC 5545 requires be folded across lines",
        );
    }

    #[test]
    fn expands_weekly_by_day() {
        let evs = parse_utc("recurring.ics", 7, "");
        let days: Vec<Weekday> = evs
            .iter()
            .filter(|e| e.title == "Standup")
            .map(|e| e.start.weekday())
            .collect();
        assert!(days.len() >= 3, "expected >=3 Standups, got {days:?}");
        for d in days {
            assert!(
                matches!(d, Weekday::Monday | Weekday::Wednesday | Weekday::Friday),
                "Standup on {d:?}"
            );
        }
    }

    #[test]
    fn honors_exdate() {
        let evs = parse_utc("recurring.ics", 7, "");
        let excluded = ts("2026-08-27T09:00:00Z");
        assert!(
            !evs.iter()
                .any(|e| e.title == "Daily Sync" && e.start.timestamp() == excluded),
            "EXDATE occurrence was not excluded"
        );
    }

    #[test]
    fn applies_recurrence_override() {
        let evs = parse_utc("recurring.ics", 7, "");
        let moved = find(&evs, "Daily Sync (moved)");
        assert_eq!(moved.start.timestamp(), ts("2026-08-28T11:00:00Z"));
        let original = ts("2026-08-28T09:00:00Z");
        assert!(
            !evs.iter()
                .any(|e| e.title == "Daily Sync" && e.start.timestamp() == original),
            "overridden occurrence still present at its original time"
        );
    }

    #[test]
    fn no_duplicate_occurrences() {
        let evs = parse_utc("recurring.ics", 7, "");
        let mut seen = HashSet::new();
        for e in &evs {
            assert!(seen.insert(e.key()), "duplicate occurrence {}", e.key());
        }
    }

    // At 1 day from Mon 08:00, only the Standup at 13:00 that day is in the
    // window; the Daily Sync starts the next day at 09:00, after the cutoff.
    #[test]
    fn respects_window() {
        let evs = parse_utc("recurring.ics", 1, "");
        assert_eq!(titles(&evs), ["Standup"]);
        let cutoff = ts("2026-08-25T08:00:00Z");
        assert!(evs.iter().all(|e| e.start.timestamp() <= cutoff));
    }

    #[test]
    fn sorts_chronologically() {
        let evs = parse_utc("recurring.ics", 7, "");
        assert!(evs.len() >= 2);
        assert!(
            evs.windows(2)
                .all(|w| w[0].start.timestamp() <= w[1].start.timestamp())
        );
    }

    #[test]
    fn drops_declined_events() {
        let evs = parse_utc("basic.ics", 7, "owner@example.com");
        assert!(!titles(&evs).contains(&"Skipped Sync"));
    }

    #[test]
    fn accepted_event_carries_status() {
        let evs = parse_utc("basic.ics", 7, "owner@example.com");
        assert_eq!(find(&evs, "Confirmed Sync").status, Rsvp::Accepted);
    }

    #[test]
    fn defaults_duration_without_dtend() {
        let evs = parse_utc("basic.ics", 7, "");
        let e = find(&evs, "Open-Ended Chat");
        assert_eq!(
            e.start.duration_until(&e.end),
            SignedDuration::from_hours(1)
        );
    }

    // An all-day date has no zone of its own: it must be midnight in the
    // configured zone, or it sits 5-6 hours off the NOW line. Before the fix
    // the Go code read it in the board's local zone (UTC).
    #[test]
    fn all_day_event_honors_configured_zone() {
        let chicago = TimeZone::get("America/Chicago").unwrap();
        let evs = parse(
            &testdata("basic.ics"),
            "Work",
            "#fff",
            reference(),
            7,
            "",
            &chicago,
        );
        let got = find(&evs, "Company Holiday");
        assert_eq!(got.start.time_zone().iana_name(), Some("America/Chicago"));
        assert_eq!(got.start.timestamp(), ts("2026-08-27T05:00:00Z"));
    }

    // The DTSTART has TZID=America/New_York and the EXDATE the same instant
    // in Z form: only keying in UTC makes them match.
    #[test]
    fn honors_exdate_across_tzid() {
        let evs = parse_utc("tzid.ics", 7, "");
        let got: Vec<Timestamp> = evs
            .iter()
            .filter(|e| e.title == "TZID Daily Sync")
            .map(|e| e.start.timestamp())
            .collect();
        assert_eq!(got.len(), 4, "want 5 daily - 1 excluded: {got:?}");
        assert!(!got.contains(&ts("2026-08-27T13:00:00Z")));
    }

    #[test]
    fn unescapes_text() {
        let evs = parse_utc("basic.ics", 7, "");
        let e = find(&evs, "Retro, Planning, and Review");
        assert_eq!(e.location, "Building A\nRoom 200");
    }

    #[test]
    fn unescape_does_not_turn_an_escaped_backslash_into_a_newline() {
        assert_eq!(unescape(r"C:\\new"), r"C:\new");
        assert_eq!(unescape(r"a\nb\,c\;d"), "a\nb,c;d");
    }

    fn calendar(body: &str) -> Vec<u8> {
        format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{body}END:VCALENDAR\r\n").into_bytes()
    }

    fn cancelled_sync(partstat: &str) -> Vec<u8> {
        calendar(&format!(
            "BEGIN:VEVENT\r\nUID:u1\r\nSUMMARY:Sync\r\nSTATUS:CANCELLED\r\n\
             DTSTART:20260914T150000Z\r\nDTEND:20260914T153000Z\r\n\
             ATTENDEE;PARTSTAT={partstat}:mailto:me@example.com\r\nEND:VEVENT\r\n"
        ))
    }

    // STATUS:CANCELLED is kept, marked, only when the owner had accepted it.
    #[test]
    fn cancelled_kept_only_when_accepted() {
        let now = ts("2026-09-14T08:00:00Z");
        let got = parse(
            &cancelled_sync("ACCEPTED"),
            "Cal",
            "#fff",
            now,
            7,
            "me@example.com",
            &TimeZone::UTC,
        );
        assert_eq!(got.len(), 1);
        assert!(got[0].cancelled && !got[0].is_active());
        let got = parse(
            &cancelled_sync("NEEDS-ACTION"),
            "Cal",
            "#fff",
            now,
            7,
            "me@example.com",
            &TimeZone::UTC,
        );
        assert!(got.is_empty());
    }

    // A VALARM inside a VEVENT has its own DESCRIPTION; the Go parser let it
    // replace the event's description.
    #[test]
    fn valarm_properties_do_not_leak_into_the_event() {
        let body = calendar(
            "BEGIN:VEVENT\r\nUID:a1\r\nSUMMARY:Review\r\nDESCRIPTION:Agenda\r\n\
             DTSTART:20260826T140000Z\r\nDTEND:20260826T150000Z\r\n\
             BEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:This is an event reminder\r\n\
             TRIGGER:-P0DT0H10M0S\r\nEND:VALARM\r\nEND:VEVENT\r\n",
        );
        let evs = parse(&body, "Cal", "#fff", reference(), 7, "", &TimeZone::UTC);
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].description, "Agenda");
    }

    #[test]
    fn quoted_parameters_are_read() {
        let body = calendar(
            "BEGIN:VEVENT\r\nUID:q1\r\nSUMMARY:Quoted\r\n\
             DTSTART;TZID=\"America/New_York\":20260826T090000\r\n\
             ATTENDEE;CN=\"Doe; Jane: Chair\";PARTSTAT=TENTATIVE:mailto:Me@Example.com\r\n\
             END:VEVENT\r\n",
        );
        let evs = parse(
            &body,
            "Cal",
            "#fff",
            reference(),
            7,
            "me@example.com",
            &TimeZone::UTC,
        );
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].start.timestamp(), ts("2026-08-26T13:00:00Z"));
        assert_eq!(evs[0].status, Rsvp::Tentative);
    }

    // A cancelled override of one occurrence removes that occurrence.
    #[test]
    fn cancelled_override_removes_the_occurrence() {
        let body = calendar(
            "BEGIN:VEVENT\r\nUID:s1\r\nSUMMARY:Daily\r\nDTSTART:20260824T090000Z\r\n\
             RRULE:FREQ=DAILY;COUNT=3\r\nEND:VEVENT\r\n\
             BEGIN:VEVENT\r\nUID:s1\r\nSUMMARY:Daily\r\nSTATUS:CANCELLED\r\n\
             RECURRENCE-ID:20260825T090000Z\r\nDTSTART:20260825T090000Z\r\nEND:VEVENT\r\n",
        );
        let evs = parse(&body, "Cal", "#fff", reference(), 7, "", &TimeZone::UTC);
        let starts: Vec<Timestamp> = evs.iter().map(|e| e.start.timestamp()).collect();
        assert_eq!(
            starts,
            [ts("2026-08-24T09:00:00Z"), ts("2026-08-26T09:00:00Z")]
        );
    }

    #[test]
    fn all_day_recurrence_with_date_exdate() {
        let body = calendar(
            "BEGIN:VEVENT\r\nUID:d1\r\nSUMMARY:Trip\r\nDTSTART;VALUE=DATE:20260824\r\n\
             DTEND;VALUE=DATE:20260825\r\nRRULE:FREQ=DAILY;COUNT=3\r\n\
             EXDATE;VALUE=DATE:20260825\r\nEND:VEVENT\r\n",
        );
        let chicago = TimeZone::get("America/Chicago").unwrap();
        let evs = parse(&body, "Cal", "#fff", reference(), 7, "", &chicago);
        let days: Vec<String> = evs
            .iter()
            .map(|e| e.start.strftime("%F %H:%M").to_string())
            .collect();
        assert_eq!(days, ["2026-08-24 00:00", "2026-08-26 00:00"]);
        assert!(evs.iter().all(|e| e.all_day));
    }

    // Parse keeps every finished occurrence in the past window (it sees one
    // feed); trim_past on the merged set then keeps only the last one.
    #[test]
    fn parse_keeps_the_morning_and_trim_keeps_the_last() {
        let now = ts("2026-09-01T16:42:00Z");
        let vevent = |title: &str, start: &str, end: &str| {
            format!(
                "BEGIN:VEVENT\r\nUID:{title}@t\r\nDTSTART:{start}\r\nDTEND:{end}\r\n\
                 SUMMARY:{title}\r\nEND:VEVENT\r\n"
            )
        };
        let body = calendar(
            &[
                vevent("morning", "20260901T084200Z", "20260901T094200Z"),
                vevent("midday", "20260901T114200Z", "20260901T124200Z"),
                vevent("office hours", "20260901T124200Z", "20260901T131200Z"),
                vevent("tomorrow", "20260902T084200Z", "20260902T094200Z"),
            ]
            .concat(),
        );
        let parsed = parse(&body, "Cal", "#4f9cff", now, 7, "", &TimeZone::UTC);
        assert_eq!(parsed.len(), 4, "parse must not trim");
        let kept = crate::trim_past(parsed, now, crate::KEEP_PAST);
        assert_eq!(titles(&kept), ["office hours", "tomorrow"]);
    }

    #[test]
    fn owner_from_google_url() {
        assert_eq!(
            owner_from_url(
                "https://calendar.google.com/calendar/ical/Me%40Example.com/private-abc/basic.ics"
            ),
            "me@example.com"
        );
        assert_eq!(owner_from_url("https://example.com/feed.ics"), "");
    }

    #[test]
    fn window_cutoff_is_calendar_days_in_the_zone() {
        let w = Window::new(ts("2026-08-24T08:00:00Z"), 7, &TimeZone::UTC);
        assert_eq!(w.start, ts("2026-08-23T08:00:00Z"));
        assert_eq!(w.cutoff, ts("2026-08-31T08:00:00Z"));
    }

    // An all-day length is a calendar day, also on a 25-hour DST day.
    #[test]
    fn length_days_end_is_a_calendar_day() {
        let start: Zoned = "2026-11-01T00:00:00-05:00[America/Chicago]"
            .parse()
            .unwrap();
        let end = Length::Days(1).end(&start).unwrap();
        assert_eq!(end, start.checked_add(1.day()).unwrap());
        assert_eq!(end.strftime("%F %H:%M").to_string(), "2026-11-02 00:00");
    }
}
