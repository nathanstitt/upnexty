//! Calendar events: the type the rest of the dashboard reads, and the
//! fetchers that make them from an iCal feed or the Google Calendar API.

mod error;
mod fetch;
mod google;
mod ical;
mod recur;
mod trim;

pub use error::Error;
pub use fetch::{Fetcher, MAX_FEED_BYTES};
pub use google::{GOOGLE_API_BASE, GoogleCalendar, TokenSource};
pub use ical::parse;
pub use trim::{KEEP_PAST, trim_past};

use jiff::Zoned;

/// The owner's RSVP to an event.
///
/// From the iCal `ATTENDEE;PARTSTAT` or Google's `attendees[].responseStatus`
/// of the owner. [`Rsvp::None`] when the owner is not an attendee, for example
/// on an event that they organize or on a personal calendar.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Rsvp {
    #[default]
    None,
    Accepted,
    NeedsAction,
    Tentative,
    Declined,
}

/// One occurrence of a calendar event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub calendar: String,
    pub color: String,
    pub title: String,
    /// The iCal UID. All occurrences of a recurring series have the same
    /// UID: [`Event::key`] identifies one occurrence.
    pub uid: String,
    pub location: String,
    pub description: String,
    pub start: Zoned,
    pub end: Zoned,
    /// An all-day event starts and ends at midnight in the panel's zone.
    pub all_day: bool,
    pub status: Rsvp,
    /// The organizer cancelled this occurrence after the owner accepted it.
    /// It is kept so that the panel can show it struck through; see
    /// [`keep_cancelled`].
    pub cancelled: bool,
}

/// Whether a cancelled occurrence stays on the panel: only when the owner
/// had accepted it. Then the cancellation is news, as the time is now free.
pub fn keep_cancelled(status: Rsvp) -> bool {
    status == Rsvp::Accepted
}

impl Event {
    /// Whether the event still takes place. Everything that reads the
    /// calendar as a schedule (the NOW/NEXT headline, free time, the chime)
    /// uses only active events.
    pub fn is_active(&self) -> bool {
        !self.cancelled
    }

    /// A stable identity for one occurrence, used to keep a mute across
    /// fetches and reboots.
    ///
    /// The UID alone would mute a whole series, so the start is part of the
    /// key, in UTC so that a change of the configured zone does not change
    /// it. A feed with no UIDs falls back to the title. The format is the
    /// Go one (`<uid>@<RFC 3339 UTC>`), so mutes written by the Go binary
    /// still match.
    pub fn key(&self) -> String {
        let ts = self.start.timestamp().strftime("%Y-%m-%dT%H:%M:%SZ");
        if self.uid.is_empty() {
            format!("title:{}@{ts}", self.title)
        } else {
            format!("{}@{ts}", self.uid)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(uid: &str, start: &str) -> Event {
        let start: Zoned = start.parse().unwrap();
        Event {
            calendar: String::new(),
            color: String::new(),
            title: "Standup".into(),
            uid: uid.into(),
            location: String::new(),
            description: String::new(),
            end: start.clone(),
            start,
            all_day: false,
            status: Rsvp::None,
            cancelled: false,
        }
    }

    #[test]
    fn key_is_the_go_format_in_utc() {
        let e = event("abc", "2026-03-02T09:30:00-06:00[America/Chicago]");
        assert_eq!(e.key(), "abc@2026-03-02T15:30:00Z");
        let e = event("", "2026-03-02T15:30:00+00:00[UTC]");
        assert_eq!(e.key(), "title:Standup@2026-03-02T15:30:00Z");
    }

    #[test]
    fn key_does_not_depend_on_the_zone() {
        let a = event("x", "2026-03-02T09:30:00-06:00[America/Chicago]");
        let b = event("x", "2026-03-02T16:30:00+01:00[Europe/Paris]");
        assert_eq!(a.key(), b.key());
    }
}
