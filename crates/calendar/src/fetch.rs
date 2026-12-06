//! Fetching one calendar source, whatever its kind.

use std::io::Read;

use jiff::{Timestamp, tz::TimeZone};
use upnext_config::{CalendarSource, SourceKind};

use crate::google::{self, GOOGLE_API_BASE, GoogleCalendar, TokenSource};
use crate::ical::{self, Window};
use crate::{Error, Event};

/// The cap on an iCal feed. Raised from 8 MB after a real 8.9 MB feed was
/// cut on every fetch and parsed "successfully" with its last events
/// missing; now an oversized feed is [`Error::Truncated`].
pub const MAX_FEED_BYTES: usize = 32 << 20;

/// Fetches calendars over HTTP.
///
/// The agent carries the timeouts. The Google API base is a field so that a
/// test drives the real request-building code against a local server; the
/// iCal address is in each source.
#[derive(Debug, Clone)]
pub struct Fetcher {
    agent: ureq::Agent,
    google_api_base: String,
}

/// A token source for [`Fetcher::fetch`], which has none. It cannot be made.
enum NoTokens {}

impl TokenSource for NoTokens {
    type Error = std::convert::Infallible;

    fn access_token(&self, _account: &str) -> Result<String, Self::Error> {
        match *self {}
    }
}

impl Fetcher {
    pub fn new(agent: ureq::Agent) -> Fetcher {
        Fetcher {
            agent,
            google_api_base: GOOGLE_API_BASE.to_owned(),
        }
    }

    /// Sends Google API requests to `base` instead of [`GOOGLE_API_BASE`].
    pub fn with_google_api_base(mut self, base: impl Into<String>) -> Fetcher {
        self.google_api_base = base.into();
        self
    }

    /// Fetches one calendar and returns its occurrences in the window, back
    /// 24 hours from `now` and forward `days_ahead` days in `tz`. All times
    /// are in `tz`.
    ///
    /// A Google source needs a token source: use [`Fetcher::fetch_with`].
    /// Here it is an error, never an empty calendar.
    pub fn fetch(
        &self,
        src: &CalendarSource,
        now: Timestamp,
        days_ahead: u32,
        tz: &TimeZone,
    ) -> Result<Vec<Event>, Error> {
        self.fetch_inner::<NoTokens>(src, now, days_ahead, tz, None)
    }

    /// [`Fetcher::fetch`] with the token source for Google sources.
    pub fn fetch_with<T: TokenSource + ?Sized>(
        &self,
        src: &CalendarSource,
        now: Timestamp,
        days_ahead: u32,
        tz: &TimeZone,
        tokens: &T,
    ) -> Result<Vec<Event>, Error> {
        self.fetch_inner(src, now, days_ahead, tz, Some(tokens))
    }

    fn fetch_inner<T: TokenSource + ?Sized>(
        &self,
        src: &CalendarSource,
        now: Timestamp,
        days_ahead: u32,
        tz: &TimeZone,
        tokens: Option<&T>,
    ) -> Result<Vec<Event>, Error> {
        let context = format!("calendar {:?}", src.name);
        match src.kind {
            SourceKind::Ical => {
                let body = self.get_feed(&src.url, &context)?;
                Ok(ical::parse(
                    &body,
                    &src.name,
                    &src.color,
                    now,
                    days_ahead,
                    &ical::owner_from_url(&src.url),
                    tz,
                ))
            }
            SourceKind::Google => {
                if src.cal_id.is_empty() {
                    return Err(Error::NoCalId { context });
                }
                let tokens = tokens.ok_or_else(|| Error::NoTokenSource {
                    context: context.clone(),
                })?;
                let token = google::token(tokens, &src.account, &context)?;
                google::fetch_events(
                    &self.agent,
                    &self.google_api_base,
                    src,
                    &token,
                    Window::new(now, days_ahead, tz),
                    tz,
                )
            }
        }
    }

    /// The calendars that `account` can read, primary first and then by
    /// name, for the settings page.
    pub fn list_google_calendars<T: TokenSource + ?Sized>(
        &self,
        tokens: &T,
        account: &str,
    ) -> Result<Vec<GoogleCalendar>, Error> {
        let token = google::token(tokens, account, &format!("google {account:?}"))?;
        google::list_calendars(&self.agent, &self.google_api_base, &token, account)
    }

    /// GETs a feed, capped at [`MAX_FEED_BYTES`]. One byte past the cap is
    /// read, so a body that exactly fills it is told from one that overflows.
    fn get_feed(&self, url: &str, context: &str) -> Result<Vec<u8>, Error> {
        let resp = match self.agent.get(url).call() {
            Ok(resp) if resp.status() == 200 => resp,
            Ok(resp) => {
                return Err(Error::Status {
                    context: context.to_owned(),
                    status: resp.status(),
                });
            }
            Err(ureq::Error::Status(status, _)) => {
                return Err(Error::Status {
                    context: context.to_owned(),
                    status,
                });
            }
            Err(e) => {
                return Err(Error::Request {
                    context: context.to_owned(),
                    source: Box::new(e),
                });
            }
        };
        let mut body = Vec::new();
        resp.into_reader()
            .take(MAX_FEED_BYTES as u64 + 1)
            .read_to_end(&mut body)
            .map_err(|source| Error::Read {
                context: context.to_owned(),
                source,
            })?;
        if body.len() > MAX_FEED_BYTES {
            return Err(Error::Truncated {
                context: context.to_owned(),
                limit: MAX_FEED_BYTES,
            });
        }
        Ok(body)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;

    use jiff::SignedDuration;

    use super::*;
    use crate::Rsvp;
    use crate::ical::testdata;

    /// One request as the test server saw it.
    #[derive(Debug, Clone, Default)]
    struct Request {
        path: String,
        query: HashMap<String, String>,
        headers: HashMap<String, String>,
    }

    type Handler = dyn Fn(&Request) -> (u16, Vec<u8>) + Send + Sync;

    /// A minimal HTTP/1.1 server on 127.0.0.1:0; one response per connection.
    /// It runs until the test process ends. Returns the base URL.
    fn serve(handler: impl Fn(&Request) -> (u16, Vec<u8>) + Send + Sync + 'static) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handler: Arc<Handler> = Arc::new(handler);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let handler = Arc::clone(&handler);
                thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let target = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
                    let mut req = Request::default();
                    loop {
                        let mut h = String::new();
                        if reader.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                            break;
                        }
                        if let Some((k, v)) = h.split_once(':') {
                            req.headers
                                .insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
                        }
                    }
                    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
                    req.path = path.to_owned();
                    for pair in query.split('&').filter(|p| !p.is_empty()) {
                        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
                        req.query.insert(decode(k), decode(v));
                    }
                    let (status, body) = handler(&req);
                    let head = format!(
                        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n\
                         Content-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    // The client may stop reading at its cap.
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&body);
                });
            }
        });
        format!("http://{addr}")
    }

    fn decode(s: &str) -> String {
        let s = s.replace('+', " ");
        let mut out = Vec::new();
        let b = s.as_bytes();
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'%' && i + 2 < b.len() {
                out.push(u8::from_str_radix(&s[i + 1..i + 3], 16).unwrap());
                i += 3;
            } else {
                out.push(b[i]);
                i += 1;
            }
        }
        String::from_utf8(out).unwrap()
    }

    fn fetcher(base: &str) -> Fetcher {
        Fetcher::new(ureq::agent()).with_google_api_base(base)
    }

    fn reference() -> Timestamp {
        "2026-08-24T08:00:00Z".parse().unwrap()
    }

    #[derive(Debug, thiserror::Error)]
    #[error("needs reauth")]
    struct NeedsReauth;

    /// Hands back a fixed token, or [`NeedsReauth`], and records the accounts.
    struct FakeTokens {
        token: Option<&'static str>,
        calls: RefCell<Vec<String>>,
    }

    impl FakeTokens {
        fn new(token: &'static str) -> FakeTokens {
            FakeTokens {
                token: Some(token),
                calls: RefCell::default(),
            }
        }
    }

    impl TokenSource for FakeTokens {
        type Error = NeedsReauth;

        fn access_token(&self, account: &str) -> Result<String, NeedsReauth> {
            self.calls.borrow_mut().push(account.to_owned());
            self.token.map(str::to_owned).ok_or(NeedsReauth)
        }
    }

    fn google_src(name: &str, cal_id: &str) -> CalendarSource {
        CalendarSource {
            name: name.into(),
            kind: SourceKind::Google,
            cal_id: cal_id.into(),
            account: "a".into(),
            ..CalendarSource::default()
        }
    }

    // A feed over the cap is an error, not a silent trim: a truncated feed
    // parsed as a calendar with its last events missing (an 8.9 MB feed
    // against the old 8 MB cap, in production).
    #[test]
    fn rejects_oversized_feed() {
        let base = serve(|_| (200, vec![b'X'; MAX_FEED_BYTES + 1024]));
        let err = fetcher("").get_feed(&base, "calendar \"Big\"").unwrap_err();
        assert!(matches!(err, Error::Truncated { .. }), "{err:?}");
    }

    // A feed exactly at the cap is fine: the extra byte read is what tells
    // "full" from "overflowing".
    #[test]
    fn accepts_feed_at_exactly_the_cap() {
        let base = serve(|_| (200, vec![b'Y'; MAX_FEED_BYTES]));
        let body = fetcher("").get_feed(&base, "calendar \"Exact\"").unwrap();
        assert_eq!(body.len(), MAX_FEED_BYTES);
    }

    #[test]
    fn ical_http_error_is_an_error() {
        let base = serve(|_| (404, Vec::new()));
        let src = CalendarSource {
            name: "Gone".into(),
            url: base,
            ..CalendarSource::default()
        };
        let err = fetcher("")
            .fetch(&src, reference(), 7, &TimeZone::UTC)
            .unwrap_err();
        assert!(matches!(err, Error::Status { status: 404, .. }), "{err:?}");
    }

    // A Google source without what it needs is an error, never an empty
    // calendar, which would look like a free day.
    #[test]
    fn google_source_errors() {
        let f = fetcher("http://127.0.0.1:9");
        let err = f
            .fetch(
                &google_src("G", "x@example.com"),
                reference(),
                7,
                &TimeZone::UTC,
            )
            .unwrap_err();
        assert!(err.to_string().contains("no google token source"), "{err}");
        let err = f
            .fetch_with(
                &google_src("G", ""),
                reference(),
                7,
                &TimeZone::UTC,
                &FakeTokens::new("t"),
            )
            .unwrap_err();
        assert!(err.to_string().contains("no cal_id"), "{err}");
    }

    // The default kind (every config from before the Google backend) is iCal.
    #[test]
    fn default_kind_is_ical() {
        let base = serve(|_| (200, testdata("basic.ics")));
        let src = CalendarSource {
            name: "Legacy".into(),
            url: base,
            ..CalendarSource::default()
        };
        let evs = fetcher("")
            .fetch(&src, reference(), 7, &TimeZone::UTC)
            .unwrap();
        assert!(!evs.is_empty());
    }

    #[test]
    fn google_maps_the_fixture() {
        let seen = Arc::new(std::sync::Mutex::new(Request::default()));
        let seen2 = Arc::clone(&seen);
        let base = serve(move |r| {
            *seen2.lock().unwrap() = r.clone();
            (200, testdata("google_events.json"))
        });
        let src = CalendarSource {
            name: "Work".into(),
            color: "#4f9cff".into(),
            kind: SourceKind::Google,
            cal_id: "me@example.com".into(),
            account: "me@example.com".into(),
            ..CalendarSource::default()
        };
        let toks = FakeTokens::new("tok-abc");
        let chicago = TimeZone::get("America/Chicago").unwrap();
        let evs = fetcher(&base)
            .fetch_with(&src, reference(), 7, &chicago, &toks)
            .unwrap();

        // These parameters are why the backend exists: check what was sent.
        let req = seen.lock().unwrap().clone();
        assert_eq!(req.headers["authorization"], "Bearer tok-abc");
        assert_eq!(req.path, "/calendars/me@example.com/events");
        assert_eq!(req.query["singleEvents"], "true");
        assert_eq!(req.query["orderBy"], "startTime");
        assert_eq!(req.query["showDeleted"], "true");
        assert_eq!(req.query["timeMin"], "2026-08-23T08:00:00Z");
        assert_eq!(req.query["timeMax"], "2026-08-31T08:00:00Z");
        assert_eq!(toks.calls.borrow()[0], "me@example.com");

        // 10 items. Dropped: the cancelled one with no start, the cancelled
        // one never answered, and the declined one.
        let by_title: HashMap<&str, &Event> = evs.iter().map(|e| (e.title.as_str(), e)).collect();
        assert_eq!(evs.len(), 7, "{:?}", by_title.keys());
        assert!(!by_title.contains_key("Cancelled Occurrence"));
        assert!(!by_title.contains_key("Unanswered Then Cancelled"));
        assert!(!by_title.contains_key("Meeting I Declined"));
        let c = by_title["Accepted Then Cancelled"];
        assert!(c.cancelled && !c.is_active());
        for e in &evs {
            assert!(
                e.title == "Accepted Then Cancelled" || !e.cancelled,
                "{} cancelled",
                e.title
            );
        }

        let rec = by_title["Nathan / Scott Weekly 1:1"];
        assert_eq!(
            (rec.calendar.as_str(), rec.color.as_str()),
            ("Work", "#4f9cff")
        );
        assert_eq!(rec.status, Rsvp::Accepted);
        assert_eq!(
            rec.start.timestamp(),
            "2026-09-14T14:30:00Z".parse::<Timestamp>().unwrap()
        );
        assert_eq!(
            rec.start.duration_until(&rec.end),
            SignedDuration::from_mins(25)
        );
        assert!(!rec.all_day);
        // The instance id makes the mute key unique per occurrence.
        assert!(rec.uid.contains("20260914T180000Z"));
        assert_ne!(rec.key(), by_title["Moved Instance"].key());

        let ad = by_title["Company Holiday"];
        assert!(ad.all_day);
        assert_eq!(ad.start.time_zone().iana_name(), Some("America/Chicago"));
        assert_eq!(
            ad.start.strftime("%F %T").to_string(),
            "2026-09-16 00:00:00"
        );

        assert_eq!(by_title["Maybe Meeting"].status, Rsvp::Tentative);
        // No attendees: no RSVP exists, and None is the honest answer.
        assert_eq!(by_title["Solo Focus Block"].status, Rsvp::None);
        assert!(by_title.contains_key("(no title)"));
    }

    // With a light calendar one page is always enough, so a pagination bug
    // shows only as a silently short agenda.
    #[test]
    fn google_paginates() {
        let pages = Arc::new(AtomicUsize::new(0));
        let pages2 = Arc::clone(&pages);
        let base = serve(move |r| {
            pages2.fetch_add(1, Ordering::SeqCst);
            let body = match r.query.get("pageToken").map(String::as_str) {
                None => {
                    r#"{"items":[{"id":"a","status":"confirmed","summary":"First",
                    "start":{"dateTime":"2026-09-14T10:00:00Z"},"end":{"dateTime":"2026-09-14T10:30:00Z"}}],
                    "nextPageToken":"page2"}"#
                }
                Some("page2") => {
                    r#"{"items":[{"id":"b","status":"confirmed","summary":"Second",
                    "start":{"dateTime":"2026-09-14T11:00:00Z"},"end":{"dateTime":"2026-09-14T11:30:00Z"}}]}"#
                }
                Some(t) => panic!("unexpected pageToken {t}"),
            };
            (200, body.as_bytes().to_vec())
        });
        let evs = fetcher(&base)
            .fetch_with(
                &google_src("P", "c"),
                reference(),
                7,
                &TimeZone::UTC,
                &FakeTokens::new("t"),
            )
            .unwrap();
        assert_eq!(pages.load(Ordering::SeqCst), 2);
        let titles: Vec<&str> = evs.iter().map(|e| e.title.as_str()).collect();
        assert_eq!(titles, ["First", "Second"]);
    }

    // A server that always returns a page token must not keep the fetch going.
    #[test]
    fn google_bounds_pagination() {
        let base = serve(|_| {
            (
                200,
                br#"{"items":[],"nextPageToken":"always-more"}"#.to_vec(),
            )
        });
        let err = fetcher(&base)
            .fetch_with(
                &google_src("Loop", "c"),
                reference(),
                7,
                &TimeZone::UTC,
                &FakeTokens::new("t"),
            )
            .unwrap_err();
        assert!(err.to_string().contains("pages"), "{err}");
    }

    // The token error reaches the caller intact: it decides between a retry
    // in 30 s and waiting for the user to reconnect.
    #[test]
    fn google_keeps_the_token_error() {
        let toks = FakeTokens {
            token: None,
            calls: RefCell::default(),
        };
        let err = fetcher("http://127.0.0.1:9")
            .fetch_with(&google_src("X", "c"), reference(), 7, &TimeZone::UTC, &toks)
            .unwrap_err();
        assert!(
            err.token_error()
                .and_then(|e| e.downcast_ref::<NeedsReauth>())
                .is_some()
        );
        let source = std::error::Error::source(&err).unwrap();
        assert!(source.downcast_ref::<NeedsReauth>().is_some());
    }

    #[test]
    fn google_surfaces_api_errors() {
        let base = serve(|_| {
            (
                403,
                br#"{"error":{"code":403,"message":"Calendar usage limits exceeded."}}"#.to_vec(),
            )
        });
        let err = fetcher(&base)
            .fetch_with(
                &google_src("Q", "c"),
                reference(),
                7,
                &TimeZone::UTC,
                &FakeTokens::new("t"),
            )
            .unwrap_err();
        assert!(err.to_string().contains("usage limits"), "{err}");
    }

    #[test]
    fn list_google_calendars_orders_and_filters() {
        let seen = Arc::new(std::sync::Mutex::new(Request::default()));
        let seen2 = Arc::clone(&seen);
        let base = serve(move |r| {
            *seen2.lock().unwrap() = r.clone();
            (
                200,
                br##"{"items":[
                {"id":"zzz@group.calendar.google.com","summary":"Zebra club","backgroundColor":"#123456"},
                {"id":"me@x.com","summary":"me@x.com","primary":true,"backgroundColor":"#9fe1e7"},
                {"id":"gone@x.com","summary":"Gone","deleted":true},
                {"id":"hid@x.com","summary":"Hidden","hidden":true},
                {"id":"a@x.com","summary":"Ignored","summaryOverride":"Alpha team"}
            ]}"##
                .to_vec(),
            )
        });
        let got = fetcher(&base)
            .list_google_calendars(&FakeTokens::new("tok-1"), "me@x.com")
            .unwrap();
        let req = seen.lock().unwrap().clone();
        assert_eq!(req.headers["authorization"], "Bearer tok-1");
        assert_eq!(req.path, "/users/me/calendarList");
        let cal = |id: &str, name: &str, color: &str, primary| GoogleCalendar {
            id: id.into(),
            name: name.into(),
            color: color.into(),
            primary,
        };
        assert_eq!(
            got,
            [
                cal("me@x.com", "me@x.com", "#9fe1e7", true),
                cal("a@x.com", "Alpha team", "", false),
                cal(
                    "zzz@group.calendar.google.com",
                    "Zebra club",
                    "#123456",
                    false
                ),
            ]
        );
    }

    #[test]
    fn list_google_calendars_surfaces_api_errors() {
        let base = serve(|_| {
            (
                403,
                br#"{"error":{"message":"Calendar API has not been used in project"}}"#.to_vec(),
            )
        });
        let err = fetcher(&base)
            .list_google_calendars(&FakeTokens::new("tok"), "me@x.com")
            .unwrap_err();
        assert!(
            err.to_string().contains("Calendar API has not been used"),
            "{err}"
        );
    }
}
