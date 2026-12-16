//! When to draw a frame and when to ring the chime.
//!
//! A frame takes seconds to draw, so the frame of a minute is started a head
//! start before the minute, drawn as that minute, and held until the minute
//! arrives. Starting on the boundary put each new minute on the panel a full
//! render late.

use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use upnext_calendar::Event;

/// The head start before any frame was timed.
pub const INITIAL_LEAD: Duration = Duration::from_secs(12);
/// Added to the last frame's time: renders vary by some hundred ms.
const LEAD_MARGIN: Duration = Duration::from_millis(1500);
/// Keeps a very slow frame from making the loop render without a pause.
pub const MAX_LEAD: Duration = Duration::from_secs(50);

/// The head start of the next frame, from the time the last one took.
pub fn lead_for(last_frame: Duration) -> Duration {
    (last_frame + LEAD_MARGIN).min(MAX_LEAD)
}

/// The minute boundary of the next scheduled frame, and how long to wait
/// before drawing it.
///
/// The boundary is always the next one after `now`; the wait is zero when
/// `now` is already in the head start. Then a render that a fetch started at
/// :55 and that ends after :00 makes the :00 frame a few seconds late, not
/// absent (the Go loop used to sleep to the minute after).
pub fn next_frame(now: Timestamp, lead: Duration) -> (Timestamp, Duration) {
    let next_minute = (now.as_second().div_euclid(60) + 1) * 60;
    let target = Timestamp::from_second(next_minute).expect("one minute after a valid timestamp");
    let wait = target
        .duration_since(now)
        .checked_sub(SignedDuration::try_from(lead).unwrap_or(SignedDuration::MAX))
        .unwrap_or(SignedDuration::ZERO);
    (target, Duration::try_from(wait).unwrap_or(Duration::ZERO))
}

/// Bounds the chime sleep, so an event that arrives in a fetch less than a
/// minute before its start still rings near its start.
const CHIME_POLL: Duration = Duration::from_secs(15);

/// How long the chime loop sleeps: to the earliest timed start that is
/// still ahead, and not more than [`CHIME_POLL`]. A timer can fire a little
/// before the wall clock reaches the start; the 10 ms floor turns that into
/// one more short sleep and not a spin.
pub fn chime_wait(events: &[Event], now: Timestamp) -> Duration {
    events
        .iter()
        .filter(|e| !e.all_day)
        .map(|e| e.start.timestamp().duration_since(now))
        .filter(|d| d.is_positive())
        .filter_map(|d| Duration::try_from(d).ok())
        .fold(CHIME_POLL, Duration::min)
        .max(Duration::from_millis(10))
}

#[cfg(test)]
mod tests {
    use super::*;
    use upnext_calendar::Rsvp;

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    #[test]
    fn next_frame_targets_the_next_boundary_less_the_lead() {
        let (target, wait) = next_frame(ts("2026-03-02T09:00:30Z"), Duration::from_secs(12));
        assert_eq!(target, ts("2026-03-02T09:01:00Z"));
        assert_eq!(wait, Duration::from_secs(18));
    }

    #[test]
    fn inside_the_lead_the_wait_is_zero_and_the_boundary_is_kept() {
        let (target, wait) = next_frame(ts("2026-03-02T09:00:55Z"), Duration::from_secs(12));
        assert_eq!(target, ts("2026-03-02T09:01:00Z"));
        assert_eq!(wait, Duration::ZERO);
    }

    #[test]
    fn on_a_boundary_the_target_is_the_next_minute() {
        let (target, _) = next_frame(ts("2026-03-02T09:01:00Z"), Duration::ZERO);
        assert_eq!(target, ts("2026-03-02T09:02:00Z"));
    }

    #[test]
    fn sub_second_parts_are_kept() {
        let (_, wait) = next_frame(ts("2026-03-02T09:00:30.25Z"), Duration::ZERO);
        assert_eq!(wait, Duration::from_millis(29_750));
    }

    #[test]
    fn lead_adds_a_margin_and_is_capped() {
        assert_eq!(
            lead_for(Duration::from_secs(4)),
            Duration::from_millis(5500)
        );
        assert_eq!(lead_for(Duration::from_secs(120)), MAX_LEAD);
    }

    fn ev(start: &str, all_day: bool) -> Event {
        let start: jiff::Zoned = start.parse().unwrap();
        Event {
            calendar: String::new(),
            color: String::new(),
            title: String::new(),
            uid: String::new(),
            location: String::new(),
            description: String::new(),
            end: start.clone(),
            start,
            all_day,
            status: Rsvp::None,
            cancelled: false,
        }
    }

    #[test]
    fn chime_wait_sleeps_to_the_next_timed_start() {
        let now = ts("2026-03-02T09:00:00Z");
        let evs = [
            ev("2026-03-02T08:00:00+00:00[UTC]", false),
            ev("2026-03-02T09:00:05+00:00[UTC]", true),
            ev("2026-03-02T09:00:07+00:00[UTC]", false),
        ];
        assert_eq!(chime_wait(&evs, now), Duration::from_secs(7));
    }

    #[test]
    fn chime_wait_is_bounded_and_floored() {
        let now = ts("2026-03-02T09:00:00Z");
        assert_eq!(chime_wait(&[], now), CHIME_POLL);
        let soon = [ev("2026-03-02T09:00:00.001+00:00[UTC]", false)];
        assert_eq!(chime_wait(&soon, now), Duration::from_millis(10));
    }
}
