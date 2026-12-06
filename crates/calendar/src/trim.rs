//! Trimming of finished events from the merged agenda.

use jiff::Timestamp;

use crate::Event;

/// How many finished slots survive [`trim_past`].
///
/// One: the panel shows the last thing that happened for context, and
/// nothing older. A slot can be several cards: when the last thing was two
/// overlapping meetings, showing one of them misstates it.
pub const KEEP_PAST: usize = 1;

/// Removes all but the last `keep` finished *slots*, and keeps the order.
/// Events that are still running or still to come are never removed.
///
/// A slot and not an event: overlapping events share one card, and counting
/// events cut a conflict in half ("Product-leads" and "JP office hours" both
/// at 11:00 became one ordinary card). Overlap is chained transitively, the
/// same rule as the agenda grouping, so both agree on what a slot is.
///
/// Call it on the merged set across all feeds, sorted by start: per feed it
/// keeps one past slot for each calendar.
pub fn trim_past(mut events: Vec<Event>, now: Timestamp, keep: usize) -> Vec<Event> {
    // A slot ends when an event starts at or after the running maximum end,
    // so an event nested in a longer one does not start a new slot.
    let mut slot_starts = Vec::new();
    let mut slot_end = Timestamp::MIN;
    for (i, e) in events.iter().enumerate() {
        let (start, end) = (e.start.timestamp(), e.end.timestamp());
        if end > now {
            continue;
        }
        if slot_starts.is_empty() || start >= slot_end {
            slot_starts.push(i);
            slot_end = end;
        } else if end > slot_end {
            slot_end = end;
        }
    }
    if slot_starts.len() <= keep {
        return events;
    }
    // Everything before the first kept slot goes. With keep == 0 that is
    // every past event.
    let cut = if keep == 0 {
        events.len()
    } else {
        slot_starts[slot_starts.len() - keep]
    };
    let mut i = 0;
    events.retain(|e| {
        let kept = i >= cut || e.end.timestamp() > now;
        i += 1;
        kept
    });
    events
}

#[cfg(test)]
mod tests {
    use jiff::{SignedDuration, tz::TimeZone};

    use super::*;
    use crate::Rsvp;

    fn now() -> Timestamp {
        "2026-09-02T14:34:00Z".parse().unwrap()
    }

    fn ev(title: &str, start_min: i64, end_min: i64) -> Event {
        let at = |m: i64| {
            now()
                .checked_add(SignedDuration::from_mins(m))
                .unwrap()
                .to_zoned(TimeZone::UTC)
        };
        Event {
            calendar: String::new(),
            color: String::new(),
            title: title.into(),
            uid: String::new(),
            location: String::new(),
            description: String::new(),
            start: at(start_min),
            end: at(end_min),
            all_day: false,
            status: Rsvp::None,
            cancelled: false,
        }
    }

    fn titles(evs: &[Event]) -> Vec<&str> {
        evs.iter().map(|e| e.title.as_str()).collect()
    }

    // Applied to a merged set, the trim keeps one past event overall, not
    // one per calendar.
    #[test]
    fn keeps_one_past_event_across_merged_feeds() {
        let merged = vec![
            ev("work-am", -360, -300),
            ev("personal-pm", -240, -180),
            ev("tomorrow", 960, 1020),
        ];
        let got = trim_past(merged, now(), KEEP_PAST);
        assert_eq!(titles(&got), ["personal-pm", "tomorrow"]);
    }

    // A finished conflict survives the trim whole.
    #[test]
    fn keeps_a_whole_past_conflict() {
        let merged = vec![
            ev("standup", -360, -330),
            ev("product-leads", -180, -120),
            ev("jp-office-hours", -180, -150),
            ev("upcoming", 60, 120),
        ];
        let got = trim_past(merged, now(), KEEP_PAST);
        assert_eq!(
            titles(&got),
            ["product-leads", "jp-office-hours", "upcoming"]
        );
    }

    // The slot end is the maximum end, so a nested event stays in its slot.
    #[test]
    fn nested_past_event_stays_in_its_slot() {
        let merged = vec![
            ev("older", -480, -420),
            ev("block", -240, -120),
            ev("nested", -180, -150),
            ev("upcoming", 60, 120),
        ];
        let got = trim_past(merged, now(), KEEP_PAST);
        assert_eq!(titles(&got), ["block", "nested", "upcoming"]);
    }

    #[test]
    fn keeps_one_when_nothing_overlaps() {
        let merged = vec![
            ev("first", -360, -300),
            ev("second", -240, -180),
            ev("third", -120, -60),
            ev("upcoming", 60, 120),
        ];
        let got = trim_past(merged, now(), KEEP_PAST);
        assert_eq!(titles(&got), ["third", "upcoming"]);
    }

    // The Go version indexed out of range with keep == 0.
    #[test]
    fn keep_zero_removes_every_past_event() {
        let merged = vec![
            ev("first", -360, -300),
            ev("running", -30, 30),
            ev("upcoming", 60, 120),
        ];
        let got = trim_past(merged, now(), 0);
        assert_eq!(titles(&got), ["running", "upcoming"]);
    }
}
