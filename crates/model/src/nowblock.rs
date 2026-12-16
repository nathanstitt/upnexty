//! The left panel's headline: NOW, FREE FOR, STARTS IN, or done for the day.

use std::fmt;

use jiff::{SignedDuration, Zoned};
use upnext_calendar::Event;

use crate::agenda::IMMINENT_MINUTES;
use crate::format::{format_clock, long_duration, same_day, short_duration};

/// What the left panel leads with, and the data that headline needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NowMode {
    /// In a timed event: "NOW" and its title.
    InEvent {
        title: String,
        /// The event's calendar colour, a bar beside the title.
        accent: String,
        /// "ends in 25m".
        ends_in: String,
    },
    /// Between events with something later today: "FREE FOR" and a duration.
    Free { duration: String },
    /// The next event starts within [`IMMINENT_MINUTES`]: a countdown, with
    /// the event named beneath it.
    Imminent {
        duration: String,
        title: String,
        accent: String,
    },
    /// Nothing left today. The quote is filled in by the caller once one is
    /// fetched; without one the block shows the mark alone.
    Done { quote: Option<Quote> },
}

/// A quote shown with the end-of-day mark.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Quote {
    pub text: String,
    pub author: String,
}

/// The label of the preview line under the headline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NextLead {
    Next,
    Then,
    Tomorrow,
}

impl NextLead {
    pub fn as_str(self) -> &'static str {
        match self {
            NextLead::Next => "NEXT",
            NextLead::Then => "THEN",
            NextLead::Tomorrow => "TOMORROW",
        }
    }
}

impl fmt::Display for NextLead {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The "NEXT ... at 11:27 AM" preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NextPreview {
    pub lead: NextLead,
    pub title: String,
    /// "at 11:27 AM".
    pub at: String,
}

/// The left panel's content, resolved from the clock so that the template
/// does no time arithmetic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NowBlock {
    pub mode: NowMode,
    /// The preview line, when there is something to preview.
    pub next: Option<NextPreview>,
}

const DONE_TEXT: &str = "Done for the day";

impl NowBlock {
    /// Whether the day's events are finished: the template swaps the headline
    /// for the end-of-day mark and its quote.
    pub fn is_done(&self) -> bool {
        matches!(self.mode, NowMode::Done { .. })
    }

    /// The small uppercase label: "NOW", "FREE FOR", "STARTS IN", or "".
    pub fn lead(&self) -> &'static str {
        match self.mode {
            NowMode::InEvent { .. } => "NOW",
            NowMode::Free { .. } => "FREE FOR",
            NowMode::Imminent { .. } => "STARTS IN",
            NowMode::Done { .. } => "",
        }
    }

    /// The headline: a duration for Free and Imminent, the event title when in
    /// an event, the end-of-day mark when done.
    pub fn big(&self) -> &str {
        match &self.mode {
            NowMode::InEvent { title, .. } => title,
            NowMode::Free { duration } | NowMode::Imminent { duration, .. } => duration,
            NowMode::Done { .. } => DONE_TEXT,
        }
    }

    /// Whether [`big`](Self::big) is the large duration numeral rather than a
    /// title.
    pub fn big_is_duration(&self) -> bool {
        matches!(self.mode, NowMode::Free { .. } | NowMode::Imminent { .. })
    }

    /// Whether the duration numeral is amber (time until something starts)
    /// instead of green (time free). Both are durations, so the colour is what
    /// separates "you have 22 minutes" from "it starts in 4".
    pub fn big_urgent(&self) -> bool {
        matches!(self.mode, NowMode::Imminent { .. })
    }

    /// The line under the headline: "ends in 25m", or the imminent event's
    /// title. Empty otherwise.
    pub fn sub(&self) -> &str {
        match &self.mode {
            NowMode::InEvent { ends_in, .. } => ends_in,
            NowMode::Imminent { title, .. } => title,
            NowMode::Free { .. } | NowMode::Done { .. } => "",
        }
    }

    /// The current or next event's calendar colour. Empty when there is none.
    pub fn accent(&self) -> &str {
        match &self.mode {
            NowMode::InEvent { accent, .. } | NowMode::Imminent { accent, .. } => accent,
            NowMode::Free { .. } | NowMode::Done { .. } => "",
        }
    }

    /// The end-of-day quote, when done and one has been fetched.
    pub fn quote(&self) -> Option<&Quote> {
        match &self.mode {
            NowMode::Done { quote } => quote.as_ref(),
            _ => None,
        }
    }

    /// Attaches the end-of-day quote. Returns false, and does nothing, unless
    /// the block is in [`NowMode::Done`].
    pub fn set_quote(&mut self, q: Quote) -> bool {
        match &mut self.mode {
            NowMode::Done { quote } => {
                *quote = Some(q);
                true
            }
            _ => false,
        }
    }
}

fn preview(lead: NextLead, e: &Event, clock24: bool) -> NextPreview {
    NextPreview {
        lead,
        title: e.title.clone(),
        at: format!("at {}", format_clock(&e.start, clock24)),
    }
}

/// Resolves the left panel's headline.
///
/// `events` must be timed and sorted by start. Free time is claimed only when
/// the next event is later the same day: after the last meeting "free for 14h"
/// is true but useless, so that case is [`NowMode::Done`].
pub fn build_now_block(events: &[Event], now: &Zoned, clock24: bool) -> NowBlock {
    let (current, next, after_next) = find_current_and_next(events, now);

    if let Some(cur) = current {
        return NowBlock {
            mode: NowMode::InEvent {
                title: cur.title.clone(),
                accent: cur.color.clone(),
                ends_in: format!("ends in {}", short_duration(cur.end.duration_since(now))),
            },
            next: next.map(|n| preview(NextLead::Next, n, clock24)),
        };
    }

    if let Some(next) = next.filter(|n| same_day(&n.start, now)) {
        let until = next.start.duration_since(now);
        if until >= SignedDuration::from_mins(IMMINENT_MINUTES) {
            return NowBlock {
                mode: NowMode::Free {
                    duration: long_duration(until),
                },
                next: Some(preview(NextLead::Next, next, clock24)),
            };
        }
        // Imminent: the countdown is the headline and the title the detail.
        // The panel answers "can I start something now", and this keeps the
        // same shape as Free, so the two common states do not swap which line
        // is large.
        return NowBlock {
            mode: NowMode::Imminent {
                duration: long_duration(until),
                title: next.title.clone(),
                accent: next.color.clone(),
            },
            next: after_next.map(|a| preview(NextLead::Then, a, clock24)),
        };
    }

    // Done; preview tomorrow when there is something on it.
    NowBlock {
        mode: NowMode::Done { quote: None },
        next: events
            .iter()
            .find(|e| e.start > *now)
            .map(|e| preview(NextLead::Tomorrow, e, clock24)),
    }
}

/// The in-progress event and the next two upcoming ones. `events` must be
/// sorted by start.
fn find_current_and_next<'a>(
    events: &'a [Event],
    now: &Zoned,
) -> (Option<&'a Event>, Option<&'a Event>, Option<&'a Event>) {
    let current = events
        .iter()
        .find(|e| !e.all_day && e.start <= *now && e.end > *now);
    let mut upcoming = events.iter().filter(|e| !e.all_day && e.start > *now);
    (current, upcoming.next(), upcoming.next())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{ev, mins, utc};

    fn colored(title: &str, color: &str, start: Zoned, end: Zoned) -> Event {
        let mut e = ev(title, start, end);
        e.color = color.to_owned();
        e
    }

    /// An imminent event leads with the countdown, not the title, and in
    /// amber.
    #[test]
    fn imminent_leads_with_the_countdown() {
        let now = utc(2026, 8, 25, 14, 0);
        let evs = [colored(
            "Design Review",
            "#ff7a59",
            mins(&now, 4),
            mins(&now, 34),
        )];
        let nb = build_now_block(&evs, &now, false);
        assert!(matches!(nb.mode, NowMode::Imminent { .. }), "{nb:?}");
        assert!(nb.big_is_duration());
        assert!(nb.big_urgent());
        assert_eq!(nb.big(), "4 min");
        assert_eq!(nb.sub(), "Design Review");
        assert_eq!(nb.accent(), "#ff7a59");
        assert_eq!(nb.lead(), "STARTS IN");
    }

    /// Free time and an imminent start share a shape and differ by colour.
    #[test]
    fn free_and_imminent_share_the_headline_shape() {
        let now = utc(2026, 8, 25, 14, 0);
        let free = build_now_block(&[ev("Later", mins(&now, 40), mins(&now, 70))], &now, false);
        let soon = build_now_block(&[ev("Soon", mins(&now, 4), mins(&now, 34))], &now, false);
        assert!(free.big_is_duration() && soon.big_is_duration());
        assert!(!free.big_urgent());
        assert!(soon.big_urgent());
    }

    #[test]
    fn in_event_names_the_next() {
        let now = utc(2026, 8, 25, 14, 0);
        let evs = [
            colored("Standup", "#4f9cff", mins(&now, -5), mins(&now, 25)),
            ev("Review", mins(&now, 60), mins(&now, 90)),
        ];
        let nb = build_now_block(&evs, &now, false);
        assert_eq!(nb.lead(), "NOW");
        assert_eq!(nb.big(), "Standup");
        assert_eq!(nb.sub(), "ends in 25m");
        assert_eq!(nb.accent(), "#4f9cff");
        let next = nb.next.expect("a preview");
        assert_eq!(next.lead.to_string(), "NEXT");
        assert_eq!(next.title, "Review");
        assert_eq!(next.at, "at 3:00 PM");
    }

    #[test]
    fn done_previews_tomorrow_and_takes_a_quote() {
        let now = utc(2026, 8, 25, 18, 0);
        let evs = [ev("Early", mins(&now, 15 * 60), mins(&now, 16 * 60))];
        let mut nb = build_now_block(&evs, &now, true);
        assert!(nb.is_done());
        assert_eq!(nb.big(), "Done for the day");
        assert_eq!(nb.lead(), "");
        let next = nb.next.clone().expect("tomorrow preview");
        assert_eq!(next.lead, NextLead::Tomorrow);
        assert_eq!(next.at, "at 09:00");
        assert!(nb.set_quote(Quote {
            text: "q".into(),
            author: "a".into()
        }));
        assert_eq!(nb.quote().map(|q| q.author.as_str()), Some("a"));

        let mut busy = build_now_block(&evs, &mins(&now, 15 * 60 + 5), true);
        assert!(!busy.set_quote(Quote {
            text: "q".into(),
            author: "a".into()
        }));
        assert!(busy.quote().is_none());
    }
}
