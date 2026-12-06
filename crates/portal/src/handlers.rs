//! The settings page and the form handlers.

use std::collections::HashSet;
use std::error::Error as StdError;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread;

use upnext_config::{CalendarSource, Config, SourceKind, TemperatureUnit};
use upnext_wifi::Credentials;

use crate::auth::hash_password;
use crate::http::{Form, Response};
use crate::render::{
    CalendarChoice, GoogleAccountView, GoogleSection, PairingView, SettingsPage, safe_href,
};
use crate::server::{GoogleCalendar, PairingCode, Server, lock, render};
use crate::system::{apply_brightness, apply_hostname, live_hostname};

/// Feed colours from the dashboard's palette, so nobody picks a hex value.
/// The alarm colour (#ff7a59) is left out: an ordinary feed in it would make
/// routine events look like an alert.
const CALENDAR_PALETTE: &[&str] = &["#4f9cff", "#8b97ab", "#e8ecf3"];

const NO_GOOGLE: &str = "This board was built without Google credentials.";

/// A palette colour not in `taken`. A colour carried over from the config is
/// unknown to a positional index, so picking by position could repeat one.
fn next_color(taken: &HashSet<String>) -> String {
    CALENDAR_PALETTE
        .iter()
        .find(|c| !taken.contains(**c))
        // More feeds than colours: reuse in order rather than leave one blank.
        .unwrap_or(&CALENDAR_PALETTE[taken.len() % CALENDAR_PALETTE.len()])
        .to_string()
}

/// Accepts `#rrggbb` only: the colour reaches a style attribute on the panel.
pub(crate) fn valid_hex_color(c: &str) -> bool {
    c.len() == 7 && c.starts_with('#') && c[1..].bytes().all(|b| b.is_ascii_hexdigit())
}

/// A config entry for a listed Google calendar: Google's colour when it has
/// one, so the panel matches the user's calendar, else the next free one.
fn google_source(
    cal: &GoogleCalendar,
    account: &str,
    existing: &[CalendarSource],
) -> CalendarSource {
    let color = if valid_hex_color(&cal.color) {
        cal.color.clone()
    } else {
        next_color(&existing.iter().map(|s| s.color.clone()).collect())
    };
    let name = match cal.name.trim() {
        "" => cal.id.clone(),
        n => n.to_owned(),
    };
    CalendarSource {
        name,
        color,
        kind: SourceKind::Google,
        cal_id: cal.id.clone(),
        account: account.to_owned(),
        ..CalendarSource::default()
    }
}

fn is_google_of(src: &CalendarSource, account: &str) -> bool {
    src.kind == SourceKind::Google && src.account == account
}

/// An error and its causes, "a: b: c", for the page and the log. The wifi
/// and googleauth errors put the cause in `source`, not in the message.
pub(crate) fn chain(e: &(dyn StdError + 'static)) -> String {
    let mut s = e.to_string();
    let mut cur = e.source();
    while let Some(c) = cur {
        s.push_str(": ");
        s.push_str(&c.to_string());
        cur = c.source();
    }
    s
}

/// Upper-cases the first letter, so a lower-case error reads as a sentence.
fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

impl Server {
    /// The settings page with an optional error.
    pub(crate) fn settings_page(&self, error: &str, status: u16) -> Response {
        let cfg = self.inner.store.config();
        let page = SettingsPage {
            chrome: self.chrome(),
            cfg: &cfg,
            error: error.to_owned(),
            wifi_error: lock(&self.inner.wifi_err).clone(),
            hostname: live_hostname(&self.inner.paths),
            ical_feeds: cfg
                .calendars
                .iter()
                .filter(|c| c.kind == SourceKind::Ical)
                .collect(),
            google: self.google_section(&cfg),
            default_password: upnext_wifi::default_password(
                self.inner.mac.as_deref().unwrap_or(""),
            )
            .unwrap_or_default(),
            password_set: !cfg.portal.password_hash.is_empty(),
            celsius: cfg.units.temperature == TemperatureUnit::Celsius,
        };
        render(status, &page)
    }

    /// Saves through the store's atomic update. Never changes the live
    /// config: readers hold it for a whole frame.
    fn save(&self, mut mutate: impl FnMut(&mut Config)) -> Result<(), Response> {
        self.inner.store.update(&mut mutate).map_err(|e| {
            tracing::error!(error = %chain(&e), "portal cannot save settings");
            self.settings_page(&format!("Could not save settings: {}", chain(&e)), 500)
        })
    }

    pub(crate) fn save_display(&self, form: &Form) -> Response {
        let Ok(brightness) = form.get("brightness").parse::<u8>() else {
            return self.settings_page("Brightness must be a number between 0 and 255.", 400);
        };
        let temperature = match form.get("temperature") {
            "celsius" => TemperatureUnit::Celsius,
            _ => TemperatureUnit::Fahrenheit,
        };
        let clock_24h = form.has("clock_24h");
        if let Err(r) = self.save(|c| {
            c.display.brightness = Some(brightness);
            c.units.clock_24h = clock_24h;
            c.units.temperature = temperature;
        }) {
            return r;
        }
        apply_brightness(&self.inner.paths.brightness, brightness);
        self.inner.store.request_render();
        Response::see_other("/")
    }

    /// Sets the name the board answers to. The name is normalized before it
    /// is checked, so the stored value is the one the network sees.
    ///
    /// A failure to apply is shown, not swallowed (see [`apply_hostname`]).
    /// The config is saved anyway, so the name takes effect at the next boot.
    pub(crate) fn save_hostname(&self, form: &Form) -> Response {
        let name = upnext_config::normalize_hostname(form.get("hostname"));
        if let Err(e) = upnext_config::validate_hostname(&name) {
            return self.settings_page(&format!("{}.", capitalize(&e.to_string())), 400);
        }
        if let Err(r) = self.save(|c| c.device.hostname.clone_from(&name)) {
            return r;
        }
        let paths = &self.inner.paths;
        if let Err(e) = apply_hostname(&paths.etc_hostname, &paths.proc_hostname, &name) {
            tracing::warn!(error = %chain(&e), name, "hostname saved but not applied");
            return self.settings_page(
                &format!(
                    "Saved {name:?}, but it could not be applied right now. \
                     It will take effect after a reboot."
                ),
                500,
            );
        }
        // The router's DNS keeps the old name until the board's DHCP lease
        // is renewed; the hint on the page says so.
        Response::see_other("/")
    }

    pub(crate) fn save_place(&self, form: &Form) -> Response {
        let lat = form.get("latitude").trim().parse::<f64>();
        let lon = form.get("longitude").trim().parse::<f64>();
        // contains() is false for NaN, which parse() accepts.
        let (Ok(lat), Ok(lon)) = (lat, lon) else {
            return self.settings_page(PLACE_RANGE, 400);
        };
        if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
            return self.settings_page(PLACE_RANGE, 400);
        }
        let tz = form.get("timezone").trim().to_owned();
        if upnext_config::time_zone(&tz).is_none() {
            return self.settings_page(
                &format!(
                    "{tz:?} is not a time zone this device knows. Use a name like America/Chicago."
                ),
                400,
            );
        }
        if let Err(r) = self.save(|c| {
            c.location.latitude = lat;
            c.location.longitude = lon;
            c.location.timezone.clone_from(&tz);
        }) {
            return r;
        }
        self.inner.store.request_render();
        Response::see_other("/")
    }

    pub(crate) fn save_calendars(&self, form: &Form) -> Response {
        let names = form.all("name");
        let mut feeds: Vec<(String, String)> = Vec::new(); // (name, url)
        for (i, url) in form.all("url").into_iter().enumerate() {
            let url = url.trim();
            if url.is_empty() {
                continue; // a deleted row, or the unused "add" row
            }
            let url = if let Some(rest) = url.strip_prefix("webcal://") {
                format!("https://{rest}")
            } else if url.starts_with("https://") || url.starts_with("http://") {
                url.to_owned()
            } else {
                return self.settings_page(
                    "A calendar address should start with https:// or webcal://.",
                    400,
                );
            };
            let name = match names.get(i).map(|n| n.trim()) {
                Some(n) if !n.is_empty() => n.to_owned(),
                _ => "Calendar".to_owned(),
            };
            feeds.push((name, url));
        }

        if let Err(r) = self.save(|c| {
            // Google sources are not in this form and must survive it: the
            // list is rebuilt from the url fields, and a Google source has
            // no URL.
            let kept: Vec<CalendarSource> = c
                .calendars
                .iter()
                .filter(|s| s.kind != SourceKind::Ical)
                .cloned()
                .collect();
            // Colours come from the stored config, by URL: assigned by
            // position, deleting one feed would recolour every feed after it.
            let mut taken: HashSet<String> = kept.iter().map(|s| s.color.clone()).collect();
            let mut next: Vec<CalendarSource> = Vec::with_capacity(feeds.len() + kept.len());
            for (name, url) in &feeds {
                let color = c
                    .calendars
                    .iter()
                    .find(|s| s.kind == SourceKind::Ical && &s.url == url && !s.color.is_empty())
                    .map_or_else(|| next_color(&taken), |s| s.color.clone());
                taken.insert(color.clone());
                next.push(CalendarSource {
                    name: name.clone(),
                    color,
                    url: url.clone(),
                    ..CalendarSource::default()
                });
            }
            next.extend(kept);
            c.calendars = next;
        }) {
            return r;
        }
        // Read the feeds now, and show "Fetching..." until they arrive, in
        // place of the old feed's events for up to ten minutes.
        self.inner.store.refetch_calendars();
        Response::see_other("/")
    }

    pub(crate) fn save_password(&self, form: &Form) -> Response {
        let pw = form.get("password");
        if pw.is_empty() {
            return Response::see_other("/"); // blank keeps the current one
        }
        if pw.chars().count() < 6 {
            return self.settings_page("Use at least 6 characters.", 400);
        }
        let hash = hash_password(pw);
        if let Err(r) = self.save(|c| c.portal.password_hash.clone_from(&hash)) {
            return r;
        }
        // The panel shows the default password only while none is set.
        self.inner.store.request_render();
        Response::see_other("/")
    }

    /// Saves the network and joins it in the background.
    ///
    /// Neither value is trimmed: a space at either end is part of an SSID
    /// or a passphrase, and the network would refuse the trimmed one.
    pub(crate) fn save_wifi(&self, form: &Form) -> Response {
        let ssid = form.get("ssid").to_owned();
        if ssid.trim().is_empty() {
            return self.settings_page("Enter the name of the network to join.", 400);
        }
        let typed = form.get("password").to_owned();
        // Blank keeps the current password. Read in the update, so a
        // concurrent save cannot slip between the read and the write.
        let mut password = String::new();
        let mut refused = None;
        if let Err(r) = self.save(|c| {
            password = if typed.is_empty() {
                c.wifi.password.clone()
            } else {
                typed.clone()
            };
            // Check before saving: a password the supplicant refuses would
            // otherwise be stored, and fail again at every boot.
            if let Err(e) = Credentials::new(&ssid, &password) {
                refused = Some(e);
                return;
            }
            c.wifi.ssid.clone_from(&ssid);
            c.wifi.password.clone_from(&password);
        }) {
            return r;
        }
        if let Some(e) = refused {
            return self.settings_page(&format!("{}.", capitalize(&e.to_string())), 400);
        }

        // Joining drops the connection this request came in on, so the
        // answer goes first and the connect after.
        if let Some(wifi) = &self.inner.wifi {
            // Single-flight; the config is saved either way.
            if self
                .inner
                .connecting
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                // Published before the thread starts, so the next frame
                // shows it.
                lock(&self.inner.pending_ssid).clone_from(&ssid);
                self.inner.store.request_render();
                let (inner, wifi, ssid) = (Arc::clone(&self.inner), Arc::clone(wifi), ssid.clone());
                thread::spawn(move || {
                    let result = wifi.connect(&ssid, &password);
                    // The response is long sent: the page on its next load
                    // and the log are the only places left to report this.
                    *lock(&inner.wifi_err) = match result {
                        Ok(()) => String::new(),
                        Err(e) => {
                            let msg =
                                format!("could not connect to {ssid:?}: {}", chain(e.as_ref()));
                            tracing::warn!(error = %msg, "portal wifi connect failed");
                            msg
                        }
                    };
                    inner.connecting.store(false, Ordering::Release);
                    inner.store.request_render();
                });
            }
        }
        self.pending_page(&ssid)
    }

    /// Shows again an event that a tap on the panel hid. Hiding is done only
    /// on the panel, while looking at the event.
    pub(crate) fn unmute(&self, form: &Form) -> Response {
        let key = form.get("key");
        if key.is_empty() {
            return self.settings_page(
                "That event could not be identified. Reload and try again.",
                400,
            );
        }
        if let Err(r) = self.save(|c| {
            c.unmute(key);
        }) {
            return r;
        }
        self.inner.store.request_render();
        Response::see_other("/")
    }

    /// Starts the OAuth device flow.
    ///
    /// The code is asked for here, so a failure shows on this page. The
    /// wait runs on a thread: the user reads the code off the panel, walks
    /// to a phone, signs in and consents, within Google's 30 minutes.
    pub(crate) fn google_connect(&self) -> Response {
        let Some(google) = &self.inner.google else {
            return self.settings_page(NO_GOOGLE, 400);
        };
        // Single-flight: a second flow would mint a second code, and the
        // panel shows one. Pressing again because nothing has appeared yet
        // is the usual way here.
        if self
            .inner
            .pairing
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Response::see_other("/");
        }
        let (code, pending) = match google.start_device_flow() {
            Ok(v) => v,
            Err(e) => {
                self.inner.pairing.store(false, Ordering::Release);
                let msg = chain(e.as_ref());
                lock(&self.inner.google_err).clone_from(&msg);
                return self.settings_page(&format!("Could not start Google sign-in: {msg}"), 502);
            }
        };
        // Published before the thread starts, so the next frame shows it.
        *lock(&self.inner.pairing_code) = code;
        lock(&self.inner.google_err).clear();
        self.inner.store.request_render();

        let server = self.clone();
        let google = Arc::clone(google);
        thread::spawn(move || {
            let inner = &server.inner;
            let outcome = pending.wait().and_then(|account| {
                // A token alone shows nothing: the panel fetches only the
                // calendars in the config. Adopt the primary one, so
                // connecting is enough by itself.
                server
                    .adopt_primary_calendar(google.as_ref(), &account)
                    .map_err(|e| {
                        format!(
                            "connected {account}, but could not add its calendar: {}",
                            chain(e.as_ref())
                        )
                        .into()
                    })
            });
            *lock(&inner.google_err) = match outcome {
                Ok(()) => String::new(),
                Err(e) => chain(e.as_ref()),
            };
            *lock(&inner.pairing_code) = PairingCode::default();
            inner.pairing.store(false, Ordering::Release);
            // A new account is no use until something fetches with it.
            inner.store.refetch_calendars();
        });
        Response::see_other("/")
    }

    /// Adds the account's primary calendar, unless the config already lists
    /// one of its calendars (a reconnect after a revoked token must not add
    /// a copy).
    fn adopt_primary_calendar(
        &self,
        google: &dyn crate::GoogleLinker,
        account: &str,
    ) -> Result<(), crate::BoxError> {
        let has = |c: &Config| c.calendars.iter().any(|s| is_google_of(s, account));
        if has(&self.inner.store.config()) {
            return Ok(());
        }
        let cals = google.calendars(account)?;
        let primary = cals
            .iter()
            .find(|c| c.primary)
            .ok_or("the account lists no primary calendar")?;
        self.inner.store.update(&mut |c| {
            if !has(c) {
                let src = google_source(primary, account, &c.calendars);
                c.calendars.push(src);
            }
        })?;
        Ok(())
    }

    /// Deletes an account's token and the calendars it fed: left behind,
    /// they would point every fetch at a token that no longer exists.
    pub(crate) fn google_disconnect(&self, form: &Form) -> Response {
        let Some(google) = &self.inner.google else {
            return self.settings_page(NO_GOOGLE, 400);
        };
        let account = form.get("account").trim();
        if account.is_empty() {
            return self.settings_page("Which account should be disconnected?", 400);
        }
        if let Err(e) = google.disconnect(account) {
            return self.settings_page(
                &format!("Could not disconnect {account}: {}", chain(e.as_ref())),
                500,
            );
        }
        if let Err(r) = self.save(|c| c.calendars.retain(|s| !is_google_of(s, account))) {
            return r;
        }
        lock(&self.inner.google_err).clear();
        self.inner.store.refetch_calendars();
        Response::see_other("/")
    }

    /// Applies the per-account picker: the ticked calendars become the
    /// account's sources. Configured ones keep their name and colour; new
    /// ones take the name and colour the form carried from the listing;
    /// unticked ones go. Other sources are not touched.
    pub(crate) fn google_calendars(&self, form: &Form) -> Response {
        if self.inner.google.is_none() {
            return self.settings_page(NO_GOOGLE, 400);
        }
        let account = form.get("account").trim();
        if account.is_empty() {
            return self.settings_page("Which account are these calendars for?", 400);
        }
        let checked: Vec<&str> = form
            .all("cal")
            .into_iter()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .collect();
        if let Err(r) = self.save(|c| {
            let (mine, mut kept): (Vec<_>, Vec<_>) = c
                .calendars
                .drain(..)
                .partition(|s| is_google_of(s, account));
            for id in &checked {
                if let Some(src) = mine.iter().find(|s| s.cal_id == *id) {
                    kept.push(src.clone());
                    continue;
                }
                let cal = GoogleCalendar {
                    id: (*id).to_owned(),
                    name: form.get(&format!("name_{id}")).to_owned(),
                    color: form.get(&format!("color_{id}")).to_owned(),
                    primary: false,
                };
                let src = google_source(&cal, account, &kept);
                kept.push(src);
            }
            c.calendars = kept;
        }) {
            return r;
        }
        self.inner.store.refetch_calendars();
        Response::see_other("/")
    }

    /// The Google section, or `None` without a linker.
    ///
    /// A failure to list the accounts is shown, not hidden: "no accounts
    /// connected" would invite the user to reconnect one that is there.
    fn google_section(&self, cfg: &Config) -> Option<GoogleSection> {
        let google = self.inner.google.as_ref()?;
        let mut section = GoogleSection {
            error: lock(&self.inner.google_err).clone(),
            pairing: self.pairing_code().map(|p| PairingView {
                href: safe_href(&p.verification_url),
                user_code: p.user_code,
                verification_url: p.verification_url,
            }),
            accounts: Vec::new(),
        };
        let accounts = match google.accounts() {
            Ok(a) => a,
            Err(e) => {
                if section.error.is_empty() {
                    section.error =
                        format!("Could not read connected accounts: {}", chain(e.as_ref()));
                }
                return Some(section);
            }
        };
        for email in accounts {
            let mine: Vec<&CalendarSource> = cfg
                .calendars
                .iter()
                .filter(|s| is_google_of(s, &email))
                .collect();
            // The picker needs the live list. A failure shows beside the
            // account: the rest of the page must work while Google is down.
            let (available, list_error) = match google.calendars(&email) {
                Ok(cals) => (
                    cals.into_iter()
                        .map(|c| CalendarChoice {
                            selected: mine.iter().any(|s| s.cal_id == c.id),
                            id: c.id,
                            name: c.name,
                            color: c.color,
                            primary: c.primary,
                        })
                        .collect(),
                    String::new(),
                ),
                Err(e) => (
                    Vec::new(),
                    format!(
                        "Could not list this account's calendars: {}",
                        chain(e.as_ref())
                    ),
                ),
            };
            section.accounts.push(GoogleAccountView {
                calendars: mine.iter().map(|s| s.name.clone()).collect(),
                email,
                available,
                list_error,
            });
        }
        Some(section)
    }
}

const PLACE_RANGE: &str =
    "Enter a latitude between -90 and 90, and a longitude between -180 and 180.";
