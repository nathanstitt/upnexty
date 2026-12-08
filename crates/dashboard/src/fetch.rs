//! The fetch loops: calendars and weather, each on its own interval.

use std::error::Error;
use std::fmt::Write as _;
use std::time::Duration;

use jiff::Timestamp;
use upnext_calendar::{Event, Fetcher, KEEP_PAST, trim_past};
use upnext_config::{CalendarSource, Config, SourceKind};

use crate::google::{Linker, clock_is_sane};
use crate::store::{FeedKey, FeedResult, Store};

/// How soon a loop tries again after its own fetch failed, so that a boot
/// with no DNS recovers in seconds and not in a full interval.
const RETRY_DELAY: Duration = Duration::from_secs(30);

/// The request timeout of a calendar fetch.
pub const CALENDAR_TIMEOUT: Duration = Duration::from_secs(60);

pub fn calendar_interval(c: &Config) -> Duration {
    Duration::from_secs(u64::from(c.refresh.calendar_minutes) * 60)
}

pub fn weather_interval(c: &Config) -> Duration {
    Duration::from_secs(u64::from(c.refresh.weather_minutes) * 60)
}

/// An error and its sources on one line, for the log and the panel.
pub fn chain(e: &dyn Error) -> String {
    let mut s = e.to_string();
    let mut source = e.source();
    while let Some(cause) = source {
        let _ = write!(s, ": {cause}");
        source = cause.source();
    }
    s
}

/// Sources that cannot be fetched now: the sample placeholder URL, and a
/// Google calendar while the clock is still 1970 (Google refuses every
/// request then, and the token would be marked as needing the user).
fn skip(src: &CalendarSource, now: Timestamp) -> bool {
    match src.kind {
        SourceKind::Google => src.cal_id.is_empty() || !clock_is_sane(now),
        SourceKind::Ical => src.url.is_empty() || src.url.starts_with("PASTE_"),
    }
}

/// Fetches every calendar once and records the round in the store.
/// Returns whether every feed succeeded; the loop retries sooner if not.
pub fn calendars(store: &Store, fetcher: &Fetcher, google: Option<&Linker>) -> bool {
    let cfg = store.config();
    let now = Timestamp::now();
    let tz = cfg.time_zone();
    let mut results = Vec::with_capacity(cfg.calendars.len());
    let mut errors = Vec::new();
    for src in cfg.calendars.iter().filter(|s| !skip(s, now)) {
        let days = cfg.agenda.days_ahead;
        let fetched = match google {
            Some(g) => fetcher.fetch_with(src, now, days, &tz, g),
            None => fetcher.fetch(src, now, days, &tz),
        };
        // A failed feed still gets a result: the results are the list of
        // live feeds, and a feed missing from it loses its cache.
        let events = match fetched {
            Ok(events) => Some(events),
            Err(e) => {
                errors.push(format!("calendar({}): {}", src.name, chain(&e)));
                None
            }
        };
        results.push(FeedResult {
            key: FeedKey::from(src),
            events,
        });
    }
    for e in &errors {
        tracing::warn!(error = %e, "calendar fetch failed");
    }
    let ok = errors.is_empty();
    let max = usize::try_from(cfg.agenda.max_events).unwrap_or(usize::MAX);
    store.set_events(results, errors, |mut all: Vec<Event>| {
        // Sort the merge before the cut, so that max_events drops the
        // latest events of all feeds and not those of the last feed.
        all.sort_by(|a, b| a.start.cmp(&b.start));
        // Trim past events over the merged set: per feed, each calendar
        // would keep its own last finished event.
        let mut all = trim_past(all, now, KEEP_PAST);
        all.truncate(max);
        all
    });
    // Draw as soon as the events land, not at the next minute.
    store.request_render();
    ok
}

pub fn weather(store: &Store) -> bool {
    let cfg = store.config();
    let result = upnext_weather::fetch(&cfg).map_err(|e| format!("weather: {}", chain(&e)));
    if let Err(e) = &result {
        tracing::warn!(error = %e, "weather fetch failed");
    }
    let ok = result.is_ok();
    store.set_weather(result);
    ok
}

/// Runs one fetcher for ever. The config is read again on each round, so
/// a change of feeds or interval in the portal takes effect on the next
/// round. `sleep` lets the calendar loop be woken by a portal save.
pub fn run_loop(
    store: &Store,
    interval: fn(&Config) -> Duration,
    fetch: impl Fn() -> bool,
    sleep: impl Fn(Duration),
) -> ! {
    loop {
        let ok = fetch();
        sleep(if ok {
            interval(&store.config())
        } else {
            RETRY_DELAY
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_placeholders_and_google_before_the_clock_is_set() {
        let now: Timestamp = "2026-03-02T09:00:00Z".parse().unwrap();
        let ical = |url: &str| CalendarSource {
            url: url.into(),
            ..Default::default()
        };
        assert!(skip(&ical(""), now));
        assert!(skip(&ical("PASTE_ICAL_URL"), now));
        assert!(!skip(&ical("https://example.com/a.ics"), now));
        let google = CalendarSource {
            kind: SourceKind::Google,
            cal_id: "me@example.com".into(),
            ..Default::default()
        };
        assert!(!skip(&google, now));
        assert!(skip(&google, Timestamp::UNIX_EPOCH));
    }

    #[test]
    fn intervals_come_from_the_config() {
        let mut c = Config::default();
        c.refresh.calendar_minutes = 3;
        c.refresh.weather_minutes = 7;
        assert_eq!(calendar_interval(&c), Duration::from_secs(180));
        assert_eq!(weather_interval(&c), Duration::from_secs(420));
    }

    #[test]
    fn chain_joins_the_sources() {
        let inner = std::io::Error::other("refused");
        let outer = upnext_config::Error::Read {
            path: "/x".into(),
            source: inner,
        };
        assert_eq!(chain(&outer), "read config /x: refused");
    }
}
