//! Renders the UpNext dashboard to the Luckfox framebuffer.
//!
//! A loop draws one frame for each minute. The frame is started a head start
//! before the minute, drawn as that minute, and written when the minute comes
//! (see [`schedule::next_frame`]). Three other things draw a frame at once: the
//! configuration portal on :80 (threads in this process), a fetch that
//! brings new data, and taps on the panel.

/// musl's allocator does not reuse the memory that a raster frees. On the
/// board RSS grew ~375 KB a frame, about 22 MB an hour, until the OOM killer
/// ended the process after ~17 h (2026-12-06 and 12-07); the second kill also
/// took the board's WiFi down. The same render loop with mimalloc stays flat
/// at ~30 MB. macOS `leaks` finds no leaked bytes, so the code frees what it
/// allocates; this is the allocator, not a leak.
#[cfg(target_env = "musl")]
#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

mod fetch;
mod google;
mod portal_glue;
mod render;
mod schedule;
mod store;
mod taps;
mod timesync;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context as _, bail};
use jiff::Timestamp;
use upnext_calendar::Fetcher;
use upnext_chime::{Notifier, PlayError, Player};
use upnext_config::Config;
use upnext_model::DeviceInfo;
use upnext_portal::{BRIGHTNESS_PATH, ETC_HOSTNAME_PATH, PROC_HOSTNAME_PATH};
use upnext_touch::Reader;

use crate::google::Linker;
use crate::render::{PAGE, ROTATION, Renderer};
use crate::store::Store;

const USAGE: &str = "\
usage: dashboard [options]
  --once                render one frame and exit
  --chime               play the meeting chime and exit
  --config PATH         config.json (default /root/config.json)
  --fb PATH             framebuffer device (default /dev/fb0)
  --touch PATH          touchscreen input device (default /dev/input/event0)
  --portal ADDR         portal address (default 0.0.0.0:80)
  --google-client PATH  Google OAuth client; absent disables Google calendars
  --html-out PATH       also write the generated HTML here
  --frame-log           log every frame, not only the late ones
                        (or DASHBOARD_FRAME_LOG=1)";

struct Args {
    once: bool,
    chime: bool,
    config: PathBuf,
    fb: PathBuf,
    touch: PathBuf,
    /// :80 so that a phone's captive-portal probe (an HTTP GET on port 80)
    /// lands on the settings page.
    portal: String,
    google_client: PathBuf,
    html_out: Option<PathBuf>,
    frame_log: bool,
}

impl Args {
    /// Reads the arguments. `-name` and `--name`, `--name value` and
    /// `--name=value` are all accepted, as Go's flag package did, so the init
    /// scripts of the Go binary work unchanged.
    fn parse(args: impl IntoIterator<Item = String>) -> anyhow::Result<Args> {
        let mut a = Args {
            once: false,
            chime: false,
            config: "/root/config.json".into(),
            fb: "/dev/fb0".into(),
            touch: "/dev/input/event0".into(),
            portal: "0.0.0.0:80".into(),
            google_client: google::CLIENT_FILE.into(),
            html_out: None,
            // From the environment, so that `export` in
            // /etc/default/dashboard sets it without an init script edit.
            frame_log: std::env::var("DASHBOARD_FRAME_LOG").is_ok_and(|v| v == "1"),
        };
        let mut it = args.into_iter();
        while let Some(arg) = it.next() {
            let flag = arg.trim_start_matches('-');
            if flag.len() == arg.len() {
                bail!("unexpected argument {arg:?}\n{USAGE}");
            }
            let (name, inline) = match flag.split_once('=') {
                Some((n, v)) => (n, Some(v.to_owned())),
                None => (flag, None),
            };
            let mut value = || {
                inline
                    .clone()
                    .or_else(|| it.next())
                    .with_context(|| format!("--{name} needs a value"))
            };
            match name {
                "once" => a.once = true,
                "chime" => a.chime = true,
                "frame-log" => a.frame_log = true,
                "config" => a.config = value()?.into(),
                "fb" => a.fb = value()?.into(),
                "touch" => a.touch = value()?.into(),
                "portal" => {
                    let v = value()?;
                    // Go's ":80" form.
                    a.portal = if v.starts_with(':') {
                        format!("0.0.0.0{v}")
                    } else {
                        v
                    };
                }
                "google-client" => a.google_client = value()?.into(),
                "html-out" => a.html_out = Some(value()?.into()),
                "h" | "help" => {
                    println!("{USAGE}");
                    std::process::exit(0);
                }
                _ => bail!("unknown flag {arg:?}\n{USAGE}"),
            }
        }
        Ok(a)
    }
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                // omnidoc warns about the same unsupported CSS (rounded
                // borders with several colours) about 20 times a frame; at a
                // frame a minute that fills /root. `omnidoc` matches every
                // omnidoc_* target (a prefix match). RUST_LOG overrides it.
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info,omnidoc=error")),
        )
        .with_ansi(false)
        .init();
    if let Err(e) = run() {
        tracing::error!("{e:#}");
        std::process::exit(1);
    }
}

fn run() -> anyhow::Result<()> {
    let args = Args::parse(std::env::args().skip(1))?;

    // A way to hear the chime without waiting for a meeting, and without
    // touching the running service.
    if args.chime {
        return Player::default().play().context("chime");
    }

    let cfg = Config::load(&args.config)?;

    // Check the geometry once: a mismatch is a misconfiguration, and every
    // frame would fail on it.
    let want = ROTATION.apply(PAGE);
    let fb_size = upnext_fb::geometry(&args.fb).unwrap_or_else(|e| {
        tracing::warn!(error = %e, fallback = %want, "framebuffer geometry unknown");
        want
    });
    if fb_size != want {
        bail!("framebuffer is {fb_size}, not {want} for a {PAGE} page rotated {ROTATION}");
    }

    let store = Arc::new(Store::new(cfg, &args.config));
    let wifi = Arc::new(upnext_wifi::Client::board());
    let mut renderer = Renderer::new(
        Arc::clone(&store),
        Arc::clone(&wifi),
        args.fb.clone(),
        fb_size,
    );
    renderer.html_out = args.html_out.clone();
    renderer.frame_log = args.frame_log;

    let fetcher = Fetcher::new(
        ureq::AgentBuilder::new()
            .timeout(fetch::CALENDAR_TIMEOUT)
            .build(),
    );
    // One linker for the fetch and the portal; see google.rs.
    let google = match Linker::load(&args.google_client) {
        Ok(g) => g.map(Arc::new),
        Err(e) => {
            tracing::warn!(error = format!("{e:#}"), "google calendars disabled");
            None
        }
    };

    if args.once {
        fetch::calendars(&store, &fetcher, google.as_deref());
        fetch::weather(&store);
        return match renderer.render(None) {
            Some(_) => Ok(()),
            None => bail!("render failed"),
        };
    }

    startup_settings(&store.config());

    renderer.portal = start_portal(&args.portal, &store, &wifi, google.as_ref())
        .inspect_err(|e| tracing::error!(error = format!("{e:#}"), "portal not started"))
        .ok();
    let renderer = Arc::new(renderer);

    // One frame before the fetch, so the panel says "Fetching..." and does
    // not stay on the last boot's frame. Then one fetch before the loops,
    // so the first data frame is real and the panel never claims "No more
    // events today" before it asked.
    renderer.render(None);
    fetch::calendars(&store, &fetcher, google.as_deref());
    fetch::weather(&store);
    renderer.render(None);

    spawn_fetch_loops(&store, fetcher, google);
    spawn_touch(&args.touch, &renderer, &wifi);
    spawn("chime", {
        let store = Arc::clone(&store);
        move || chime_loop(&store)
    });
    spawn("timesync", || {
        timesync::sync_loop(&timesync::Exec, timesync::HOSTS, timesync::SYNC_INTERVAL)
    });

    let mut lead = schedule::INITIAL_LEAD;
    loop {
        let (target, wait) = schedule::next_frame(Timestamp::now(), lead);
        if !wait.is_zero() {
            // Woken early by a save or a fetch: draw the present. Then work
            // the target out again: the sleep counts real time and the target
            // is wall-clock time, so a clock set during the sleep leaves an
            // old target minutes wrong.
            if store.wait_render(wait) {
                renderer.render(None);
            }
            continue;
        }
        if let Some(d) = renderer.render(Some(target)) {
            lead = schedule::lead_for(d);
        }
    }
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) {
    if let Err(e) = thread::Builder::new().name(name.to_owned()).spawn(f) {
        tracing::error!(error = %e, thread = name, "cannot start thread");
    }
}

/// Settings that the board applies at boot. The brightness: an explicit 0
/// ("panel off") must survive a reboot like any other value. The hostname:
/// a reflash restores the image's /etc/hostname while config.json survives,
/// and without this the board would answer as "luckfox" again.
fn startup_settings(cfg: &Config) {
    upnext_portal::apply_brightness(Path::new(BRIGHTNESS_PATH), cfg.brightness());
    if !cfg.device.hostname.is_empty()
        && let Err(e) = upnext_portal::apply_hostname(
            Path::new(ETC_HOSTNAME_PATH),
            Path::new(PROC_HOSTNAME_PATH),
            &cfg.device.hostname,
        )
    {
        tracing::warn!(error = %e, "cannot apply the hostname");
    }
}

/// Starts the portal on its threads. A portal that cannot start is logged:
/// a panel without a settings page is better than no panel.
fn start_portal(
    addr: &str,
    store: &Arc<Store>,
    wifi: &Arc<upnext_wifi::Client<upnext_wifi::ExecRunner>>,
    google: Option<&Arc<Linker>>,
) -> anyhow::Result<upnext_portal::Server> {
    let mut builder = upnext_portal::Server::builder(Arc::clone(store) as _)
        .wifi(Arc::clone(wifi) as _)
        .mac(wifi.mac());
    if let Some(linker) = google {
        builder = builder.google(Arc::new(portal_glue::PortalGoogle {
            linker: Arc::clone(linker),
            fetcher: Fetcher::new(
                ureq::AgentBuilder::new()
                    .timeout(Duration::from_secs(10))
                    .build(),
            ),
        }));
    }
    let server = builder.build()?;
    let listener = server.bind(addr)?;
    spawn("portal", move || listener.run());
    Ok(server)
}

fn spawn_fetch_loops(store: &Arc<Store>, fetcher: Fetcher, google: Option<Arc<Linker>>) {
    let first_calendar = fetch::calendar_interval(&store.config());
    let first_weather = fetch::weather_interval(&store.config());
    spawn("calendar", {
        let store = Arc::clone(store);
        move || {
            // The first round was just done. The wait is on the wake, so a
            // portal save during it is not lost.
            store.wait_calendar(first_calendar);
            fetch::run_loop(
                &store,
                fetch::calendar_interval,
                || fetch::calendars(&store, &fetcher, google.as_deref()),
                |d| {
                    store.wait_calendar(d);
                },
            )
        }
    });
    spawn("weather", {
        let store = Arc::clone(store);
        move || {
            thread::sleep(first_weather);
            fetch::run_loop(
                &store,
                fetch::weather_interval,
                || fetch::weather(&store),
                thread::sleep,
            )
        }
    });
}

/// Taps open the sheets. A missing input device is logged and the panel
/// runs on as a display.
fn spawn_touch(
    dev: &Path,
    renderer: &Arc<Renderer>,
    wifi: &Arc<upnext_wifi::Client<upnext_wifi::ExecRunner>>,
) {
    let reader = Reader::new(
        upnext_touch::Rotation::Deg270,
        f64::from(PAGE.height),
        f64::from(PAGE.width),
    );
    let taps_rx = match reader.spawn(dev) {
        Ok(rx) => rx,
        Err(e) => {
            tracing::warn!(error = %e, device = %dev.display(), "taps disabled");
            return;
        }
    };
    let renderer = Arc::clone(renderer);
    let wifi = Arc::clone(wifi);
    spawn("taps", move || {
        let store = Arc::clone(&renderer.store);
        let mut taps = taps::Taps::new(|| device_info(&store, &wifi));
        let publish = |taps: &taps::Taps<_>| {
            renderer.set_dialog(taps.dialog().cloned());
            renderer.render(None);
        };
        loop {
            match taps_rx.recv_timeout(Duration::from_secs(1)) {
                Ok(tap) => {
                    // Only the agenda geometry is needed to hit-test.
                    let cfg = store.config();
                    let snap = store.snapshot();
                    let vm = upnext_model::build(
                        Timestamp::now(),
                        &cfg,
                        &snap.events,
                        None,
                        Vec::new(),
                        None,
                    );
                    if taps.tap(&vm, &cfg, &store, tap.x, tap.y) {
                        publish(&taps);
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if taps.expire(Instant::now()) {
                        publish(&taps);
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    tracing::warn!("touch reader stopped; taps disabled");
                    return;
                }
            }
        }
    });
}

/// What the device sheet shows, read when it opens.
fn device_info(store: &Store, wifi: &upnext_wifi::Client<upnext_wifi::ExecRunner>) -> DeviceInfo {
    let mac = wifi.mac();
    let mut info = DeviceInfo {
        hostname: std::fs::read_to_string(PROC_HOSTNAME_PATH)
            .map(|s| s.trim().to_owned())
            .unwrap_or_default(),
        password: mac
            .as_deref()
            .and_then(upnext_wifi::default_password)
            .unwrap_or_default(),
        password_is_custom: !store.config().portal.password_hash.is_empty(),
        ..Default::default()
    };
    match wifi.status() {
        Ok(s) => {
            info.ip = s.ip.map(|ip| ip.to_string()).unwrap_or_default();
            info.ssid = s.ssid.unwrap_or_default();
        }
        Err(e) => tracing::warn!(error = %e, "device sheet: wifi status"),
    }
    info
}

/// Rings the speaker when a timed, unmuted event starts. It sleeps to the
/// next start, so the chime does not wait for a frame. Without a sound card
/// `play` returns `NoCard` at once and nothing is logged.
fn chime_loop(store: &Store) -> ! {
    let mut notifier = Notifier::new(Timestamp::now());
    let player = Player::default();
    loop {
        let cfg = store.config();
        // A hidden event does not ring: a mute means "not for me".
        let visible: Vec<_> = store
            .snapshot()
            .events
            .iter()
            .filter(|e| !cfg.is_muted(&e.key()))
            .cloned()
            .collect();
        if cfg.sound.chime_enabled() {
            // Played on this thread: play takes ~1.5 s, and an event that
            // starts during it is still in the grace when the loop returns.
            for e in notifier.due(&visible, Timestamp::now()) {
                match player.play() {
                    Ok(()) => {}
                    Err(PlayError::NoCard) => break,
                    Err(err) => {
                        tracing::warn!(error = %fetch::chain(&err), event = %e.title, "chime failed");
                        break;
                    }
                }
            }
        }
        thread::sleep(schedule::chime_wait(&visible, Timestamp::now()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> anyhow::Result<Args> {
        Args::parse(args.iter().map(ToString::to_string))
    }

    #[test]
    fn go_and_gnu_flag_forms_are_accepted() {
        let a = parse(&[
            "-config",
            "/c.json",
            "--fb=/dev/fb1",
            "--once",
            "-portal",
            ":8080",
        ])
        .unwrap();
        assert_eq!(a.config, Path::new("/c.json"));
        assert_eq!(a.fb, Path::new("/dev/fb1"));
        assert!(a.once);
        assert_eq!(a.portal, "0.0.0.0:8080");
    }

    #[test]
    fn bad_arguments_are_errors() {
        assert!(parse(&["--nope"]).is_err());
        assert!(parse(&["--config"]).is_err());
        assert!(parse(&["stray"]).is_err());
    }
}
