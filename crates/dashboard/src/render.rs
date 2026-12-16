//! One frame: view model, HTML, raster, framebuffer.

use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Context as _;
use jiff::Timestamp;
use upnext_fb::{Rotation, Size};
use upnext_model::{Dialog, SetupHint};
use upnext_portal::PORTAL_URL;
use upnext_wifi::{Client, ExecRunner, Status};

use crate::schedule::MAX_LEAD;
use crate::store::Store;

/// The page, landscape. The panel is portrait, so the frame is rotated.
pub const PAGE: Size = Size::new(upnext_model::PANEL_WIDTH, upnext_model::PANEL_HEIGHT);
pub const ROTATION: Rotation = Rotation::R270;
/// A render that takes longer is given up (it still runs to its end on its
/// thread). A healthy frame takes about 1.3 s on the board.
const RENDER_TIMEOUT: Duration = Duration::from_secs(30);

/// How many polls in a row must say "not associated" before the panel shows
/// the setup hint. `wpa_cli` reports states such as SCANNING during the
/// normal re-scans of a board that stays connected; one poll would make the
/// hint blink every minute. Two rides out one blip and still shows the hint
/// within two minutes of a wrong password.
const SETUP_HINT_MISSES: u32 = 2;

/// Decides whether to show the setup hint from the association state, not
/// from the saved credentials: the portal saves the SSID before anything
/// tries it, so a wrong password would hide the hint when it is needed.
#[derive(Debug, Default)]
pub struct HintTracker {
    misses: u32,
}

impl HintTracker {
    /// Runs one poll through the tracker. An error shows the hint at once:
    /// it is not evidence that the board is fine.
    pub fn update(&mut self, status: Result<&Status, ()>, mac: Option<&str>) -> Option<SetupHint> {
        match status {
            Ok(s) if s.is_connected() => {
                self.misses = 0;
                None
            }
            Ok(_) => {
                self.misses += 1;
                (self.misses >= SETUP_HINT_MISSES).then(|| hint(mac))
            }
            Err(()) => {
                self.misses = 0;
                Some(hint(mac))
            }
        }
    }
}

/// The hint from the MAC. The panel and the portal derive the AP name and
/// the password from the same functions, so they cannot disagree.
pub fn hint(mac: Option<&str>) -> SetupHint {
    let mac = mac.unwrap_or_default();
    SetupHint {
        ap_name: upnext_wifi::ap_name(mac),
        password: upnext_wifi::default_password(mac).unwrap_or_default(),
        url: PORTAL_URL.to_owned(),
        ..Default::default()
    }
}

/// Where one frame spent its time.
#[derive(Debug, Default)]
pub struct FrameTiming {
    /// The instant that the frame shows.
    stamp: Option<Timestamp>,
    /// The minute it was held for; `None` for a frame shown at once.
    show_at: Option<Timestamp>,
    shown: Option<Timestamp>,
    layout: Duration,
    raster: Duration,
    pack: Duration,
    hold: Duration,
    write: Duration,
    total: Duration,
}

impl FrameTiming {
    /// The time to produce the frame, without the hold: what the next
    /// frame's head start is sized from.
    pub fn drawn(&self) -> Duration {
        self.total.saturating_sub(self.hold)
    }

    /// A scheduled frame that reached the panel more than a second late.
    /// Those are always logged; others only with `--frame-log`, as a line a
    /// minute for ever fills a 50 MB partition.
    pub fn is_late(&self) -> bool {
        self.late_ms().is_some_and(|ms| ms > 1000)
    }

    fn late_ms(&self) -> Option<i64> {
        Some(self.shown?.duration_since(self.show_at?).as_millis() as i64)
    }
}

impl fmt::Display for FrameTiming {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let hms = |t: Option<Timestamp>| {
            t.map_or_else(
                || "-".to_owned(),
                |t| t.strftime("%H:%M:%S%.3f").to_string(),
            )
        };
        write!(
            f,
            "frame stamp={} shown={}",
            hms(self.stamp),
            hms(self.shown)
        )?;
        match self.late_ms() {
            Some(ms) => write!(f, " sched late={ms}ms")?,
            None => f.write_str(" now")?,
        }
        let ms = Duration::as_millis;
        write!(
            f,
            " layout={}ms raster={}ms pack={}ms hold={}ms write={}ms draw={}ms",
            ms(&self.layout),
            ms(&self.raster),
            ms(&self.pack),
            ms(&self.hold),
            ms(&self.write),
            ms(&self.drawn())
        )
    }
}

/// Everything a render needs. Shared by the main loop, the touch thread and
/// the portal's render requests.
pub struct Renderer {
    pub store: Arc<Store>,
    pub wifi: Arc<Client<ExecRunner>>,
    pub portal: Option<upnext_portal::Server>,
    pub fb_dev: PathBuf,
    pub fb_size: Size,
    pub html_out: Option<PathBuf>,
    pub frame_log: bool,
    hints: Mutex<HintTracker>,
    /// The open sheet. Its own lock, not the render lock: sharing one
    /// deadlocked the Go process on the first tap (publish, then render).
    dialog: Mutex<Option<Dialog>>,
    /// Serializes framebuffer writes: a tap during a scheduled frame would
    /// otherwise interleave two writes and tear the frame.
    render_lock: Mutex<()>,
    quotes: Arc<upnext_quote::Client>,
    /// A quote fetch was started in this end-of-day period.
    quote_fetched: AtomicBool,
}

impl Renderer {
    pub fn new(
        store: Arc<Store>,
        wifi: Arc<Client<ExecRunner>>,
        fb_dev: PathBuf,
        fb_size: Size,
    ) -> Self {
        Renderer {
            store,
            wifi,
            portal: None,
            fb_dev,
            fb_size,
            html_out: None,
            frame_log: false,
            hints: Mutex::default(),
            dialog: Mutex::default(),
            render_lock: Mutex::new(()),
            quotes: Arc::new(upnext_quote::Client::new()),
            quote_fetched: AtomicBool::new(false),
        }
    }

    /// Publishes the sheet for the next renders. Never called with the
    /// render lock held.
    pub fn set_dialog(&self, d: Option<Dialog>) {
        *self.dialog.lock().unwrap_or_else(PoisonError::into_inner) = d;
    }

    /// Draws a frame and logs it. With `show_at`, the frame shows that
    /// minute and is held until it comes; without, it shows the present at
    /// once. Returns the drawing time, or `None` when the frame failed.
    ///
    /// A panic in a frame is caught and logged: one bad frame must not stop
    /// an unattended panel.
    pub fn render(&self, show_at: Option<Timestamp>) -> Option<Duration> {
        let _guard = self
            .render_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let result =
            catch_unwind(AssertUnwindSafe(|| self.render_once(show_at))).unwrap_or_else(|panic| {
                let msg = panic
                    .downcast_ref::<&str>()
                    .map(ToString::to_string)
                    .or_else(|| panic.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "unknown panic".to_owned());
                Err(anyhow::anyhow!("panic during render: {msg}"))
            });
        match result {
            Ok(t) => {
                if self.frame_log || t.is_late() {
                    tracing::info!("{t}");
                }
                Some(t.drawn())
            }
            Err(e) => {
                tracing::error!(error = format!("{e:#}"), "render failed");
                None
            }
        }
    }

    fn setup_hint(&self) -> Option<SetupHint> {
        // One wpa_cli call a frame, about once a minute.
        let status = self.wifi.status();
        let mac = self.wifi.mac();
        let mut setup = self
            .hints
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .update(status.as_ref().map_err(|_| ()), mac.as_deref());
        let Some(portal) = &self.portal else {
            return setup;
        };
        // An association in progress, or a Google code to type, overrides
        // the hysteresis: the browser that started it is about to lose its
        // connection (or was answered minutes ago), and the panel is the
        // one place that can still show what happens.
        if let Some(ssid) = portal.connecting() {
            setup.get_or_insert_with(|| hint(mac.as_deref())).connecting = ssid;
        }
        if let Some(code) = portal.pairing_code() {
            let h = setup.get_or_insert_with(|| hint(mac.as_deref()));
            h.pair_code = code.user_code;
            h.pair_url = code.verification_url;
        }
        setup
    }

    fn render_once(&self, show_at: Option<Timestamp>) -> anyhow::Result<FrameTiming> {
        let start = Instant::now();
        let stamp = show_at.unwrap_or_else(Timestamp::now);
        let mut t = FrameTiming {
            stamp: Some(stamp),
            show_at,
            ..Default::default()
        };

        let cfg = self.store.config();
        let snap = self.store.snapshot();
        let setup = self.setup_hint();
        let mut vm = upnext_model::build(
            stamp,
            &cfg,
            &snap.events,
            snap.weather.as_deref(),
            snap.errors,
            setup,
        );
        vm.dialog = self
            .dialog
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        vm.loading = self.store.calendar_pending();
        self.attach_quote(&mut vm.now_block);

        let html = upnext_view::render(&vm).context("template")?;
        if let Some(path) = &self.html_out
            && let Err(e) = std::fs::write(path, &html)
        {
            tracing::warn!(error = %e, path = %path.display(), "cannot write --html-out");
        }

        let rendered = upnext_fb::render_html_with_timeout(
            html.into_bytes(),
            PAGE,
            Some(upnext_view::font_loader()),
            RENDER_TIMEOUT,
        )?;
        t.layout = rendered.timing.layout;
        t.raster = rendered.timing.raster;

        let t0 = Instant::now();
        let buf = upnext_fb::pack(&rendered.pixmap, self.fb_size, ROTATION)?;
        t.pack = t0.elapsed();

        // Hold a frame drawn for a minute that has not come. The wait is
        // read from the wall clock, so it is capped: a clock stepped back
        // during the draw must not hold the render lock for the step.
        if let Some(at) = show_at
            && let Ok(d) = Duration::try_from(at.duration_since(Timestamp::now()))
        {
            let d = d.min(MAX_LEAD);
            thread::sleep(d);
            t.hold = d;
        }

        let t0 = Instant::now();
        upnext_fb::write(&self.fb_dev, &buf)?;
        t.write = t0.elapsed();
        t.shown = Some(Timestamp::now());
        t.total = start.elapsed();
        Ok(t)
    }

    /// The end-of-day panel carries a quote. The cached one is attached, and
    /// a fetch starts once when the day ends, on its own thread: a hung
    /// request must not stop a frame. Leaving the state re-arms the fetch.
    fn attach_quote(&self, nb: &mut upnext_model::NowBlock) {
        if !nb.is_done() {
            self.quote_fetched.store(false, Ordering::Relaxed);
            return;
        }
        if let Some(q) = self.quotes.last() {
            nb.set_quote(upnext_model::Quote {
                text: q.text,
                author: q.author,
            });
        }
        if !self.quote_fetched.swap(true, Ordering::Relaxed) {
            let quotes = Arc::clone(&self.quotes);
            thread::spawn(move || {
                if let Err(e) = quotes.refresh() {
                    tracing::warn!(error = %crate::fetch::chain(&e), "quote fetch failed");
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use upnext_wifi::WpaState;

    fn status(state: WpaState) -> Status {
        Status {
            state: Some(state),
            ssid: None,
            ip: None,
        }
    }

    const MAC: Option<&str> = Some("aa:bb:cc:4c:1b:fd");

    #[test]
    fn one_miss_is_a_blip_two_show_the_hint() {
        let mut t = HintTracker::default();
        let scanning = status(WpaState::Scanning);
        assert!(t.update(Ok(&scanning), MAC).is_none());
        let h = t.update(Ok(&scanning), MAC).expect("hint after two misses");
        assert_eq!(h.ap_name, "upnext-1bfd");
        assert_eq!(h.password, "4c1bfd");
        assert_eq!(h.url, PORTAL_URL);
    }

    #[test]
    fn a_connection_resets_the_count() {
        let mut t = HintTracker::default();
        let (scanning, done) = (status(WpaState::Scanning), status(WpaState::Completed));
        assert!(t.update(Ok(&scanning), MAC).is_none());
        assert!(t.update(Ok(&done), MAC).is_none());
        assert!(t.update(Ok(&scanning), MAC).is_none());
    }

    #[test]
    fn an_error_shows_the_hint_at_once() {
        let mut t = HintTracker::default();
        assert!(t.update(Err(()), MAC).is_some());
    }

    #[test]
    fn timing_reports_late_frames() {
        let at: Timestamp = "2026-03-02T09:01:00Z".parse().unwrap();
        let t = FrameTiming {
            show_at: Some(at),
            shown: Some(at + Duration::from_millis(1500)),
            total: Duration::from_secs(6),
            hold: Duration::from_secs(2),
            ..Default::default()
        };
        assert!(t.is_late());
        assert_eq!(t.drawn(), Duration::from_secs(4));
        assert!(t.to_string().contains("sched late=1500ms"), "{t}");
        let now = FrameTiming::default();
        assert!(!now.is_late());
        assert!(now.to_string().contains(" now "), "{now}");
    }
}
