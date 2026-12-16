//! The server: what it needs from the dashboard, routing, login, and the
//! listener.

use std::io::Read as _;
use std::net::{SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

use jiff::Timestamp;
use upnext_config::Config;
use upnext_wifi::{Runner, Status};

use crate::auth::{SESSION_COOKIE, SESSION_MAX_AGE_SECS, Sessions, check_password};
use crate::http::{Form, MAX_BODY_BYTES, Method, Request, Response};
use crate::render::{Chrome, LoginPage, PendingPage};
use crate::sample::{DONE_EVENTS, SAMPLE_EVENTS, sample_ical};
use crate::system::SystemPaths;
use crate::{BoxError, Error};

/// The portal's address in AP mode, printed on the panel for when the
/// sign-in sheet does not open by itself. No port: the portal is on :80,
/// which is also where a connectivity probe looks.
pub const PORTAL_URL: &str = "http://192.168.4.1";

/// The dashboard's config store, as the portal uses it. A trait so that the
/// portal does not depend on the dashboard binary.
pub trait ConfigStore: Send + Sync {
    /// The current config. It is replaced, not changed in place.
    fn config(&self) -> Arc<Config>;

    /// Changes a copy of the config, saves it, and installs it, all under
    /// one lock. Two saves of different sections that each read the config
    /// first and wrote it after would lose one of the two changes.
    ///
    /// # Errors
    ///
    /// The save failed; then nothing changed.
    fn update(&self, mutate: &mut dyn FnMut(&mut Config)) -> Result<(), upnext_config::Error>;

    /// Reads the calendar feeds again now, not at the next interval.
    /// Without it the panel shows the replaced feed's events for up to ten
    /// minutes, which looks like the save did nothing.
    fn refetch_calendars(&self) {}

    /// Draws the panel now, not at the next minute.
    fn request_render(&self) {}
}

/// The WiFi tooling, as the portal uses it.
pub trait WifiControl: Send + Sync {
    /// The current association.
    ///
    /// # Errors
    ///
    /// `wpa_cli` could not be asked.
    fn status(&self) -> Result<Status, BoxError>;

    /// Joins a network. Blocks for the whole bring-up; the portal calls it
    /// on its own thread.
    ///
    /// # Errors
    ///
    /// The credentials were refused or networking did not restart.
    fn connect(&self, ssid: &str, password: &str) -> Result<(), BoxError>;
}

impl<R: Runner + Send + Sync> WifiControl for upnext_wifi::Client<R> {
    fn status(&self) -> Result<Status, BoxError> {
        Ok(upnext_wifi::Client::status(self)?)
    }

    fn connect(&self, ssid: &str, password: &str) -> Result<(), BoxError> {
        Ok(upnext_wifi::Client::connect(self, ssid, password)?)
    }
}

/// What the user types at Google to authorise the board.
///
/// It reaches the user through the panel, not the browser that pressed the
/// button: that request is answered long before the user picks up a phone.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PairingCode {
    /// For example `VSBR-DGFB`.
    pub user_code: String,
    /// For example `https://www.google.com/device`.
    pub verification_url: String,
}

/// One calendar a Google account can read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GoogleCalendar {
    pub id: String,
    pub name: String,
    /// `#rrggbb` or empty.
    pub color: String,
    pub primary: bool,
}

/// A device flow that waits for the user.
pub trait PendingPairing: Send {
    /// Blocks until the user authorises, the code expires, or the flow
    /// fails, and returns the account that was connected. The token is
    /// stored by then. The implementation must end by itself: Google
    /// expires a device code after 30 minutes.
    ///
    /// # Errors
    ///
    /// The flow ended without a token. The message is shown to the user.
    fn wait(self: Box<Self>) -> Result<String, BoxError>;
}

/// Connects Google accounts with the OAuth device flow. A trait so that the
/// portal does not depend on the token store, and so that a board without
/// OAuth credentials passes none.
pub trait GoogleLinker: Send + Sync {
    /// Asks Google for a code. The code is shown; the pending flow holds the
    /// device code, which is the bearer of the token and is never shown.
    ///
    /// # Errors
    ///
    /// No code could be had (no network, bad client credentials).
    fn start_device_flow(&self) -> Result<(PairingCode, Box<dyn PendingPairing>), BoxError>;

    /// The calendars an account can read. The settings page waits for this,
    /// so the implementation must time out within a few seconds.
    ///
    /// # Errors
    ///
    /// The listing failed.
    fn calendars(&self, account: &str) -> Result<Vec<GoogleCalendar>, BoxError>;

    /// The connected accounts.
    ///
    /// # Errors
    ///
    /// The token directory cannot be read.
    fn accounts(&self) -> Result<Vec<String>, BoxError>;

    /// Deletes an account's token.
    ///
    /// # Errors
    ///
    /// The token could not be deleted.
    fn disconnect(&self, account: &str) -> Result<(), BoxError>;
}

/// How many requests are served at once. The board has 3 cores and 512MB.
const WORKERS: usize = 4;

/// Serves the configuration UI. Cheap to clone; clones share state.
#[derive(Clone)]
pub struct Server {
    pub(crate) inner: Arc<Inner>,
}

pub(crate) struct Inner {
    pub(crate) store: Arc<dyn ConfigStore>,
    pub(crate) wifi: Option<Arc<dyn WifiControl>>,
    pub(crate) google: Option<Arc<dyn GoogleLinker>>,
    pub(crate) mac: Option<String>,
    pub(crate) paths: SystemPaths,
    pub(crate) clock: Box<dyn Fn() -> Timestamp + Send + Sync>,
    pub(crate) sessions: Sessions,

    /// Single-flights the background connect. The connect tears down the AP
    /// the request came in on, so it outlives its request; a second submit
    /// during it would stack a second `S99wlan0 restart`, and the two can
    /// kill each other's supplicant. A submit during a connect still saves.
    pub(crate) connecting: AtomicBool,
    /// The network the connect in progress joins, for the panel.
    pub(crate) pending_ssid: Mutex<String>,
    /// The most recent background connect failure; empty after a success.
    pub(crate) wifi_err: Mutex<String>,

    /// Single-flights the device flow, which runs for as long as the user
    /// takes. A second flow would mint a second code, and the panel can show
    /// one.
    pub(crate) pairing: AtomicBool,
    pub(crate) pairing_code: Mutex<PairingCode>,
    /// The most recent device-flow failure; empty after a success.
    pub(crate) google_err: Mutex<String>,
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Builds a [`Server`].
pub struct Builder {
    store: Arc<dyn ConfigStore>,
    wifi: Option<Arc<dyn WifiControl>>,
    google: Option<Arc<dyn GoogleLinker>>,
    mac: Option<String>,
    paths: SystemPaths,
    clock: Box<dyn Fn() -> Timestamp + Send + Sync>,
}

impl Builder {
    /// The WiFi client. Without one, the page shows "Setup mode" and a WiFi
    /// save only saves.
    #[must_use]
    pub fn wifi(mut self, wifi: Arc<dyn WifiControl>) -> Self {
        self.wifi = Some(wifi);
        self
    }

    /// The Google linker. Without one, the Google section is not shown.
    #[must_use]
    pub fn google(mut self, google: Arc<dyn GoogleLinker>) -> Self {
        self.google = Some(google);
        self
    }

    /// The WiFi MAC, from which the AP name and default password derive.
    /// `None` when the driver is not loaded: then no default password works.
    #[must_use]
    pub fn mac(mut self, mac: Option<String>) -> Self {
        self.mac = mac;
        self
    }

    #[must_use]
    pub fn paths(mut self, paths: SystemPaths) -> Self {
        self.paths = paths;
        self
    }

    /// The clock of the sample feed, which is relative to now.
    #[must_use]
    pub fn clock(mut self, clock: impl Fn() -> Timestamp + Send + Sync + 'static) -> Self {
        self.clock = Box::new(clock);
        self
    }

    /// # Errors
    ///
    /// [`Error::Entropy`] when the session secret cannot be made.
    pub fn build(self) -> Result<Server, Error> {
        Ok(Server {
            inner: Arc::new(Inner {
                store: self.store,
                wifi: self.wifi,
                google: self.google,
                mac: self.mac,
                paths: self.paths,
                clock: self.clock,
                sessions: Sessions::new()?,
                connecting: AtomicBool::new(false),
                pending_ssid: Mutex::default(),
                wifi_err: Mutex::default(),
                pairing: AtomicBool::new(false),
                pairing_code: Mutex::default(),
                google_err: Mutex::default(),
            }),
        })
    }
}

/// A bound portal, ready to serve.
pub struct Listener {
    server: Server,
    http: Arc<tiny_http::Server>,
}

impl Listener {
    /// The bound address (the port, when bound to port 0).
    pub fn local_addr(&self) -> Option<SocketAddr> {
        self.http.server_addr().to_ip()
    }

    /// Serves until the process ends, on a small fixed pool of threads.
    pub fn run(self) {
        let workers: Vec<_> = (0..WORKERS)
            .map(|_| {
                let (server, http) = (self.server.clone(), Arc::clone(&self.http));
                thread::spawn(move || {
                    for req in http.incoming_requests() {
                        server.serve_one(req);
                    }
                })
            })
            .collect();
        for w in workers {
            if w.join().is_err() {
                tracing::error!("portal worker panicked");
            }
        }
    }
}

impl Server {
    pub fn builder(store: Arc<dyn ConfigStore>) -> Builder {
        Builder {
            store,
            wifi: None,
            google: None,
            mac: None,
            paths: SystemPaths::default(),
            clock: Box::new(Timestamp::now),
        }
    }

    /// Binds the listener. The portal belongs on `0.0.0.0:80`.
    ///
    /// # Errors
    ///
    /// [`Error::Bind`] when the address cannot be bound.
    pub fn bind(&self, addr: impl ToSocketAddrs + std::fmt::Debug) -> Result<Listener, Error> {
        let desc = format!("{addr:?}");
        let http =
            tiny_http::Server::http(addr).map_err(|source| Error::Bind { addr: desc, source })?;
        Ok(Listener {
            server: self.clone(),
            http: Arc::new(http),
        })
    }

    /// The network a connect in progress joins, or `None`. The render loop
    /// polls this: the browser that submitted the form loses its connection
    /// when the AP comes down, so the panel is the only place left to report
    /// the attempt.
    pub fn connecting(&self) -> Option<String> {
        if !self.inner.connecting.load(Ordering::Acquire) {
            return None;
        }
        Some(lock(&self.inner.pending_ssid).clone()).filter(|s| !s.is_empty())
    }

    /// The code of a device flow in progress, or `None`. The render loop
    /// polls this, like [`Server::connecting`].
    pub fn pairing_code(&self) -> Option<PairingCode> {
        if !self.inner.pairing.load(Ordering::Acquire) {
            return None;
        }
        Some(lock(&self.inner.pairing_code).clone()).filter(|p| !p.user_code.is_empty())
    }

    fn serve_one(&self, mut req: tiny_http::Request) {
        let response = match read_request(&mut req) {
            Ok(r) => self.handle(&r),
            Err(resp) => resp,
        };
        let mut out =
            tiny_http::Response::from_data(response.body).with_status_code(response.status);
        for (name, value) in &response.headers {
            match tiny_http::Header::from_bytes(name.as_bytes(), value.as_bytes()) {
                Ok(h) => out.add_header(h),
                Err(()) => tracing::warn!(name, "dropping a header that is not valid"),
            }
        }
        if let Err(e) = req.respond(out) {
            tracing::debug!(error = %e, "portal client went away");
        }
    }

    /// Routes and answers one request.
    pub fn handle(&self, req: &Request) -> Response {
        let get = matches!(req.method, Method::Get | Method::Head);
        let post = req.method == Method::Post;
        match req.path.as_str() {
            // Open: the login page uses it, and it has no credentials yet.
            "/portal.css" if get => Response::new(
                200,
                "text/css; charset=utf-8",
                include_str!("../assets/portal.css"),
            ),
            // Open: the dashboard's own fetcher reads it over loopback and
            // sends no credentials. It is a fixture, with no user data.
            "/sample.ical" if get => self.sample(req),
            "/login" if post => self.login(req),
            "/logout" if post => logout(),
            "/save/wifi" if post => self.authed(req, |f| self.save_wifi(f)),
            "/save/calendars" if post => self.authed(req, |f| self.save_calendars(f)),
            "/save/place" if post => self.authed(req, |f| self.save_place(f)),
            "/save/display" if post => self.authed(req, |f| self.save_display(f)),
            "/save/hostname" if post => self.authed(req, |f| self.save_hostname(f)),
            "/save/password" if post => self.authed(req, |f| self.save_password(f)),
            "/unmute" if post => self.authed(req, |f| self.unmute(f)),
            "/google/connect" if post => self.authed(req, |_| self.google_connect()),
            "/google/calendars" if post => self.authed(req, |f| self.google_calendars(f)),
            "/google/disconnect" if post => self.authed(req, |f| self.google_disconnect(f)),
            // Every other GET is the settings page, and so are the OS
            // connectivity probes: /hotspot-detect.html (iOS, macOS),
            // /generate_204 (Android), /connecttest.txt (Windows) and the
            // like. Each expects a fixed answer; any other answer opens the
            // sign-in sheet. The page is served in place, not redirected: a
            // redirect (to :8080, once) made the iOS sheet show the
            // destination as a bare error.
            _ if get => self.authed(req, |_| self.settings_page("", 200)),
            _ => Response::text(405, "method not allowed")
                .with_header("Allow", "GET, HEAD, POST".into()),
        }
    }

    fn sample(&self, req: &Request) -> Response {
        // ?state=done is the finished day. Any other value is the usual
        // fixture, so a typo shows a timeline, not an error nobody sees.
        let events = if req.query().get("state") == "done" {
            DONE_EVENTS
        } else {
            SAMPLE_EVENTS
        };
        Response::new(
            200,
            "text/calendar; charset=utf-8",
            sample_ical((self.inner.clock)(), events),
        )
        // Generated against the clock: never cache it.
        .with_header("Cache-Control", "no-store".into())
    }

    /// Runs `next` behind the session cookie, or answers with the login
    /// page.
    ///
    /// A cookie, not Basic auth: a captive-portal sheet does not show a
    /// `WWW-Authenticate` prompt, it shows the 401 body, a blank page with
    /// nothing to type into. A form works in the sheet, a browser and curl.
    fn authed(&self, req: &Request, next: impl FnOnce(&Form) -> Response) -> Response {
        let cfg = self.inner.store.config();
        let hash = cfg.portal.password_hash.as_str();
        let mac = self.inner.mac.as_deref();

        let form = if req.method == Method::Post {
            req.form()
        } else {
            Ok(Form::default())
        };
        if req
            .cookie(SESSION_COOKIE)
            .is_some_and(|tok| self.inner.sessions.is_valid(tok, hash, mac))
        {
            return match &form {
                Ok(f) => next(f),
                Err(_) => self.settings_page(FORM_UNREADABLE, 400),
            };
        }
        if req.method != Method::Post {
            return self.login_page("", &req.path);
        }
        // A POST with the right password is a login and the action in one,
        // so submitting a settings form from a fresh sheet works at once.
        match &form {
            Ok(f) if check_password(f.get("device_password"), hash, mac) => {
                let cookie = self.session_cookie(hash);
                next(f).with_header("Set-Cookie", cookie)
            }
            _ => self.login_page("That device password is not correct.", &req.path),
        }
    }

    fn session_cookie(&self, hash: &str) -> String {
        let token = self.inner.sessions.token(hash, self.inner.mac.as_deref());
        // No Secure: the portal is plain HTTP (no certificate, and no name in
        // AP mode to get one for), and a Secure cookie would be dropped.
        format!(
            "{SESSION_COOKIE}={token}; Path=/; Max-Age={SESSION_MAX_AGE_SECS}; HttpOnly; SameSite=Lax"
        )
    }

    fn login(&self, req: &Request) -> Response {
        let Ok(form) = req.form() else {
            return self.login_page(FORM_UNREADABLE, "/");
        };
        let next = local_path(form.get("next"));
        let hash = self.inner.store.config().portal.password_hash.clone();
        if !check_password(
            form.get("device_password"),
            &hash,
            self.inner.mac.as_deref(),
        ) {
            return self.login_page("That device password is not correct.", next);
        }
        Response::see_other(next).with_header("Set-Cookie", self.session_cookie(&hash))
    }

    pub(crate) fn chrome(&self) -> Chrome {
        let status = self
            .inner
            .wifi
            .as_ref()
            .and_then(|w| w.status().ok())
            .unwrap_or_default();
        Chrome {
            connected: status.is_connected(),
            ssid: status.ssid.unwrap_or_default(),
            ip: status.ip.map(|ip| ip.to_string()).unwrap_or_default(),
            ap_name: upnext_wifi::ap_name(self.inner.mac.as_deref().unwrap_or("")),
        }
    }

    /// The password prompt. 200, not 401: a captive-portal sheet shows a 401
    /// body as an error, not as a page.
    fn login_page(&self, error: &str, next: &str) -> Response {
        let page = LoginPage {
            chrome: self.chrome(),
            error: error.to_owned(),
            next: local_path(next).to_owned(),
            password_set: !self.inner.store.config().portal.password_hash.is_empty(),
        };
        render(200, &page)
    }

    /// The page after a WiFi save, in place of a redirect to the form: the
    /// connect is about to tear down the AP this browser is on, so this is
    /// the last page it loads, and it says so.
    pub(crate) fn pending_page(&self, ssid: &str) -> Response {
        let page = PendingPage {
            chrome: self.chrome(),
            ssid: ssid.to_owned(),
        };
        render(200, &page)
    }
}

pub(crate) const FORM_UNREADABLE: &str = "That form could not be read. Try again.";

fn logout() -> Response {
    Response::see_other("/").with_header(
        "Set-Cookie",
        format!("{SESSION_COOKIE}=; Path=/; Max-Age=0; HttpOnly; SameSite=Lax"),
    )
}

pub(crate) fn render(status: u16, page: &impl askama::Template) -> Response {
    match page.render() {
        Ok(html) => Response::html(status, html),
        Err(e) => {
            tracing::error!(error = %e, "portal template failed");
            Response::text(500, "the page could not be drawn")
        }
    }
}

/// `next` when it is a path on this server, else `/`. `//host` and `/\host`
/// are other hosts to a browser, and a control character would end the
/// `Location` header.
pub(crate) fn local_path(next: &str) -> &str {
    let local = next.starts_with('/')
        && !next.starts_with("//")
        && !next.starts_with("/\\")
        && !next.chars().any(char::is_control);
    if local { next } else { "/" }
}

/// Reads the body, up to [`MAX_BODY_BYTES`].
fn read_request(req: &mut tiny_http::Request) -> Result<Request, Response> {
    let too_large = || Response::text(413, "request body too large");
    if req.body_length().is_some_and(|n| n > MAX_BODY_BYTES) {
        return Err(too_large());
    }
    let mut body = Vec::new();
    let limit = u64::try_from(MAX_BODY_BYTES + 1).expect("the cap fits u64");
    if let Err(e) = req.as_reader().take(limit).read_to_end(&mut body) {
        tracing::debug!(error = %e, "cannot read a portal request body");
        return Err(Response::text(400, "the request could not be read"));
    }
    if body.len() > MAX_BODY_BYTES {
        return Err(too_large());
    }
    let mut out = Request::new(Method::parse(req.method().as_str()), req.url());
    out.headers = req
        .headers()
        .iter()
        .map(|h| (h.field.as_str().to_string(), h.value.as_str().to_owned()))
        .collect();
    out.body = body;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_path_refuses_other_hosts() {
        assert_eq!(local_path("/save"), "/save");
        assert_eq!(local_path("https://evil.example.com/x"), "/");
        assert_eq!(local_path("//evil.example.com/x"), "/");
        assert_eq!(local_path("/\\evil.example.com"), "/");
        assert_eq!(local_path("/x\r\nSet-Cookie: a=b"), "/");
        assert_eq!(local_path(""), "/");
    }

    #[test]
    fn portal_url_is_the_ap_address_without_a_port() {
        assert_eq!(PORTAL_URL, format!("http://{}", upnext_wifi::AP_ADDR));
    }
}
