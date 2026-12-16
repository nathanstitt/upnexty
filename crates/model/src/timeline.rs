//! A linear time axis. The weather chart uses it; the agenda does not (its
//! cards are fixed-width and time-ordered, see [`crate::agenda`]).

use jiff::{SignedDuration, Timestamp, Zoned};
use upnext_calendar::Event;

/// The visible time span mapped onto a pixel width.
#[derive(Debug, Clone, PartialEq)]
pub struct Window {
    pub start: Zoned,
    pub end: Zoned,
    pub width_px: f64,
}

impl Window {
    /// The horizontal pixel offset of `t`. The mapping is strictly linear, so
    /// equal durations always have equal widths. A degenerate window
    /// (`end <= start`) maps every time to 0.
    pub fn x(&self, t: Timestamp) -> f64 {
        let span = self.end.duration_since(&self.start).as_secs_f64();
        if span <= 0.0 {
            return 0.0;
        }
        self.width_px * (t.duration_since(self.start.timestamp()).as_secs_f64() / span)
    }
}

/// How [`compute_window`] chooses the visible span.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowOpts {
    /// Aim to show this many upcoming events. 0 behaves like 1.
    pub fit_events: usize,
    /// Keep this much elapsed time visible.
    pub past_context: SignedDuration,
    /// Never zoom in tighter than this.
    pub min_span: SignedDuration,
    /// Never zoom out wider than this. Zero means no limit.
    pub max_span: SignedDuration,
}

/// The weather chart's time axis.
pub const DEFAULT_WINDOW: WindowOpts = WindowOpts {
    fit_events: 4,
    past_context: SignedDuration::from_mins(20),
    min_span: SignedDuration::from_hours(4),
    max_span: SignedDuration::from_hours(12),
};

/// Picks a span that fits the next `fit_events` events within
/// `[min_span, max_span]`.
///
/// Precedence: `max_span` is a hard outer bound (it wins over `min_span` when
/// smaller), `fit_events` is best effort inside it, and `min_span` is a floor.
/// `events` must be sorted by start; feeds merged from several calendars must
/// be sorted again first.
pub fn compute_window(events: &[Event], now: &Zoned, width_px: f64, opts: &WindowOpts) -> Window {
    let start = now.saturating_sub(opts.past_context);
    let mut end = start.saturating_add(opts.min_span);

    let mut seen = 0;
    for e in events {
        if e.all_day || e.end <= *now {
            continue;
        }
        seen += 1;
        if e.end > end {
            end = e.end.clone();
        }
        if seen >= opts.fit_events {
            break;
        }
    }

    // Unconditional: the clamp must hold whether or not any event counted.
    if opts.max_span > SignedDuration::ZERO {
        let max_end = start.saturating_add(opts.max_span);
        if end > max_end {
            end = max_end;
        }
    }
    let end = end.with_time_zone(now.time_zone().clone());
    Window {
        start,
        end,
        width_px,
    }
}

/// One event positioned on the axis.
#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    pub event: Event,
    pub x: f64,
    pub w: f64,
}

/// Positions the timed events that overlap the window. Widths are duration
/// proportional, except that `min_width_px` keeps a very short event visible.
pub fn blocks(events: &[Event], w: &Window, min_width_px: f64) -> Vec<Block> {
    events
        .iter()
        .filter(|e| !e.all_day && e.end > w.start && e.start < w.end)
        .map(|e| {
            let mut x = w.x(e.start.timestamp());
            let mut width = w.x(e.end.timestamp()) - x;
            if x < 0.0 {
                // In progress: clamp the left edge, keep the visible remainder.
                width += x;
                x = 0.0;
            }
            Block {
                event: e.clone(),
                x,
                w: width.max(min_width_px),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{ev, mins, utc};

    fn base() -> Zoned {
        utc(2026, 8, 25, 9, 0)
    }

    /// An event `start_min` after base, `dur_min` long.
    fn tev(title: &str, start_min: i64, dur_min: i64) -> Event {
        let s = mins(&base(), start_min);
        let e = mins(&s, dur_min);
        ev(title, s, e)
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() <= 0.001
    }

    fn window(span_min: i64, width: f64) -> Window {
        Window {
            start: base(),
            end: mins(&base(), span_min),
            width_px: width,
        }
    }

    fn at(m: i64) -> Timestamp {
        mins(&base(), m).timestamp()
    }

    fn opts(fit: usize, past: i64, min_h: i64, max_h: i64) -> WindowOpts {
        WindowOpts {
            fit_events: fit,
            past_context: SignedDuration::from_mins(past),
            min_span: SignedDuration::from_hours(min_h),
            max_span: SignedDuration::from_hours(max_h),
        }
    }

    fn span(w: &Window) -> SignedDuration {
        w.end.duration_since(&w.start)
    }

    #[test]
    fn x_is_linear() {
        let w = window(240, 1000.0);
        assert!(close(w.x(at(0)), 0.0));
        assert!(close(w.x(at(240)), 1000.0));
        assert!(close(w.x(at(120)), 500.0));
        let d1 = w.x(at(30)) - w.x(at(0));
        let d2 = w.x(at(210)) - w.x(at(180));
        assert!(close(d1, d2), "axis not linear: {d1} vs {d2}");
    }

    #[test]
    fn fits_requested_events() {
        let evs = [
            tev("a", 30, 30),
            tev("b", 120, 60),
            tev("c", 300, 30),
            tev("d", 600, 30),
        ];
        let w = compute_window(&evs, &base(), 1540.0, &opts(3, 30, 2, 12));
        assert_eq!(w.start, mins(&base(), -30));
        assert!(w.end >= mins(&base(), 330), "does not cover the 3rd event");
    }

    #[test]
    fn clamps_to_min_span() {
        let w = compute_window(&[tev("soon", 10, 10)], &base(), 1540.0, &opts(3, 15, 3, 12));
        assert!(span(&w) >= SignedDuration::from_hours(3));
    }

    #[test]
    fn clamps_to_max_span() {
        let w = compute_window(
            &[tev("far", 60 * 40, 30)],
            &base(),
            1540.0,
            &opts(3, 15, 2, 12),
        );
        assert!(span(&w) <= SignedDuration::from_hours(12));
    }

    #[test]
    fn handles_no_events() {
        let w = compute_window(&[], &base(), 1540.0, &opts(3, 15, 4, 12));
        assert!(span(&w) >= SignedDuration::from_hours(4));
        assert_eq!(w.width_px, 1540.0);
    }

    #[test]
    fn blocks_are_duration_proportional() {
        let w = window(240, 1000.0);
        let bs = blocks(&[tev("hour", 0, 60), tev("two", 120, 120)], &w, 4.0);
        assert_eq!(bs.len(), 2);
        assert!(close(bs[1].w, bs[0].w * 2.0));
        assert!(close(bs[0].x, 0.0));
    }

    #[test]
    fn blocks_apply_visibility_floor() {
        let w = window(720, 1000.0);
        let bs = blocks(&[tev("tiny", 60, 5)], &w, 4.0);
        assert_eq!(bs.len(), 1);
        assert!(bs[0].w >= 4.0);
    }

    #[test]
    fn blocks_exclude_events_outside_window() {
        let w = window(120, 1000.0);
        let evs = [
            tev("before", -120, 30),
            tev("inside", 30, 30),
            tev("after", 300, 30),
        ];
        let titles: Vec<_> = blocks(&evs, &w, 4.0)
            .into_iter()
            .map(|b| b.event.title)
            .collect();
        assert_eq!(titles, ["inside"]);
    }

    #[test]
    fn blocks_include_straddling_event() {
        let w = window(120, 1000.0);
        let bs = blocks(&[tev("running", -30, 90)], &w, 4.0);
        assert_eq!(bs.len(), 1);
        assert!(bs[0].x >= 0.0);
    }

    /// max_span is a hard bound, and blocks drop what it cuts off.
    #[test]
    fn max_span_drops_events_beyond_bound() {
        let evs = [tev("e1", 30, 30), tev("e2", 120, 60), tev("e3", 300, 30)];
        let w = compute_window(&evs, &base(), 1540.0, &opts(3, 30, 2, 4));
        assert!(span(&w) <= SignedDuration::from_hours(4));
        let titles: Vec<_> = blocks(&evs, &w, 4.0)
            .into_iter()
            .map(|b| b.event.title)
            .collect();
        assert_eq!(titles, ["e1", "e2"]);
    }

    #[test]
    fn max_span_wins_over_min_span() {
        let w = compute_window(&[tev("e1", 10, 10)], &base(), 1540.0, &opts(1, 15, 6, 2));
        assert_eq!(span(&w), SignedDuration::from_hours(2));
    }

    #[test]
    fn degenerate_window_maps_to_zero() {
        let w = window(0, 1000.0);
        assert_eq!(w.x(at(0)), 0.0);
        assert_eq!(w.x(at(60)), 0.0);
    }

    #[test]
    fn zero_fit_events_shows_one_event() {
        let evs = [tev("e1", 30, 30), tev("e2", 120, 60)];
        let w = compute_window(&evs, &base(), 1540.0, &opts(0, 15, 1, 12));
        assert!(w.end >= mins(&base(), 60));
    }

    /// The max_span clamp holds when no event enters the loop: none at all,
    /// only all-day ones, or only finished ones.
    #[test]
    fn max_span_holds_when_no_event_counts() {
        let o = opts(3, 15, 6, 2);
        let mut all_day = tev("allday", 0, 24 * 60);
        all_day.all_day = true;
        let cases: [Vec<Event>; 3] = [
            vec![],
            vec![all_day],
            vec![tev("past1", -60, 30), tev("past2", -120, 30)],
        ];
        for evs in cases {
            let w = compute_window(&evs, &base(), 1540.0, &o);
            assert!(span(&w) <= SignedDuration::from_hours(2), "{evs:?}");
        }
    }
}
