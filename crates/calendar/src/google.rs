//! The Google Calendar API backend.
//!
//! Why it exists: the iCal export of the same calendars was 15.9 MB and 5,091
//! VEVENTs for 43 events in a 7-day window. Parsing it cost 241 MB of
//! allocation on a board with ~430 MB. `events.list` with a window returns the
//! occurrences directly in ~96 KB (measured 2026-09-14).
//!
//! `singleEvents=true` is the decisive parameter: the server expands the
//! recurrences, so no RRULE/EXDATE/RECURRENCE-ID code runs for these sources.

use std::io::Read;

use jiff::{Timestamp, Zoned, civil::Date, tz::TimeZone};
use serde::Deserialize;
use upnext_config::CalendarSource;

use crate::ical::Window;
use crate::{Error, Event, Rsvp, keep_cancelled};

/// The API root.
pub const GOOGLE_API_BASE: &str = "https://www.googleapis.com/calendar/v3";

/// The page size. The API caps it at 2500 (default 250); the maximum makes a
/// second page unlikely, and pagination handles the rest.
const MAX_RESULTS: u32 = 2500;

/// The bound on the paging loop, so a server that always returns a
/// `nextPageToken` cannot keep the fetch going.
pub(crate) const MAX_PAGES: usize = 20;

/// The cap on one page of JSON. A full week of the real calendars was 96 KB.
const MAX_BODY: u64 = 8 << 20;

/// The cap on an error envelope.
const MAX_ERROR_BODY: u64 = 64 << 10;

/// Hands out a bearer token for one Google account.
///
/// A trait so that this crate does not depend on the token store, and a test
/// can use a two-line fake.
pub trait TokenSource {
    /// The error is kept as the source of [`Error::Token`], so the caller can
    /// tell "reconnect the account" from a transient failure.
    type Error: std::error::Error + Send + Sync + 'static;

    fn access_token(&self, account: &str) -> Result<String, Self::Error>;
}

/// One entry in an account's calendar list: what the settings page offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoogleCalendar {
    pub id: String,
    pub name: String,
    /// Google's background colour for it, `#rrggbb`, or empty.
    pub color: String,
    pub primary: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ApiEvent {
    id: String,
    status: String,
    summary: String,
    location: String,
    description: String,
    start: ApiTime,
    end: ApiTime,
    attendees: Vec<ApiAttendee>,
}

/// Exactly one of `dateTime` (timed, RFC 3339 with an offset) or `date`
/// (all-day, `YYYY-MM-DD`).
#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct ApiTime {
    date_time: String,
    date: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct ApiAttendee {
    #[serde(rename = "self")]
    is_self: bool,
    response_status: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct EventsPage {
    items: Vec<ApiEvent>,
    next_page_token: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct CalendarListEntry {
    id: String,
    summary: String,
    summary_override: String,
    background_color: String,
    primary: bool,
    hidden: bool,
    deleted: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct CalendarListPage {
    items: Vec<CalendarListEntry>,
    next_page_token: String,
}

/// `{"error":{"message":"..."}}`
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ApiErrorEnvelope {
    error: ApiErrorBody,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ApiErrorBody {
    message: String,
}

pub(crate) fn token<T: TokenSource + ?Sized>(
    tokens: &T,
    account: &str,
    context: &str,
) -> Result<String, Error> {
    tokens.access_token(account).map_err(|e| Error::Token {
        context: context.to_owned(),
        source: Box::new(e),
    })
}

/// Sends one GET with the bearer token and decodes the JSON body.
fn get_json<T: serde::de::DeserializeOwned>(
    agent: &ureq::Agent,
    url: &str,
    token: &str,
    query: &[(&str, &str)],
    context: &str,
) -> Result<T, Error> {
    let mut req = agent
        .get(url)
        .set("Authorization", &format!("Bearer {token}"));
    for (k, v) in query {
        req = req.query(k, v);
    }
    let resp = match req.call() {
        Ok(resp) => resp,
        Err(ureq::Error::Status(code, resp)) => {
            // The message from the envelope, never the whole body: it can
            // carry request details, and this string reaches the settings
            // page.
            let fallback = format!("{code} {}", resp.status_text());
            let message = serde_json::from_reader::<_, ApiErrorEnvelope>(
                resp.into_reader().take(MAX_ERROR_BODY),
            )
            .map(|e| e.error.message)
            .ok()
            .filter(|m| !m.is_empty())
            .unwrap_or(fallback);
            return Err(Error::Api {
                context: context.to_owned(),
                message,
            });
        }
        Err(e) => {
            return Err(Error::Request {
                context: context.to_owned(),
                source: Box::new(e),
            });
        }
    };
    // From the stream, not buffered whole: avoiding a 16 MB buffer is why
    // this backend exists.
    serde_json::from_reader(resp.into_reader().take(MAX_BODY)).map_err(|source| Error::Decode {
        context: context.to_owned(),
        source,
    })
}

/// Reads one calendar through the API, in the same window as the iCal path,
/// so that a source that changes kind shows the same row.
pub(crate) fn fetch_events(
    agent: &ureq::Agent,
    base: &str,
    src: &CalendarSource,
    token: &str,
    window: Window,
    tz: &TimeZone,
) -> Result<Vec<Event>, Error> {
    let context = format!("calendar {:?}", src.name);
    let url = format!("{base}/calendars/{}/events", path_escape(&src.cal_id));
    let time_min = rfc3339_utc(window.start);
    let time_max = rfc3339_utc(window.cutoff);
    let max_results = MAX_RESULTS.to_string();
    let mut out = Vec::new();
    let mut page_token = String::new();
    for _ in 0..MAX_PAGES {
        let mut query = vec![
            ("timeMin", time_min.as_str()),
            ("timeMax", time_max.as_str()),
            // Expand recurrences on the server and return instances.
            ("singleEvents", "true"),
            // Needs singleEvents=true; the API rejects it otherwise.
            ("orderBy", "startTime"),
            // A cancelled occurrence of a series is returned only with this
            // (verified 2026-11-30); an accepted one is shown struck through.
            ("showDeleted", "true"),
            ("maxResults", max_results.as_str()),
        ];
        if !page_token.is_empty() {
            query.push(("pageToken", page_token.as_str()));
        }
        let page: EventsPage = get_json(agent, &url, token, &query, &context)?;
        out.extend(
            page.items
                .into_iter()
                .filter_map(|it| to_event(it, src, tz)),
        );
        if page.next_page_token.is_empty() {
            return Ok(out);
        }
        page_token = page.next_page_token;
    }
    Err(Error::TooManyPages {
        context,
        max: MAX_PAGES,
    })
}

/// The calendars the account can read, primary first and then by name.
/// Hidden and deleted entries are left out: the user removed them from their
/// own Google view.
pub(crate) fn list_calendars(
    agent: &ureq::Agent,
    base: &str,
    token: &str,
    account: &str,
) -> Result<Vec<GoogleCalendar>, Error> {
    let context = format!("google {account:?}");
    let url = format!("{base}/users/me/calendarList");
    let mut out = Vec::new();
    let mut page_token = String::new();
    let mut done = false;
    for _ in 0..MAX_PAGES {
        let mut query = vec![("minAccessRole", "reader"), ("maxResults", "250")];
        if !page_token.is_empty() {
            query.push(("pageToken", page_token.as_str()));
        }
        let list: CalendarListPage = get_json(agent, &url, token, &query, &context)?;
        out.extend(
            list.items
                .into_iter()
                .filter(|it| !it.hidden && !it.deleted && !it.id.is_empty())
                .map(|it| {
                    let name = [it.summary_override, it.summary]
                        .into_iter()
                        .find(|s| !s.is_empty())
                        .unwrap_or_else(|| it.id.clone());
                    GoogleCalendar {
                        id: it.id,
                        name,
                        color: it.background_color,
                        primary: it.primary,
                    }
                }),
        );
        if list.next_page_token.is_empty() {
            done = true;
            break;
        }
        page_token = list.next_page_token;
    }
    // The Go code returned a short list without a word here.
    if !done {
        return Err(Error::TooManyPages {
            context,
            max: MAX_PAGES,
        });
    }
    out.sort_by_cached_key(|c| (!c.primary, c.name.to_lowercase()));
    Ok(out)
}

/// Maps one API event, or `None` for one the panel must not show:
///
/// - a cancelled event the owner had not accepted ([`keep_cancelled`]).
///   `showDeleted=true` returns every cancelled instance; only an accepted
///   one is news. A deleted event without a start is dropped by the time
///   parse, which keeps a zero-time card off the row.
/// - a declined invitation, as on the iCal path.
fn to_event(it: ApiEvent, src: &CalendarSource, tz: &TimeZone) -> Option<Event> {
    let status = owner_status(&it);
    if status == Rsvp::Declined {
        return None;
    }
    let cancelled = it.status.eq_ignore_ascii_case("cancelled");
    if cancelled && !keep_cancelled(status) {
        return None;
    }
    let (start, all_day) = parse_time(&it.start, tz)?;
    // A start without a usable end still belongs on the row; the iCal path
    // defaults the same way.
    let end = parse_time(&it.end, tz).map(|(e, _)| e).or_else(|| {
        if all_day {
            start.tomorrow().ok()
        } else {
            start.checked_add(jiff::SignedDuration::from_hours(1)).ok()
        }
    })?;
    let title = if it.summary.is_empty() {
        "(no title)".to_owned()
    } else {
        it.summary
    };
    Some(Event {
        calendar: src.name.clone(),
        color: src.color.clone(),
        title,
        // The instance id, not the series id: for an expanded instance it is
        // unique per occurrence, so a mute hides only that occurrence.
        uid: it.id,
        location: it.location,
        description: it.description,
        start,
        end,
        all_day,
        status,
        cancelled,
    })
}

/// The RSVP of the attendee marked `self`. No attendees (an event the user
/// made for themselves) is [`Rsvp::None`].
///
/// Google's no-reply value is `needsAction`, not the PARTSTAT spelling: the
/// Go code once lower-cased it to `needsaction`, which matched nothing.
fn owner_status(it: &ApiEvent) -> Rsvp {
    let Some(me) = it.attendees.iter().find(|a| a.is_self) else {
        return Rsvp::None;
    };
    match me.response_status.as_str() {
        "accepted" => Rsvp::Accepted,
        "needsAction" => Rsvp::NeedsAction,
        "tentative" => Rsvp::Tentative,
        "declined" => Rsvp::Declined,
        _ => Rsvp::None,
    }
}

/// Resolves a start or end and reports whether it is all-day. A date has no
/// zone, so it is midnight in the configured zone, as on the iCal path.
fn parse_time(t: &ApiTime, tz: &TimeZone) -> Option<(Zoned, bool)> {
    if !t.date_time.is_empty() {
        let ts: Timestamp = t.date_time.parse().ok()?;
        return Some((ts.to_zoned(tz.clone()), false));
    }
    if !t.date.is_empty() {
        let d: Date = t.date.parse().ok()?;
        return Some((d.to_zoned(tz.clone()).ok()?, true));
    }
    None
}

/// RFC 3339 in UTC, whole seconds. The API needs an offset; `Z` does not
/// depend on the board's zone.
fn rfc3339_utc(t: Timestamp) -> String {
    t.strftime("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// Escapes one path segment as Go's `url.PathEscape` does for the ids used
/// here: `@` stays, `#` and `/` (in holiday calendar ids) are escaped.
fn path_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~@!$&'()*+,=:".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_status_maps_needs_action() {
        let it = ApiEvent {
            attendees: vec![ApiAttendee {
                is_self: true,
                response_status: "needsAction".into(),
            }],
            ..ApiEvent::default()
        };
        assert_eq!(owner_status(&it), Rsvp::NeedsAction);
    }

    #[test]
    fn path_escape_keeps_at_and_escapes_hash() {
        assert_eq!(
            path_escape("en.usa#holiday@group.v.calendar.google.com"),
            "en.usa%23holiday@group.v.calendar.google.com"
        );
        assert_eq!(path_escape("a/b c"), "a%2Fb%20c");
    }
}
