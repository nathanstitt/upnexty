//! Handler tests, ported from the Go package's server, google and sample
//! tests. They call [`Server::handle`] directly; one test goes over a socket.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::{Duration, Instant};
use std::{fs, thread};

use upnext_config::{CalendarSource, Config, MutedEvent, SourceKind};
use upnext_wifi::{Client, Paths, RunError, Runner};

use crate::auth::hash_password;
use crate::handlers::valid_hex_color;
use crate::*;

const MAC: &str = "54:01:4a:4c:1b:fd";

// ---------------------------------------------------------------- fakes

/// Mirrors the dashboard's store: copy, change, save, install, under one
/// lock, so the concurrent-save test sees the same guarantee.
#[derive(Default)]
struct FakeStore {
    cfg: Mutex<Arc<Config>>,
    path: Option<PathBuf>,
    refetched: AtomicUsize,
    renders: AtomicUsize,
}

impl FakeStore {
    fn set(&self, c: Config) {
        *self.cfg.lock().unwrap() = Arc::new(c);
    }
}

impl ConfigStore for FakeStore {
    fn config(&self) -> Arc<Config> {
        Arc::clone(&self.cfg.lock().unwrap())
    }

    fn update(&self, mutate: &mut dyn FnMut(&mut Config)) -> Result<(), upnext_config::Error> {
        let mut cur = self.cfg.lock().unwrap();
        let mut next = Config::clone(&cur);
        mutate(&mut next);
        if let Some(p) = &self.path {
            next.save(p)?;
        }
        *cur = Arc::new(next);
        Ok(())
    }

    fn refetch_calendars(&self) {
        self.refetched.fetch_add(1, Ordering::SeqCst);
    }

    fn request_render(&self) {
        self.renders.fetch_add(1, Ordering::SeqCst);
    }
}

/// A gate a fake holds a call at until the test opens it.
#[derive(Clone, Default)]
struct Gate(Arc<(Mutex<bool>, Condvar)>);

impl Gate {
    fn open(&self) {
        *self.0.0.lock().unwrap() = true;
        self.0.1.notify_all();
    }

    fn wait(&self) {
        let mut open = self.0.0.lock().unwrap();
        while !*open {
            open = self.0.1.wait(open).unwrap();
        }
    }
}

/// Fails `S99wlan0 restart`, the step after the supplicant config is
/// written, and reports each call.
struct FailRunner(Mutex<mpsc::Sender<String>>);

impl Runner for FailRunner {
    fn run(&self, program: &str, _args: &[&str]) -> Result<String, RunError> {
        let _ = self.0.lock().unwrap().send(program.to_owned());
        if program == "/etc/init.d/S99wlan0" {
            return Err(RunError::Failed {
                program: program.into(),
                status: "exit status: 1".into(),
                output: "simulated restart failure".into(),
            });
        }
        Ok(String::new())
    }
}

/// Holds `S99wlan0 restart` until the gate opens, and reports when it starts.
struct BlockingRunner {
    gate: Gate,
    started: Mutex<mpsc::Sender<()>>,
}

impl Runner for BlockingRunner {
    fn run(&self, program: &str, _args: &[&str]) -> Result<String, RunError> {
        if program == "/etc/init.d/S99wlan0" {
            let _ = self.started.lock().unwrap().send(());
            self.gate.wait();
        }
        Ok(String::new())
    }
}

/// A linker whose every step the test controls.
#[derive(Default)]
struct FakeLinker {
    start_err: Option<String>,
    code: PairingCode,
    /// Holds the wait until opened; `None` returns at once.
    gate: Option<Gate>,
    account: String,
    await_err: Option<String>,
    accounts: Vec<String>,
    calendars: Vec<GoogleCalendar>,
    calendars_err: Option<String>,
    starts: AtomicUsize,
    disconnected: Mutex<Vec<String>>,
}

struct FakePending {
    gate: Option<Gate>,
    result: Result<String, String>,
}

impl PendingPairing for FakePending {
    fn wait(self: Box<Self>) -> Result<String, BoxError> {
        if let Some(g) = &self.gate {
            g.wait();
        }
        self.result.map_err(Into::into)
    }
}

impl GoogleLinker for FakeLinker {
    fn start_device_flow(&self) -> Result<(PairingCode, Box<dyn PendingPairing>), BoxError> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        if let Some(e) = &self.start_err {
            return Err(e.clone().into());
        }
        let result = match &self.await_err {
            Some(e) => Err(e.clone()),
            None => Ok(self.account.clone()),
        };
        Ok((
            self.code.clone(),
            Box::new(FakePending {
                gate: self.gate.clone(),
                result,
            }),
        ))
    }

    fn calendars(&self, _account: &str) -> Result<Vec<GoogleCalendar>, BoxError> {
        match &self.calendars_err {
            Some(e) => Err(e.clone().into()),
            None => Ok(self.calendars.clone()),
        }
    }

    fn accounts(&self) -> Result<Vec<String>, BoxError> {
        Ok(self.accounts.clone())
    }

    fn disconnect(&self, account: &str) -> Result<(), BoxError> {
        self.disconnected.lock().unwrap().push(account.to_owned());
        Ok(())
    }
}

// ---------------------------------------------------------------- helpers

struct Fixture {
    store: Arc<FakeStore>,
    dir: tempfile::TempDir,
}

impl Fixture {
    fn config_path(&self) -> PathBuf {
        self.dir.path().join("config.json")
    }

    fn paths(&self) -> SystemPaths {
        SystemPaths {
            etc_hostname: self.dir.path().join("etc_hostname"),
            proc_hostname: self.dir.path().join("proc_hostname"),
            brightness: self.dir.path().join("brightness"),
        }
    }

    fn builder(&self) -> Builder {
        Server::builder(self.store.clone() as Arc<dyn ConfigStore>)
            .mac(Some(MAC.to_owned()))
            .paths(self.paths())
    }

    fn server(&self) -> Server {
        self.builder().build().unwrap()
    }

    fn wifi_paths(&self) -> Paths {
        Paths {
            supplicant_conf: self.dir.path().join("wpa_supplicant.conf"),
            hostapd_conf: self.dir.path().join("hostapd.conf"),
            dnsmasq_conf: self.dir.path().join("dnsmasq.conf"),
            sysfs_net: self.dir.path().join("net"),
        }
    }
}

/// The Go tests' starting config: Chicago, brightness 200, one feed.
fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Config::default();
    c.location.timezone = "America/Chicago".into();
    c.display.brightness = Some(200);
    c.calendars = vec![ical("Work", "#4f9cff", "https://example.com/w.ics")];
    let store = Arc::new(FakeStore {
        cfg: Mutex::new(Arc::new(c)),
        path: Some(dir.path().join("config.json")),
        ..FakeStore::default()
    });
    Fixture { store, dir }
}

fn ical(name: &str, color: &str, url: &str) -> CalendarSource {
    CalendarSource {
        name: name.into(),
        color: color.into(),
        url: url.into(),
        ..CalendarSource::default()
    }
}

fn google(name: &str, color: &str, cal_id: &str, account: &str) -> CalendarSource {
    CalendarSource {
        name: name.into(),
        color: color.into(),
        kind: SourceKind::Google,
        cal_id: cal_id.into(),
        account: account.into(),
        ..CalendarSource::default()
    }
}

fn config_with(calendars: Vec<CalendarSource>) -> Config {
    Config {
        calendars,
        ..Config::default()
    }
}

/// A session cookie as a logged-in browser holds it.
fn session(s: &Server, hash: &str) -> String {
    format!(
        "{SESSION_COOKIE}={}",
        s.inner.sessions.token(hash, Some(MAC))
    )
}

fn get(s: &Server, path: &str) -> Response {
    s.handle(&Request::new(Method::Get, path))
}

fn get_authed(s: &Server, path: &str) -> Response {
    s.handle(&Request::new(Method::Get, path).with_header("Cookie", &session(s, "")))
}

fn post(s: &Server, path: &str, form: &str) -> Response {
    s.handle(&Request::new(Method::Post, path).with_form(form))
}

fn post_authed(s: &Server, path: &str, form: &str) -> Response {
    s.handle(
        &Request::new(Method::Post, path)
            .with_form(form)
            .with_header("Cookie", &session(s, "")),
    )
}

fn wait_for(cond: impl Fn() -> bool, msg: &str) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if cond() {
            return;
        }
        thread::sleep(Duration::from_millis(5));
    }
    panic!("{msg}");
}

fn set_cookie(r: &Response) -> Option<&str> {
    r.header("Set-Cookie")
}

fn is_login(r: &Response) -> bool {
    r.body_text().contains(r#"action="/login""#)
}

fn is_settings(r: &Response) -> bool {
    r.body_text().contains("save/calendars")
}

// ---------------------------------------------------------------- auth

/// The login form, not a 401: a captive-portal sheet shows a 401 body as an
/// error page, which is what made Basic auth show up blank there.
#[test]
fn unauthenticated_gets_login_page() {
    let f = fixture();
    let r = get(&f.server(), "/");
    assert_eq!(r.status, 200);
    assert!(r.header("WWW-Authenticate").is_none());
    assert!(is_login(&r));
    assert!(r.body_text().contains("device_password"));
    assert!(!is_settings(&r), "settings served without a session");
}

/// The login page is served to anyone on the network, so it must not carry
/// the default password. The Go page put it in the placeholder.
#[test]
fn login_page_does_not_show_the_default_password() {
    let f = fixture();
    let body = get(&f.server(), "/").body_text();
    assert!(
        !body.contains("4c1bfd"),
        "default password on the login page"
    );
    assert!(body.contains("The password is shown on the panel."));
}

#[test]
fn mac_password_session_authenticates() {
    let f = fixture();
    let r = get_authed(&f.server(), "/");
    assert_eq!(r.status, 200);
    assert!(is_settings(&r));
}

#[test]
fn bogus_session_cookie_rejected() {
    let f = fixture();
    let s = f.server();
    let r = s.handle(
        &Request::new(Method::Get, "/").with_header("Cookie", &format!("{SESSION_COOKIE}=bogus")),
    );
    assert!(is_login(&r));
    assert!(!is_settings(&r));
}

/// A cookie from another process (another secret) is not a session: the
/// secret is per process, so a restart logs everyone out.
#[test]
fn session_from_another_process_rejected() {
    let f = fixture();
    let cookie = session(&f.server(), "");
    let r = f
        .server()
        .handle(&Request::new(Method::Get, "/").with_header("Cookie", &cookie));
    assert!(is_login(&r));
}

#[test]
fn save_password_disables_mac_default_and_old_sessions() {
    let f = fixture();
    let s = f.server();
    assert_eq!(
        post_authed(&s, "/save/password", "password=newpassword").status,
        303
    );
    assert_eq!(
        f.store.config().portal.password_hash,
        hash_password("newpassword")
    );

    // The old session is bound to the old (empty) hash.
    let r = get_authed(&s, "/");
    assert!(
        !is_settings(&r),
        "a session from before the change still works"
    );
    assert!(is_login(&r));

    // The default no longer logs in; the new password does.
    let r = post(&s, "/login", "device_password=4c1bfd&next=/");
    assert!(is_login(&r));
    let r = s.handle(
        &Request::new(Method::Get, "/")
            .with_header("Cookie", &session(&s, &hash_password("newpassword"))),
    );
    assert!(is_settings(&r));
}

#[test]
fn save_password_rules() {
    let f = fixture();
    let s = f.server();
    assert_eq!(post_authed(&s, "/save/password", "password=").status, 303);
    assert_eq!(
        f.store.config().portal.password_hash,
        "",
        "blank keeps the current one"
    );
    let r = post_authed(&s, "/save/password", "password=12345");
    assert_eq!(r.status, 400);
    assert!(r.body_text().contains("at least 6"));
}

#[test]
fn login_sets_session_and_returns_to_next() {
    let f = fixture();
    let s = f.server();
    let r = post(&s, "/login", "device_password=4c1bfd&next=/save");
    assert_eq!(r.status, 303);
    assert_eq!(r.header("Location"), Some("/save"));
    let cookie = set_cookie(&r).expect("no session cookie");
    assert!(cookie.contains("HttpOnly"));
    assert!(cookie.contains("SameSite=Lax"));
    assert!(
        !cookie.contains("Secure"),
        "a Secure cookie is dropped on plain HTTP"
    );
    let value = cookie.split(';').next().unwrap();
    assert!(is_settings(&s.handle(
        &Request::new(Method::Get, "/").with_header("Cookie", value)
    )));
}

#[test]
fn login_with_wrong_password_says_so() {
    let f = fixture();
    let r = post(&f.server(), "/login", "device_password=nope&next=/");
    assert_eq!(r.status, 200);
    assert!(r.body_text().contains("not correct"));
    assert!(set_cookie(&r).is_none());
}

/// `next` must not send the user to another site; `//host` is another site
/// too (the Go check let it through).
#[test]
fn login_rejects_offsite_next() {
    let f = fixture();
    let s = f.server();
    for next in [
        "https://evil.example.com/x",
        "//evil.example.com/x",
        "/\\evil.example.com",
    ] {
        let r = post(&s, "/login", &format!("device_password=4c1bfd&next={next}"));
        assert_eq!(r.header("Location"), Some("/"), "next={next}");
    }
}

#[test]
fn logout_clears_session() {
    let f = fixture();
    let r = f.server().handle(&Request::new(Method::Post, "/logout"));
    assert_eq!(r.status, 303);
    let c = set_cookie(&r).expect("no cookie");
    assert!(c.starts_with(&format!("{SESSION_COOKIE}=;")));
    assert!(c.contains("Max-Age=0"));
}

#[test]
fn css_is_served_without_auth() {
    let f = fixture();
    let r = get(&f.server(), "/portal.css");
    assert_eq!(r.status, 200);
    assert!(r.header("Content-Type").unwrap().starts_with("text/css"));
    assert!(
        r.body_text().contains("#0b0d12"),
        "not the portal stylesheet"
    );
}

#[test]
fn unknown_post_is_405() {
    let f = fixture();
    assert_eq!(post_authed(&f.server(), "/nope", "").status, 405);
}

// ---------------------------------------------------------------- captive portal

/// A probe is answered with the page itself, 200 and real HTML: a redirect
/// or a 401 shows in the sheet as an empty page.
#[test]
fn captive_probes_serve_the_portal() {
    let f = fixture();
    let s = f.server();
    for p in [
        "/hotspot-detect.html",
        "/library/test/success.html",
        "/generate_204",
        "/gen_204",
        "/connecttest.txt",
        "/ncsi.txt",
        "/canonical.html",
        "/success.txt",
    ] {
        let r = get(&s, p);
        assert_eq!(r.status, 200, "{p}");
        assert!(
            r.header("Content-Type").unwrap().contains("text/html"),
            "{p}"
        );
        assert!(r.body_text().contains("<form"), "{p}: no form");
        // Without a session the sheet shows the login form.
        assert!(is_login(&r), "{p}");
        // With one, the settings.
        assert!(is_settings(&get_authed(&s, p)), "{p}");
    }
}

// ---------------------------------------------------------------- settings page

#[test]
fn settings_page_shows_current_values() {
    let f = fixture();
    let body = get_authed(&f.server(), "/").body_text();
    for want in [
        "America/Chicago",
        "Work",
        "https://example.com/w.ics",
        "upnext-1bfd",
    ] {
        assert!(body.contains(want), "missing {want}");
    }
    assert!(body.contains("Currently the device default: <span class=\"mono\">4c1bfd"));
}

#[test]
fn settings_page_escapes_values() {
    let f = fixture();
    let mut c = config_with(vec![ical(
        "<script>alert(1)</script>",
        "#4f9cff",
        "https://x/\"><script>",
    )]);
    c.muted.push(MutedEvent {
        key: "k\"><b>".into(),
        title: "<img src=x>".into(),
        start: None,
        end: None,
        muted_at: None,
    });
    f.store.set(c);
    let body = get_authed(&f.server(), "/").body_text();
    for bad in ["<script>", "\"><script>", "<img src=x>", "\"><b>"] {
        assert!(!body.contains(bad), "{bad} was not escaped");
    }
}

#[test]
fn settings_page_shows_live_hostname() {
    let f = fixture();
    fs::write(f.paths().proc_hostname, "luckfox").unwrap();
    assert!(
        get_authed(&f.server(), "/")
            .body_text()
            .contains(r#"placeholder="luckfox""#)
    );
}

#[test]
fn settings_lists_and_unmutes_hidden_events() {
    let f = fixture();
    let mut c = Config::clone(&f.store.config());
    c.muted.push(MutedEvent {
        key: "uid-1@2026-09-01T15:00:00Z".into(),
        title: "Standup".into(),
        start: None,
        end: None,
        muted_at: None,
    });
    f.store.set(c);
    let s = f.server();
    let body = get_authed(&s, "/").body_text();
    assert!(body.contains("Hidden events") && body.contains("Standup"));

    assert_eq!(post_authed(&s, "/unmute", "key=").status, 400);
    let r = post_authed(&s, "/unmute", "key=uid-1%402026-09-01T15%3A00%3A00Z");
    assert_eq!(r.status, 303);
    assert!(f.store.config().muted.is_empty());
}

// ---------------------------------------------------------------- display, place

#[test]
fn save_display_updates_config_disk_and_backlight() {
    let f = fixture();
    let s = f.server();
    let r = post_authed(
        &s,
        "/save/display",
        "brightness=90&clock_24h=on&temperature=celsius",
    );
    assert_eq!(r.status, 303, "post-redirect-get");
    let got = f.store.config();
    assert_eq!(got.brightness(), 90);
    assert!(got.units.clock_24h);
    assert_eq!(
        got.units.temperature,
        upnext_config::TemperatureUnit::Celsius
    );
    // On disk too: a reboot would lose it otherwise.
    assert_eq!(Config::load(f.config_path()).unwrap().brightness(), 90);
    assert_eq!(fs::read_to_string(f.paths().brightness).unwrap(), "90");
    assert!(
        f.store.renders.load(Ordering::SeqCst) > 0,
        "no render requested"
    );
}

#[test]
fn save_display_rejects_invalid_brightness() {
    let f = fixture();
    let s = f.server();
    for v in ["abc", "256", "-1", ""] {
        let r = post_authed(&s, "/save/display", &format!("brightness={v}"));
        assert_eq!(r.status, 400, "{v:?}");
    }
    assert_eq!(
        f.store.config().brightness(),
        200,
        "invalid input changed the config"
    );
}

#[test]
fn save_place_validates() {
    let f = fixture();
    let s = f.server();
    for form in [
        "latitude=10&longitude=20&timezone=Not/AZone",
        "latitude=10&longitude=20&timezone=",
        "latitude=91&longitude=20&timezone=UTC",
        "latitude=10&longitude=-181&timezone=UTC",
        // parse() accepts NaN, and NaN passes a `< -90 || > 90` check; the
        // Go handler stored it.
        "latitude=NaN&longitude=20&timezone=UTC",
        "latitude=10&longitude=inf&timezone=UTC",
    ] {
        assert_eq!(post_authed(&s, "/save/place", form).status, 400, "{form}");
    }
    assert_eq!(f.store.config().location.timezone, "America/Chicago");

    let r = post_authed(
        &s,
        "/save/place",
        "latitude=+41.88&longitude=-87.63&timezone=Europe%2FBerlin",
    );
    assert_eq!(r.status, 303);
    let loc = f.store.config().location.clone();
    assert_eq!((loc.latitude, loc.longitude), (41.88, -87.63));
    assert_eq!(loc.timezone, "Europe/Berlin");
}

// ---------------------------------------------------------------- calendars

#[test]
fn save_calendars_preserves_colors_on_delete() {
    let f = fixture();
    f.store.set(config_with(vec![
        ical("A", "#4f9cff", "https://example.com/a.ics"),
        ical("B", "#8b97ab", "https://example.com/b.ics"),
        ical("C", "#e8ecf3", "https://example.com/c.ics"),
    ]));
    let r = post_authed(
        &f.server(),
        "/save/calendars",
        "name=&url=&name=B&url=https://example.com/b.ics&name=C&url=https://example.com/c.ics",
    );
    assert_eq!(r.status, 303);
    assert_eq!(
        f.store.config().calendars,
        [
            ical("B", "#8b97ab", "https://example.com/b.ics"),
            ical("C", "#e8ecf3", "https://example.com/c.ics"),
        ]
    );
}

#[test]
fn save_calendars_new_feed_does_not_duplicate_color() {
    let f = fixture();
    f.store.set(config_with(vec![
        ical("A", "#4f9cff", "https://example.com/a.ics"),
        ical("B", "#8b97ab", "https://example.com/b.ics"),
        google("G", "#e8ecf3", "g@x.com", "g@x.com"),
    ]));
    let r = post_authed(
        &f.server(),
        "/save/calendars",
        "name=&url=&name=B&url=https://example.com/b.ics&name=D&url=https://example.com/d.ics",
    );
    assert_eq!(r.status, 303);
    let cals = f.store.config().calendars.clone();
    assert_eq!(cals.len(), 3);
    let mut colors: Vec<_> = cals.iter().map(|c| c.color.clone()).collect();
    colors.sort();
    colors.dedup();
    assert_eq!(colors.len(), 3, "a colour is used twice: {cals:?}");
}

#[test]
fn save_calendars_converts_webcal_and_names_blank_feeds() {
    let f = fixture();
    let s = f.server();
    let r = post_authed(
        &s,
        "/save/calendars",
        "name=&url=webcal%3A%2F%2Fexample.com%2Fwebcal%3A%2F%2Fx.ics",
    );
    assert_eq!(r.status, 303);
    let c = &f.store.config().calendars[0];
    assert_eq!(
        c.url, "https://example.com/webcal://x.ics",
        "only the scheme changes"
    );
    assert_eq!(c.name, "Calendar");

    let r = post_authed(&s, "/save/calendars", "name=X&url=ftp%3A%2F%2Fexample.com");
    assert_eq!(r.status, 400);
}

#[test]
fn save_calendars_triggers_a_refetch() {
    let f = fixture();
    let r = post_authed(
        &f.server(),
        "/save/calendars",
        "name=Work&url=https%3A%2F%2Fexample.com%2Fnew.ics",
    );
    assert_eq!(r.status, 303);
    assert_eq!(
        f.store.config().calendars[0].url,
        "https://example.com/new.ics"
    );
    assert_eq!(f.store.refetched.load(Ordering::SeqCst), 1);
}

/// The form rebuilds the list from its url fields, and a Google source has
/// no URL: saving any change on the form would drop every Google calendar.
#[test]
fn save_calendars_preserves_google_sources() {
    let f = fixture();
    f.store.set(config_with(vec![
        ical("Legacy", "#111111", "https://example.com/a.ics"),
        google("Mine", "#222222", "me@x.com", "me@x.com"),
    ]));
    let r = post_authed(
        &f.server(),
        "/save/calendars",
        "name=Renamed&url=https%3A%2F%2Fexample.com%2Fa.ics",
    );
    assert_eq!(r.status, 303);
    let got: Vec<_> = f
        .store
        .config()
        .calendars
        .iter()
        .map(|c| (c.name.clone(), c.kind))
        .collect();
    assert_eq!(
        got,
        [
            ("Renamed".to_owned(), SourceKind::Ical),
            ("Mine".to_owned(), SourceKind::Google)
        ]
    );
}

/// A Google source has no URL to edit; shown as a feed row it would invite
/// someone to type an address over it.
#[test]
fn settings_renders_only_ical_feeds_as_rows() {
    let f = fixture();
    f.store.set(config_with(vec![
        ical("Legacy", "", "https://example.com/a.ics"),
        google("GoogleOne", "", "me@x.com", "me@x.com"),
    ]));
    let body = get_authed(&f.server(), "/").body_text();
    assert!(body.contains("https://example.com/a.ics"));
    assert!(!body.contains(r#"value="GoogleOne""#));
}

/// Two saves of different sections at once: both must survive, in memory
/// and on disk. The Go reproduction lost one every run before Update.
#[test]
fn concurrent_saves_to_different_sections_both_survive() {
    for i in 0..40 {
        let f = fixture();
        let s = f.server();
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let handles: Vec<_> = [
            ("/save/wifi", "ssid=NewNetwork&password=hunter22"),
            ("/save/display", "brightness=42"),
        ]
        .into_iter()
        .map(|(path, form)| {
            let (s, b) = (s.clone(), Arc::clone(&barrier));
            thread::spawn(move || {
                b.wait();
                post_authed(&s, path, form)
            })
        })
        .collect();
        for h in handles {
            h.join().unwrap();
        }
        let got = f.store.config();
        assert_eq!(got.wifi.ssid, "NewNetwork", "iteration {i}: lost update");
        assert_eq!(got.brightness(), 42, "iteration {i}: lost update");
        let saved = Config::load(f.config_path()).unwrap();
        assert_eq!(
            (saved.wifi.ssid.as_str(), saved.brightness()),
            ("NewNetwork", 42),
            "iteration {i}"
        );
    }
}

// ---------------------------------------------------------------- hostname

fn post_hostname(s: &Server, value: &str) -> Response {
    let enc: String = value
        .bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'.' | b'_' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect();
    post_authed(s, "/save/hostname", &format!("hostname={enc}"))
}

/// The name must reach the config (survives a reflash), /etc (survives a
/// reboot) and the kernel (true now).
#[test]
fn save_hostname_writes_config_and_system() {
    let f = fixture();
    let s = f.server();
    assert_eq!(post_hostname(&s, "upnext-panel").status, 303);
    assert_eq!(f.store.config().device.hostname, "upnext-panel");
    assert_eq!(
        Config::load(f.config_path()).unwrap().device.hostname,
        "upnext-panel"
    );
    assert_eq!(
        fs::read_to_string(f.paths().etc_hostname).unwrap(),
        "upnext-panel\n"
    );
    assert_eq!(
        fs::read_to_string(f.paths().proc_hostname).unwrap(),
        "upnext-panel"
    );
}

#[test]
fn save_hostname_normalizes() {
    let f = fixture();
    let s = f.server();
    assert_eq!(post_hostname(&s, "  UpNext-Panel  ").status, 303);
    assert_eq!(f.store.config().device.hostname, "upnext-panel");
    assert_eq!(
        fs::read_to_string(f.paths().proc_hostname).unwrap(),
        "upnext-panel"
    );
}

/// A name the kernel takes but DNS does not is refused where the person who
/// typed it can see why; the DHCP server would drop it silently.
#[test]
fn save_hostname_rejects_invalid() {
    let long = "a".repeat(64);
    for value in [
        "",
        "up next",
        "up_next",
        "upnext.local",
        "-upnext",
        "upnext-",
        long.as_str(),
    ] {
        let f = fixture();
        let s = f.server();
        let r = post_hostname(&s, value);
        assert_eq!(r.status, 400, "{value:?}");
        assert!(r.body_text().contains("Hostname"), "{value:?}: no sentence");
        assert_eq!(f.store.config().device.hostname, "");
        assert!(!f.paths().etc_hostname.exists(), "{value:?}: /etc written");
        assert!(
            !f.paths().proc_hostname.exists(),
            "{value:?}: /proc written"
        );
    }
}

/// A hostname that did not apply looks exactly like one that did, so it is
/// reported; the config keeps it for the next boot.
#[test]
fn save_hostname_surfaces_apply_failure() {
    let f = fixture();
    let blocked = f.dir.path().join("notadir");
    fs::write(&blocked, "x").unwrap();
    let s = f
        .builder()
        .paths(SystemPaths {
            etc_hostname: blocked.join("hostname"),
            ..f.paths()
        })
        .build()
        .unwrap();
    let r = post_hostname(&s, "upnext-panel");
    assert_eq!(r.status, 500);
    assert_eq!(f.store.config().device.hostname, "upnext-panel");
    assert!(r.body_text().contains("reboot"));
}

// ---------------------------------------------------------------- wifi

/// The pending page, not a redirect to the form: the connect tears down the
/// AP this browser is on, so this is the last page it loads.
#[test]
fn save_wifi_shows_pending_page() {
    let f = fixture();
    let r = post_authed(&f.server(), "/save/wifi", "ssid=HomeNet&password=hunter22");
    assert_eq!(r.status, 200);
    let body = r.body_text();
    assert!(body.contains("Update pending"));
    assert!(body.contains("HomeNet"));
    assert!(
        body.contains("stop responding"),
        "no warning that the page will drop"
    );
    assert!(body.contains("upnext-1bfd"));
    let cfg = f.store.config();
    assert_eq!(
        (cfg.wifi.ssid.as_str(), cfg.wifi.password.as_str()),
        ("HomeNet", "hunter22")
    );
}

/// The phone's flow: the sheet has no cookie, so the form carries the device
/// password. It must log in, set the session and save, all at once.
#[test]
fn save_wifi_from_sheet_with_inline_password() {
    let f = fixture();
    let r = post(
        &f.server(),
        "/save/wifi",
        "ssid=HomeNet&password=hunter22&device_password=4c1bfd",
    );
    assert_eq!(r.status, 200);
    assert!(r.body_text().contains("Update pending"));
    assert!(set_cookie(&r).is_some_and(|c| c.starts_with(SESSION_COOKIE)));
    assert_eq!(f.store.config().wifi.ssid, "HomeNet");
}

#[test]
fn save_wifi_rejects_wrong_device_password() {
    let f = fixture();
    let r = post(
        &f.server(),
        "/save/wifi",
        "ssid=HomeNet&device_password=wrong",
    );
    assert_eq!(r.status, 200, "a 401 body shows blank in the sheet");
    assert!(r.body_text().contains("not correct"));
    assert!(is_login(&r));
    assert_eq!(f.store.config().wifi.ssid, "");
}

#[test]
fn save_wifi_keeps_password_when_blank_and_does_not_trim() {
    let f = fixture();
    let s = f.server();
    post_authed(&s, "/save/wifi", "ssid=Home&password=secret+pass+");
    assert_eq!(
        f.store.config().wifi.password,
        "secret pass ",
        "a passphrase was trimmed"
    );
    post_authed(&s, "/save/wifi", "ssid=+Home+&password=");
    let cfg = f.store.config();
    assert_eq!(cfg.wifi.ssid, " Home ", "an SSID was trimmed");
    assert_eq!(cfg.wifi.password, "secret pass ");
}

/// A password the supplicant refuses is not saved: it would fail again at
/// every boot.
#[test]
fn save_wifi_refuses_bad_credentials() {
    let f = fixture();
    let s = f.server();
    assert_eq!(
        post_authed(&s, "/save/wifi", "ssid=+&password=x").status,
        400
    );
    let r = post_authed(&s, "/save/wifi", "ssid=Home&password=short");
    assert_eq!(r.status, 400);
    assert!(
        r.body_text()
            .contains("Password must be 8 to 63 characters.")
    );
    assert_eq!(f.store.config().wifi.ssid, "");
}

#[test]
fn save_wifi_surfaces_connect_failure() {
    let f = fixture();
    let (tx, rx) = mpsc::channel();
    let wifi = Client::new(FailRunner(Mutex::new(tx)), f.wifi_paths());
    let s = f.builder().wifi(Arc::new(wifi)).build().unwrap();

    let r = post_authed(&s, "/save/wifi", "ssid=BadNetwork&password=wrongpass");
    assert_eq!(r.status, 200, "the connect must not block the answer");
    // Wait for the connect thread to reach the restart.
    loop {
        let call = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("connect never ran");
        if call == "/etc/init.d/S99wlan0" {
            break;
        }
    }
    wait_for(
        || !s.inner.wifi_err.lock().unwrap().is_empty(),
        "the connect failure was never recorded",
    );
    let err = s.inner.wifi_err.lock().unwrap().clone();
    assert!(err.contains("BadNetwork"), "{err}");
    assert!(
        err.contains("simulated restart failure"),
        "no cause in {err}"
    );
    // And it reaches the page, not just the log.
    assert!(get_authed(&s, "/").body_text().contains("BadNetwork"));
    wait_for(|| s.connecting().is_none(), "connecting never cleared");
}

/// Two submits close together must not run two connects: concurrent
/// `S99wlan0 restart`s kill each other's supplicant. The second still saves.
#[test]
fn save_wifi_single_flights_connects() {
    let f = fixture();
    let gate = Gate::default();
    let (tx, started) = mpsc::channel();
    let runner = BlockingRunner {
        gate: gate.clone(),
        started: Mutex::new(tx),
    };
    let s = f
        .builder()
        .wifi(Arc::new(Client::new(runner, f.wifi_paths())))
        .build()
        .unwrap();

    assert_eq!(s.connecting(), None);
    assert_eq!(
        post_authed(&s, "/save/wifi", "ssid=First&password=password1").status,
        200
    );
    started
        .recv_timeout(Duration::from_secs(2))
        .expect("first connect never started");
    // The panel shows the attempt while it runs.
    assert_eq!(s.connecting().as_deref(), Some("First"));

    assert_eq!(
        post_authed(&s, "/save/wifi", "ssid=Second&password=password2").status,
        200
    );
    assert_eq!(
        f.store.config().wifi.ssid,
        "Second",
        "the second save was blocked"
    );

    gate.open();
    assert!(
        started.recv_timeout(Duration::from_millis(100)).is_err(),
        "a second connect ran"
    );
    wait_for(|| s.connecting().is_none(), "connecting never cleared");
}

// ---------------------------------------------------------------- google

fn device_code() -> PairingCode {
    PairingCode {
        user_code: "VSBR-DGFB".into(),
        verification_url: "https://www.google.com/device".into(),
    }
}

fn with_google(f: &Fixture, link: FakeLinker) -> (Server, Arc<FakeLinker>) {
    let link = Arc::new(link);
    let s = f.builder().google(link.clone()).build().unwrap();
    (s, link)
}

/// The code has to reach the panel: the browser that started the flow is
/// answered before the user picks up a phone.
#[test]
fn google_connect_publishes_code_for_the_panel() {
    let f = fixture();
    let gate = Gate::default();
    let (s, _) = with_google(
        &f,
        FakeLinker {
            code: device_code(),
            gate: Some(gate.clone()),
            account: "me@example.com".into(),
            ..FakeLinker::default()
        },
    );
    assert_eq!(s.pairing_code(), None);

    let r = post_authed(&s, "/google/connect", "");
    assert_eq!(r.status, 303, "the flow must not block the answer");
    assert_eq!(s.pairing_code(), Some(device_code()));

    // The page repeats the URL as a link in a new tab, so following it does
    // not lose the code.
    let body = get_authed(&s, "/").body_text();
    assert!(
        body.contains(r#"href="https://www.google.com/device" target="_blank" rel="noopener""#)
    );
    assert!(body.contains("VSBR-DGFB"));

    gate.open();
    wait_for(
        || s.pairing_code().is_none(),
        "the code stayed after the flow ended",
    );
}

/// A URL from Google goes into an href; one that is not http(s) must not.
#[test]
fn google_pairing_link_refuses_script_urls() {
    let f = fixture();
    let gate = Gate::default();
    let (s, _) = with_google(
        &f,
        FakeLinker {
            code: PairingCode {
                user_code: "AAAA".into(),
                verification_url: "javascript:alert(1)".into(),
            },
            gate: Some(gate.clone()),
            ..FakeLinker::default()
        },
    );
    post_authed(&s, "/google/connect", "");
    let body = get_authed(&s, "/").body_text();
    assert!(!body.contains(r#"href="javascript"#));
    assert!(body.contains(r##"href="#""##));
    gate.open();
}

/// A second press during a flow must not mint a second code.
#[test]
fn google_connect_single_flights() {
    let f = fixture();
    let gate = Gate::default();
    let (s, link) = with_google(
        &f,
        FakeLinker {
            code: device_code(),
            gate: Some(gate.clone()),
            ..FakeLinker::default()
        },
    );
    for _ in 0..3 {
        post_authed(&s, "/google/connect", "");
    }
    assert_eq!(link.starts.load(Ordering::SeqCst), 1);
    gate.open();
}

/// A failure to get a code is shown on the page the user is looking at, and
/// releases the flag, or no later attempt could run.
#[test]
fn google_connect_reports_start_failure_inline() {
    let f = fixture();
    let (s, _) = with_google(
        &f,
        FakeLinker {
            start_err: Some("no route to host".into()),
            ..FakeLinker::default()
        },
    );
    let r = post_authed(&s, "/google/connect", "");
    assert_ne!(r.status, 303);
    assert!(r.body_text().contains("no route to host"));
    assert!(
        !s.inner.pairing.load(Ordering::SeqCst),
        "pairing flag left set"
    );
}

#[test]
fn google_connect_reports_await_failure_on_next_load() {
    let f = fixture();
    let (s, _) = with_google(
        &f,
        FakeLinker {
            code: device_code(),
            await_err: Some("the sign-in code expired before it was used".into()),
            ..FakeLinker::default()
        },
    );
    post_authed(&s, "/google/connect", "");
    wait_for(
        || !s.inner.pairing.load(Ordering::SeqCst),
        "flow did not finish",
    );
    assert!(get_authed(&s, "/").body_text().contains("code expired"));
}

/// Connecting must leave the panel fetching something: the primary calendar
/// is adopted when the token lands, once.
#[test]
fn google_connect_adopts_the_primary_calendar() {
    let f = fixture();
    let (s, _) = with_google(
        &f,
        FakeLinker {
            code: device_code(),
            account: "me@x.com".into(),
            calendars: vec![
                GoogleCalendar {
                    id: "me@x.com".into(),
                    name: "me@x.com".into(),
                    color: "#9fe1e7".into(),
                    primary: true,
                },
                GoogleCalendar {
                    id: "team@group.calendar.google.com".into(),
                    name: "Team".into(),
                    ..GoogleCalendar::default()
                },
            ],
            ..FakeLinker::default()
        },
    );
    let mine = || {
        f.store
            .config()
            .calendars
            .iter()
            .filter(|c| c.account == "me@x.com")
            .cloned()
            .collect::<Vec<_>>()
    };
    post_authed(&s, "/google/connect", "");
    wait_for(|| !mine().is_empty(), "no source added for the account");
    wait_for(
        || !s.inner.pairing.load(Ordering::SeqCst),
        "flow did not finish",
    );
    assert_eq!(
        mine(),
        [google("me@x.com", "#9fe1e7", "me@x.com", "me@x.com")]
    );
    assert_eq!(
        f.store.config().calendars[0].url,
        "https://example.com/w.ics"
    );
    assert!(
        f.store.refetched.load(Ordering::SeqCst) >= 1,
        "no refetch after connect"
    );

    // A reconnect (a revoked token, say) must not add a copy.
    post_authed(&s, "/google/connect", "");
    wait_for(
        || !s.inner.pairing.load(Ordering::SeqCst),
        "second flow did not finish",
    );
    assert_eq!(mine().len(), 1);
}

/// A listing failure after pairing keeps the account and says what failed.
#[test]
fn google_connect_reports_when_the_listing_fails() {
    let f = fixture();
    let (s, _) = with_google(
        &f,
        FakeLinker {
            code: device_code(),
            account: "me@x.com".into(),
            calendars_err: Some("calendarList: 403".into()),
            ..FakeLinker::default()
        },
    );
    post_authed(&s, "/google/connect", "");
    wait_for(
        || !s.inner.pairing.load(Ordering::SeqCst),
        "flow did not finish",
    );
    let err = s.inner.google_err.lock().unwrap().clone();
    assert!(
        err.contains("could not add its calendar") && err.contains("403"),
        "{err}"
    );
    assert!(
        f.store
            .config()
            .calendars
            .iter()
            .all(|c| c.account != "me@x.com")
    );
}

/// Disconnecting drops the account's calendars too, and only those.
#[test]
fn google_disconnect_removes_that_accounts_calendars() {
    let f = fixture();
    let (s, link) = with_google(&f, FakeLinker::default());
    f.store.set(config_with(vec![
        ical("Legacy", "", "https://example.com/a.ics"),
        google("Mine", "", "me@x.com", "me@x.com"),
        google("Work", "", "w@x.com", "me@x.com"),
        google("Other", "", "o@y.com", "other@y.com"),
    ]));
    let r = post_authed(&s, "/google/disconnect", "account=me%40x.com");
    assert_eq!(r.status, 303);
    assert_eq!(*link.disconnected.lock().unwrap(), ["me@x.com"]);
    let names: Vec<_> = f
        .store
        .config()
        .calendars
        .iter()
        .map(|c| c.name.clone())
        .collect();
    assert_eq!(names, ["Legacy", "Other"]);
}

/// A board without OAuth credentials refuses the routes; it does not panic.
#[test]
fn google_routes_without_a_linker() {
    let f = fixture();
    let s = f.server();
    for path in ["/google/connect", "/google/disconnect", "/google/calendars"] {
        assert_eq!(
            post_authed(&s, path, "account=x%40y.com").status,
            400,
            "{path}"
        );
    }
}

#[test]
fn settings_shows_google_section_only_when_enabled() {
    let f = fixture();
    let link = r#"href="https://www.google.com/device" target="_blank""#;
    let body = get_authed(&f.server(), "/").body_text();
    assert!(!body.contains("Connect Google Calendar") && !body.contains(link));
    let (s, _) = with_google(&f, FakeLinker::default());
    let body = get_authed(&s, "/").body_text();
    assert!(body.contains("Connect Google Calendar") && body.contains(link));
}

/// An account is listed with the calendars it feeds, so a disconnect says
/// what it removes.
#[test]
fn settings_lists_connected_accounts() {
    let f = fixture();
    let (s, _) = with_google(
        &f,
        FakeLinker {
            accounts: vec!["me@x.com".into()],
            calendars_err: Some("offline".into()),
            ..FakeLinker::default()
        },
    );
    f.store.set(config_with(vec![
        google("Work", "", "w@x.com", "me@x.com"),
        google("Home", "", "h@x.com", "me@x.com"),
        google("Other", "", "o@y.com", "other@y.com"),
    ]));
    let body = get_authed(&s, "/").body_text();
    assert!(body.contains("me@x.com"));
    assert!(body.contains("Work") && body.contains("Home"));
    assert!(!body.contains("Other"), "another account's calendar listed");
    assert!(body.contains("remove 2 calendars"));
}

/// The picker rewrites one account's sources from the ticks and leaves the
/// rest alone.
#[test]
fn google_calendars_picker_rewrites_one_accounts_sources() {
    let f = fixture();
    let (s, _) = with_google(
        &f,
        FakeLinker {
            accounts: vec!["me@x.com".into()],
            ..FakeLinker::default()
        },
    );
    f.store.set(config_with(vec![
        ical("Work feed", "#111111", "https://example.com/w.ics"),
        google("Mine", "#222222", "me@x.com", "me@x.com"),
        google("Old", "#333333", "old@x.com", "me@x.com"),
        google("Theirs", "#444444", "o@y.com", "other@y.com"),
    ]));
    let r = post_authed(
        &s,
        "/google/calendars",
        "account=me%40x.com&cal=me%40x.com&cal=team%40g.com&name_team%40g.com=Team+cal&color_team%40g.com=%23abcdef",
    );
    assert_eq!(r.status, 303, "{}", r.body_text());
    assert_eq!(
        f.store.config().calendars,
        [
            ical("Work feed", "#111111", "https://example.com/w.ics"),
            google("Theirs", "#444444", "o@y.com", "other@y.com"),
            google("Mine", "#222222", "me@x.com", "me@x.com"),
            google("Team cal", "#abcdef", "team@g.com", "me@x.com"),
        ]
    );
    assert!(f.store.refetched.load(Ordering::SeqCst) >= 1);

    // A bad colour from the form falls back to the palette.
    post_authed(
        &s,
        "/google/calendars",
        "account=me%40x.com&cal=x%40g.com&name_x%40g.com=X&color_x%40g.com=red%3Bbackground",
    );
    let x = f
        .store
        .config()
        .calendars
        .iter()
        .find(|c| c.cal_id == "x@g.com")
        .cloned()
        .unwrap();
    assert!(
        valid_hex_color(&x.color),
        "{:?} reached the config",
        x.color
    );
}

/// The picker ticks what the panel shows, and falls back to the configured
/// list with a message when Google cannot be asked.
#[test]
fn settings_renders_the_calendar_picker() {
    let f = fixture();
    f.store.set(config_with(vec![google(
        "Mine", "", "me@x.com", "me@x.com",
    )]));
    let (s, _) = with_google(
        &f,
        FakeLinker {
            accounts: vec!["me@x.com".into()],
            calendars: vec![
                GoogleCalendar {
                    id: "me@x.com".into(),
                    name: "me@x.com".into(),
                    primary: true,
                    ..GoogleCalendar::default()
                },
                GoogleCalendar {
                    id: "team@g.com".into(),
                    name: "Team".into(),
                    color: "#abcdef".into(),
                    primary: false,
                },
            ],
            ..FakeLinker::default()
        },
    );
    let body = get_authed(&s, "/").body_text();
    assert!(body.contains(r#"name="cal" value="me@x.com" checked"#));
    assert!(body.contains(r#"name="cal" value="team@g.com">"#));
    assert!(!body.contains(r#"value="team@g.com" checked"#));
    assert!(body.contains(r##"name="color_team@g.com" value="#abcdef""##));
    assert!(body.contains("(primary)"));
    assert!(!body.contains("no calendars from this account"));

    let (s, _) = with_google(
        &f,
        FakeLinker {
            accounts: vec!["me@x.com".into()],
            calendars_err: Some("timeout".into()),
            ..FakeLinker::default()
        },
    );
    let body = get_authed(&s, "/").body_text();
    assert!(body.contains("Could not list this account") && body.contains("Mine"));
}

// ---------------------------------------------------------------- sample feed

#[test]
fn sample_ical_served_unauthenticated() {
    let f = fixture();
    let now: jiff::Timestamp = "2026-08-28T10:30:00Z".parse().unwrap();
    let s = f.builder().clock(move || now).build().unwrap();
    let r = get(&s, "/sample.ical");
    assert_eq!(r.status, 200, "the fetcher sends no credentials");
    assert!(
        r.header("Content-Type")
            .unwrap()
            .starts_with("text/calendar")
    );
    assert_eq!(r.header("Cache-Control"), Some("no-store"));
    assert!(
        r.body_text().contains("DTSTART:20260828T095500Z"),
        "not anchored at the clock"
    );
    let done = get(&s, "/sample.ical?state=done").body_text();
    assert!(done.contains("Morning Standup"));
    assert!(
        get(&s, "/sample.ical?state=typo")
            .body_text()
            .contains("Focus Block")
    );
}

// ---------------------------------------------------------------- socket

/// One round trip over a real socket: the tiny_http adapter, the body cap,
/// HEAD, and the session cookie.
#[test]
fn serves_over_a_socket() {
    use std::io::{Read, Write};
    use std::net::TcpStream;

    let f = fixture();
    let listener = f.server().bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::spawn(move || listener.run());

    let send = |raw: String| {
        let mut c = TcpStream::connect(addr).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        c.write_all(raw.as_bytes()).unwrap();
        let mut out = String::new();
        c.read_to_string(&mut out).unwrap();
        out
    };

    let body = "ssid=HomeNet&password=hunter22&device_password=4c1bfd";
    let out = send(format!(
        "POST /save/wifi HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\
         Content-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    ));
    assert!(out.starts_with("HTTP/1.1 200"), "{out}");
    assert!(out.contains("Update pending"));
    let cookie = out
        .lines()
        .find_map(|l| l.strip_prefix("Set-Cookie: "))
        .expect("no session cookie")
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    assert_eq!(f.store.config().wifi.ssid, "HomeNet");

    let out = send(format!(
        "GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\nCookie: {cookie}\r\n\r\n"
    ));
    assert!(
        out.starts_with("HTTP/1.1 200") && out.contains("save/calendars"),
        "{out}"
    );

    let out = send("HEAD /generate_204 HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n".into());
    assert!(out.starts_with("HTTP/1.1 200"), "{out}");
    assert!(!out.contains("<form"), "HEAD sent a body");

    let big = "a=".to_owned() + &"x".repeat(MAX_BODY_BYTES);
    let out = send(format!(
        "POST /login HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\
         Content-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{big}",
        big.len()
    ));
    assert!(
        out.starts_with("HTTP/1.1 413"),
        "{}",
        &out[..out.len().min(200)]
    );
}
