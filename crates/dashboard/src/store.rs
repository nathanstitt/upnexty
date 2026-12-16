//! The data that the panel shows: the config, the last good fetch of each
//! source, and the errors of the latest attempts.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, PoisonError, RwLock};
use std::time::Duration;

use upnext_calendar::Event;
use upnext_config::{CalendarSource, Config, SourceKind};
use upnext_weather::Weather;

/// A request that one thread makes to another: "do it now, not at the next
/// interval". Two requests before the waiter wakes collapse into one, which
/// is correct for "refetch" and "redraw".
#[derive(Debug, Default)]
pub struct Wake {
    pending: Mutex<bool>,
    cv: Condvar,
}

impl Wake {
    pub fn notify(&self) {
        *self.pending.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.cv.notify_all();
    }

    /// Blocks until a request comes or `timeout` ends. Returns whether a
    /// request came, and clears it.
    pub fn wait(&self, timeout: Duration) -> bool {
        let pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        let (mut pending, _) = self
            .cv
            .wait_timeout_while(pending, timeout, |p| !*p)
            .unwrap_or_else(PoisonError::into_inner);
        std::mem::take(&mut *pending)
    }
}

/// Identifies a calendar feed across fetches, for its cache entry.
///
/// An iCal feed is its URL: a feed renamed or recoloured in the portal keeps
/// its cache, and two sources with one URL share one entry. A Google feed is
/// its account and calendar id. The Go dashboard keyed every feed by URL, and
/// a Google source has no URL, so all Google calendars shared the entry "":
/// a failed Google calendar showed the cached events of another one.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum FeedKey {
    Ical(String),
    Google { account: String, cal_id: String },
}

impl From<&CalendarSource> for FeedKey {
    fn from(src: &CalendarSource) -> Self {
        match src.kind {
            SourceKind::Ical => FeedKey::Ical(src.url.clone()),
            SourceKind::Google => FeedKey::Google {
                account: src.account.clone(),
                cal_id: src.cal_id.clone(),
            },
        }
    }
}

/// One feed's result from one fetch round. `events` is `None` when the
/// fetch failed: then the cache of the feed is kept. An empty `Some` is a
/// calendar with no events, and replaces the cache.
#[derive(Debug)]
pub struct FeedResult {
    pub key: FeedKey,
    pub events: Option<Vec<Event>>,
}

/// What a render reads, taken under the lock in one step.
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub events: Arc<[Event]>,
    pub weather: Option<Arc<Weather>>,
    pub errors: Vec<String>,
}

#[derive(Debug)]
struct State {
    cfg: Arc<Config>,
    events: Arc<[Event]>,
    weather: Option<Arc<Weather>>,
    event_errors: Vec<String>,
    weather_errors: Vec<String>,
    /// The last good events of each feed. Rebuilt from each round's
    /// results, so a feed removed from the config stops contributing at once.
    feeds: HashMap<FeedKey, Vec<Event>>,
    /// A calendar fetch has finished, with or without success. It is what
    /// tells "no events yet" from "no events".
    events_fetched: bool,
}

/// Written by the fetch threads and the portal, read by the render loop.
#[derive(Debug)]
pub struct Store {
    config_path: PathBuf,
    state: RwLock<State>,
    /// Wakes the calendar fetch loop: a feed saved in the portal is read now.
    calendar_wake: Wake,
    /// Wakes the render loop: draw now, not at the next minute.
    render_wake: Wake,
}

impl Store {
    pub fn new(cfg: Config, config_path: impl Into<PathBuf>) -> Self {
        Store {
            config_path: config_path.into(),
            state: RwLock::new(State {
                cfg: Arc::new(cfg),
                events: Arc::from([]),
                weather: None,
                event_errors: Vec::new(),
                weather_errors: Vec::new(),
                feeds: HashMap::new(),
                events_fetched: false,
            }),
            calendar_wake: Wake::default(),
            render_wake: Wake::default(),
        }
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, State> {
        self.state.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, State> {
        self.state.write().unwrap_or_else(PoisonError::into_inner)
    }

    /// The current config. It is replaced, never changed in place, so a
    /// reader keeps a consistent version through a frame.
    pub fn config(&self) -> Arc<Config> {
        Arc::clone(&self.read().cfg)
    }

    /// Changes the config, saves it, and installs it, in one step under the
    /// lock. Separate read and write steps would let two portal saves each
    /// start from the same config, and the second would discard the first.
    /// The save is a few hundred bytes and rare, so holding the lock through
    /// it is acceptable.
    ///
    /// # Errors
    ///
    /// The error of `f`, or of the save. Then nothing changes.
    pub fn update<E>(&self, f: impl FnOnce(&mut Config) -> Result<(), E>) -> Result<(), E>
    where
        E: From<upnext_config::Error>,
    {
        let mut state = self.write();
        let mut next = Config::clone(&state.cfg);
        f(&mut next)?;
        next.save(&self.config_path)?;
        state.cfg = Arc::new(next);
        Ok(())
    }

    /// Marks the calendar data as not fetched and wakes the fetch loop. The
    /// panel shows "Fetching..." at once and the new feeds come in seconds.
    pub fn refetch_calendars(&self) {
        self.write().events_fetched = false;
        self.calendar_wake.notify();
        self.request_render();
    }

    pub fn request_render(&self) {
        self.render_wake.notify();
    }

    /// Blocks until a render is requested or `timeout` ends; returns
    /// whether a render was requested.
    pub fn wait_render(&self, timeout: Duration) -> bool {
        self.render_wake.wait(timeout)
    }

    /// Blocks until a calendar refetch is requested or `timeout` ends.
    pub fn wait_calendar(&self, timeout: Duration) -> bool {
        self.calendar_wake.wait(timeout)
    }

    /// Records one calendar round: one result for each feed that was tried,
    /// failures included. A feed that failed keeps its cached events; a feed
    /// that is not in `results` loses its cache. `merge` runs over all live
    /// events together (fresh and cached), so a feed served from the cache
    /// is sorted and trimmed like a fresh one.
    ///
    /// A failed round still counts as fetched: an empty agenda is then the
    /// honest answer, and "Fetching..." for ever is not.
    pub fn set_events(
        &self,
        results: Vec<FeedResult>,
        errors: Vec<String>,
        merge: impl FnOnce(Vec<Event>) -> Vec<Event>,
    ) {
        let mut state = self.write();
        state.event_errors = errors;
        state.events_fetched = true;

        let mut next = HashMap::with_capacity(results.len());
        for r in results {
            let events = match r.events {
                Some(events) => events,
                // A feed that never succeeded has no entry and contributes
                // nothing.
                None => state.feeds.get(&r.key).cloned().unwrap_or_default(),
            };
            next.insert(r.key, events);
        }
        let all = next.values().flatten().cloned().collect();
        state.feeds = next;
        state.events = merge(all).into();
    }

    /// Records a weather fetch. A failure keeps the previous weather.
    pub fn set_weather(&self, result: Result<Weather, String>) {
        let mut state = self.write();
        match result {
            Ok(w) => {
                state.weather = Some(Arc::new(w));
                state.weather_errors.clear();
            }
            Err(e) => state.weather_errors = vec![e],
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        let state = self.read();
        Snapshot {
            events: Arc::clone(&state.events),
            weather: state.weather.clone(),
            errors: state
                .event_errors
                .iter()
                .chain(&state.weather_errors)
                .cloned()
                .collect(),
        }
    }

    /// No calendar fetch has finished: an empty agenda means "not known".
    pub fn calendar_pending(&self) -> bool {
        !self.read().events_fetched
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::Zoned;
    use upnext_calendar::Rsvp;

    fn ev(title: &str, start: &str) -> Event {
        let start: Zoned = start.parse().unwrap();
        Event {
            calendar: String::new(),
            color: String::new(),
            title: title.into(),
            uid: title.into(),
            location: String::new(),
            description: String::new(),
            end: start.clone(),
            start,
            all_day: false,
            status: Rsvp::None,
            cancelled: false,
        }
    }

    fn ical(url: &str) -> FeedKey {
        FeedKey::Ical(url.into())
    }

    fn titles(s: &Store) -> Vec<String> {
        let mut t: Vec<_> = s
            .snapshot()
            .events
            .iter()
            .map(|e| e.title.clone())
            .collect();
        t.sort();
        t
    }

    fn store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::new(Config::default(), dir.path().join("config.json"));
        (dir, s)
    }

    const T: &str = "2026-03-02T09:00:00+00:00[UTC]";

    #[test]
    fn a_failed_feed_keeps_its_cache_and_the_others_update() {
        let (_d, s) = store();
        s.set_events(
            vec![
                FeedResult {
                    key: ical("a"),
                    events: Some(vec![ev("a1", T)]),
                },
                FeedResult {
                    key: ical("b"),
                    events: Some(vec![ev("b1", T)]),
                },
            ],
            vec![],
            |e| e,
        );
        s.set_events(
            vec![
                FeedResult {
                    key: ical("a"),
                    events: None,
                },
                FeedResult {
                    key: ical("b"),
                    events: Some(vec![ev("b2", T)]),
                },
            ],
            vec!["ical(a): down".into()],
            |e| e,
        );
        assert_eq!(titles(&s), ["a1", "b2"]);
        assert_eq!(s.snapshot().errors, ["ical(a): down"]);
    }

    #[test]
    fn a_feed_that_never_succeeded_contributes_nothing() {
        let (_d, s) = store();
        s.set_events(
            vec![FeedResult {
                key: ical("a"),
                events: None,
            }],
            vec!["x".into()],
            |e| e,
        );
        assert!(s.snapshot().events.is_empty());
        assert!(
            !s.calendar_pending(),
            "a failed round still counts as fetched"
        );
    }

    #[test]
    fn a_removed_feed_stops_contributing() {
        let (_d, s) = store();
        s.set_events(
            vec![FeedResult {
                key: ical("a"),
                events: Some(vec![ev("a1", T)]),
            }],
            vec![],
            |e| e,
        );
        s.set_events(vec![], vec![], |e| e);
        assert!(s.snapshot().events.is_empty());
    }

    #[test]
    fn google_calendars_have_separate_cache_entries() {
        let google = |cal: &str| {
            FeedKey::from(&CalendarSource {
                kind: SourceKind::Google,
                cal_id: cal.into(),
                account: "me@example.com".into(),
                ..Default::default()
            })
        };
        assert_ne!(google("work"), google("home"));
        let (_d, s) = store();
        s.set_events(
            vec![
                FeedResult {
                    key: google("work"),
                    events: Some(vec![ev("w", T)]),
                },
                FeedResult {
                    key: google("home"),
                    events: Some(vec![ev("h", T)]),
                },
            ],
            vec![],
            |e| e,
        );
        s.set_events(
            vec![
                FeedResult {
                    key: google("work"),
                    events: None,
                },
                FeedResult {
                    key: google("home"),
                    events: Some(vec![]),
                },
            ],
            vec![],
            |e| e,
        );
        assert_eq!(titles(&s), ["w"]);
    }

    #[test]
    fn merge_sees_cached_and_fresh_events_together() {
        let (_d, s) = store();
        s.set_events(
            vec![FeedResult {
                key: ical("a"),
                events: Some(vec![ev("a1", T)]),
            }],
            vec![],
            |e| e,
        );
        let mut seen = 0;
        s.set_events(
            vec![
                FeedResult {
                    key: ical("a"),
                    events: None,
                },
                FeedResult {
                    key: ical("b"),
                    events: Some(vec![ev("b1", T)]),
                },
            ],
            vec![],
            |e| {
                seen = e.len();
                e
            },
        );
        assert_eq!(seen, 2);
    }

    #[test]
    fn weather_failure_keeps_last_good() {
        let (_d, s) = store();
        assert!(s.snapshot().weather.is_none());
        s.set_weather(Err("weather: down".into()));
        assert!(s.snapshot().weather.is_none());
        assert_eq!(s.snapshot().errors, ["weather: down"]);
    }

    #[test]
    fn update_saves_and_installs() {
        let (dir, s) = store();
        s.update(|c| {
            c.wifi.ssid = "HomeNet".into();
            Ok::<_, upnext_config::Error>(())
        })
        .unwrap();
        assert_eq!(s.config().wifi.ssid, "HomeNet");
        let saved = Config::load(dir.path().join("config.json")).unwrap();
        assert_eq!(saved.wifi.ssid, "HomeNet");
    }

    #[test]
    fn a_failed_update_changes_nothing() {
        let (_d, s) = store();
        let r = s.update(|c| {
            c.wifi.ssid = "X".into();
            Err::<(), _>(anyhow::anyhow!("no"))
        });
        assert!(r.is_err());
        assert_eq!(s.config().wifi.ssid, "");
    }

    #[test]
    fn concurrent_updates_are_not_lost() {
        let (_d, s) = store();
        let s = Arc::new(s);
        let handles: Vec<_> = (0..8)
            .map(|i| {
                let s = Arc::clone(&s);
                std::thread::spawn(move || {
                    s.update(|c| {
                        c.calendars.push(CalendarSource {
                            name: format!("c{i}"),
                            ..Default::default()
                        });
                        Ok::<_, upnext_config::Error>(())
                    })
                    .unwrap();
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(s.config().calendars.len(), 8);
    }

    #[test]
    fn refetch_marks_pending_and_wakes_both_loops() {
        let (_d, s) = store();
        s.set_events(vec![], vec![], |e| e);
        assert!(!s.calendar_pending());
        s.refetch_calendars();
        assert!(s.calendar_pending());
        assert!(s.wait_calendar(Duration::ZERO));
        assert!(s.wait_render(Duration::ZERO));
        // The requests are consumed.
        assert!(!s.wait_calendar(Duration::ZERO));
        assert!(!s.wait_render(Duration::ZERO));
    }

    #[test]
    fn a_request_before_the_wait_is_not_lost() {
        let w = Wake::default();
        w.notify();
        w.notify();
        assert!(w.wait(Duration::from_secs(5)));
        assert!(!w.wait(Duration::from_millis(1)));
    }

    #[test]
    fn a_request_from_another_thread_wakes_the_waiter() {
        let w = Arc::new(Wake::default());
        let w2 = Arc::clone(&w);
        let t = std::thread::spawn(move || w2.wait(Duration::from_secs(10)));
        std::thread::sleep(Duration::from_millis(20));
        w.notify();
        assert!(t.join().unwrap());
    }
}
