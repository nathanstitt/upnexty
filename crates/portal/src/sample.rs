//! A generated iCal feed for design work, served at `/sample.ical`, so the
//! panel has events on it without a real calendar account.

use std::fmt::Write as _;

use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};

/// One entry of the fixture, offset from the time it is generated.
///
/// Offsets, not dates: a fixture with fixed dates falls out of the render
/// window the day after it is written, which is how the two public horaro test
/// feeds (dated 2016 and 2025) render as an empty timeline.
pub(crate) struct SampleEvent {
    /// Minutes from now; negative is in the past.
    pub(crate) start_min: i64,
    pub(crate) dur_min: i64,
    pub(crate) summary: &'static str,
    pub(crate) all_day: bool,
}

const fn timed(start_min: i64, dur_min: i64, summary: &'static str) -> SampleEvent {
    SampleEvent {
        start_min,
        dur_min,
        summary,
        all_day: false,
    }
}

const fn all_day(summary: &'static str) -> SampleEvent {
    SampleEvent {
        start_min: 0,
        dur_min: 0,
        summary,
        all_day: true,
    }
}

/// The cases that stress the timeline.
///
/// The model's window starts 20 min before now and is at least 4 h wide; the
/// 4th upcoming event here ends well inside that, so the window is
/// now-20m .. now+3h40m. Everything must end by +220 min or it is dropped.
///
/// Nothing is in progress: the gap between the elapsed event and the next one
/// contains now, so the left panel reads FREE FOR (the next start is 12 min
/// out, past the 10-minute imminent threshold) and the NOW bar sits in a
/// free-time chip. About two minutes later the panel crosses into the amber
/// countdown by itself, so one fixture covers both branches.
///
/// What each entry is for: one just elapsed (inside the past context); one
/// just outside the imminent threshold; back-to-back and overlapping blocks
/// (label collisions, the stack); a very short block (the visibility floor);
/// a long title (wrapping); an all-day pill.
pub(crate) const SAMPLE_EVENTS: &[SampleEvent] = &[
    timed(-35, 25, "Standup"),      // ended 10m ago, inside the past context
    timed(12, 30, "Design Review"), // just past imminent -> FREE FOR
    timed(45, 30, "1:1 with Sam"),
    timed(85, 45, "Sprint Planning"),
    timed(95, 25, "Vendor Call"), // overlaps the above
    timed(140, 5, "Standup"),     // very short block
    timed(
        150,
        45,
        "Architecture Sync: Rendering Pipeline and Panel Timings",
    ),
    timed(200, 20, "Focus Block"), // ends at +220, the window edge
    all_day("Company Holiday"),
];

/// The same day, already finished, with one entry tomorrow for the TOMORROW
/// preview. Served from `/sample.ical?state=done`: it is the only way to see
/// the end-of-day panel without waiting for a real calendar to run out.
///
/// Tomorrow is +20h, not a fixed hour, so it is tomorrow at whatever time
/// the board is asked.
pub(crate) const DONE_EVENTS: &[SampleEvent] = &[
    timed(-480, 30, "Standup"),
    timed(-400, 60, "Design Review"),
    timed(-300, 30, "1:1 with Sam"),
    timed(-180, 45, "Sprint Planning"),
    timed(-90, 25, "Vendor Call"),
    timed(1200, 30, "Morning Standup"), // +20h: tomorrow
    all_day("Company Holiday"),
];

fn ical_time(t: Timestamp) -> String {
    t.strftime("%Y%m%dT%H%M%SZ").to_string()
}

fn ical_date(t: Timestamp) -> String {
    t.to_zoned(TimeZone::UTC).strftime("%Y%m%d").to_string()
}

/// Renders a fixture anchored at `now`. Written by hand: the shape is fixed
/// and the dashboard's own parser is the only reader.
pub(crate) fn sample_ical(now: Timestamp, events: &[SampleEvent]) -> String {
    let mut b = String::new();
    b.push_str("BEGIN:VCALENDAR\r\n");
    b.push_str("VERSION:2.0\r\n");
    b.push_str("PRODID:-//upnext//luckfox sample//EN\r\n");
    b.push_str("CALSCALE:GREGORIAN\r\n");
    b.push_str("X-WR-CALNAME:Sample\r\n");
    for (i, e) in events.iter().enumerate() {
        let w = &mut b;
        w.push_str("BEGIN:VEVENT\r\n");
        let _ = write!(w, "UID:upnext-sample-{i}@localhost\r\n");
        let _ = write!(w, "DTSTAMP:{}\r\n", ical_time(now));
        if e.all_day {
            // A DATE end is exclusive, so DTEND is the next day.
            let next = now + SignedDuration::from_hours(24);
            let _ = write!(w, "DTSTART;VALUE=DATE:{}\r\n", ical_date(now));
            let _ = write!(w, "DTEND;VALUE=DATE:{}\r\n", ical_date(next));
        } else {
            let start = now + SignedDuration::from_mins(e.start_min);
            let end = start + SignedDuration::from_mins(e.dur_min);
            let _ = write!(w, "DTSTART:{}\r\n", ical_time(start));
            let _ = write!(w, "DTEND:{}\r\n", ical_time(end));
        }
        let _ = write!(w, "SUMMARY:{}\r\n", e.summary);
        w.push_str("END:VEVENT\r\n");
    }
    b.push_str("END:VCALENDAR\r\n");
    b
}

#[cfg(test)]
mod tests {
    use super::*;
    use upnext_calendar::Event;
    use upnext_config::Config;
    use upnext_model::{CardKind, IMMINENT_MINUTES, NowMode, StackRow, ViewModel};

    /// An arbitrary, stable instant; the fixture is relative to it.
    fn fixed_now() -> Timestamp {
        "2026-08-28T10:30:00Z".parse().unwrap()
    }

    fn parse_sample() -> Vec<Event> {
        let body = sample_ical(fixed_now(), SAMPLE_EVENTS);
        upnext_calendar::parse(
            body.as_bytes(),
            "Sample",
            "#4f9cff",
            fixed_now(),
            7,
            "",
            &TimeZone::UTC,
        )
    }

    /// Runs the feed through the real pipeline: parsing alone does not prove
    /// the fixture reaches the panel.
    fn build_sample() -> ViewModel {
        let events = parse_sample();
        assert_eq!(events.len(), SAMPLE_EVENTS.len());
        let mut cfg = Config::default();
        cfg.location.timezone = "UTC".into();
        upnext_model::build(fixed_now(), &cfg, &events, None, Vec::new(), None)
    }

    #[test]
    fn fills_the_timeline() {
        let vm = build_sample();
        // Count events, not cards: Sprint Planning and Vendor Call overlap
        // and share one stacked slot.
        let mut events = 0;
        for c in &vm.agenda.cards {
            match &c.kind {
                CardKind::Stack(s) => {
                    events += s
                        .rows
                        .iter()
                        .map(|r| match r {
                            StackRow::Event(_) => 1,
                            StackRow::Overflow(v) => v.len(),
                        })
                        .sum::<usize>();
                }
                CardKind::Event(_) => events += 1,
                CardKind::Gap(_) | CardKind::DaySep(_) => {}
            }
        }
        assert_eq!(events, SAMPLE_EVENTS.len() - 1, "every timed event");
        assert!(!vm.all_day.is_empty(), "the all-day ribbon would be empty");
        assert!(vm.next_event.is_some(), "the NEXT panel would be blank");
    }

    #[test]
    fn blocks_have_width() {
        for c in &build_sample().agenda.cards {
            assert!(c.width_px > 0.0, "{:?} has width {}", c.kind, c.width_px);
        }
    }

    #[test]
    fn leaves_now_in_a_gap() {
        let now = fixed_now();
        let (mut past, mut upcoming) = (0, 0);
        for e in parse_sample().iter().filter(|e| !e.all_day) {
            let (s, end) = (e.start.timestamp(), e.end.timestamp());
            assert!(!(s <= now && end > now), "{:?} is in progress", e.title);
            if end <= now {
                past += 1;
            }
            if s > now {
                upcoming += 1;
            }
        }
        assert!(past >= 1, "no past context");
        assert!(upcoming >= 4, "upcoming = {upcoming}");
    }

    #[test]
    fn next_event_leaves_free_time() {
        let now = fixed_now();
        let next = parse_sample()
            .iter()
            .filter(|e| !e.all_day && e.start.timestamp() > now)
            .map(|e| e.start.timestamp().duration_since(now))
            .min()
            .expect("an upcoming event");
        assert!(
            next >= SignedDuration::from_mins(IMMINENT_MINUTES),
            "next event in {next:?}; the panel would count down, not read FREE FOR"
        );
    }

    /// The threshold and the offset are set apart; a change to either could
    /// put the panel back into a countdown.
    #[test]
    fn renders_free_for_headline() {
        let nb = build_sample().now_block;
        assert!(matches!(nb.mode, NowMode::Free { .. }), "{:?}", nb.mode);
        assert_eq!(nb.lead(), "FREE FOR");
        assert!(nb.big_is_duration());
        assert_eq!(
            nb.next.as_ref().map(|n| n.title.as_str()),
            Some("Design Review")
        );
    }

    #[test]
    fn fits_inside_the_render_window() {
        let limit = fixed_now() + SignedDuration::from_mins(220);
        for e in parse_sample().iter().filter(|e| !e.all_day) {
            assert!(e.end.timestamp() <= limit, "{:?} ends past +220m", e.title);
        }
    }

    #[test]
    fn done_fixture_is_all_past_but_tomorrow() {
        let now = fixed_now();
        let body = sample_ical(now, DONE_EVENTS);
        let events =
            upnext_calendar::parse(body.as_bytes(), "S", "#fff", now, 7, "", &TimeZone::UTC);
        let future: Vec<_> = events
            .iter()
            .filter(|e| !e.all_day && e.start.timestamp() > now)
            .map(|e| e.title.as_str())
            .collect();
        assert_eq!(future, ["Morning Standup"]);
    }
}
