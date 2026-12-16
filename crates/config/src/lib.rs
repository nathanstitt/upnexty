//! Loads, validates and saves the dashboard's `config.json`.
//!
//! Every board in the field has a `config.json` written by the Go dashboard.
//! The types here read those files unchanged: absent keys take defaults, keys
//! that were removed are ignored, and a save writes the same shape back.

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use jiff::tz::{TimeZone, TimeZoneDatabase};
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// A config file that cannot be read, parsed or written.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("read config {path}")]
    Read {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("parse config {path}")]
    Parse {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("encode config")]
    Encode(#[source] serde_json::Error),
    #[error("{what} {path}")]
    Write {
        what: &'static str,
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// Which backend fetches a calendar.
///
/// An absent `kind` key means iCal: every config written before the Google
/// backend existed has no `kind`, and it must keep loading unchanged.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceKind {
    #[default]
    Ical,
    Google,
}

impl SourceKind {
    fn is_ical(&self) -> bool {
        *self == SourceKind::Ical
    }
}

/// One calendar that the panel shows, fetched as an iCal feed or through the
/// Google Calendar API.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarSource {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub color: String,
    /// The iCal feed address. Not used by Google sources.
    #[serde(default)]
    pub url: String,
    #[serde(default, skip_serializing_if = "SourceKind::is_ical")]
    pub kind: SourceKind,
    /// The Google calendar id, usually an email address. Google only.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cal_id: String,
    /// The authorised Google account whose token reads this calendar; the
    /// name of its file in the token directory.
    ///
    /// A token authorises one account. That account often sees the
    /// calendars of other accounts, but that is a property of how they are
    /// shared, so the token is named here and not assumed. Empty on a board
    /// with exactly one token means "that one".
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub account: String,
}

/// The credentials the board associates with. Written by the portal.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WifiConfig {
    #[serde(default)]
    pub ssid: String,
    #[serde(default)]
    pub password: String,
}

/// The admin password hash. Empty means that no password was set, and the
/// portal accepts a default derived from the device.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortalConfig {
    #[serde(default)]
    pub password_hash: String,
}

/// The brightness used when the config does not give one.
pub const DEFAULT_BRIGHTNESS: u8 = 200;

/// Panel settings applied through sysfs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayConfig {
    /// 0–255, the range of the panel's sysfs node. `None` (an absent key) is
    /// [`DEFAULT_BRIGHTNESS`]; an explicit 0 is "screen off". A value out of
    /// range in the file is clamped when it is read.
    #[serde(default, deserialize_with = "clamped_brightness")]
    pub brightness: Option<u8>,
}

fn clamped_brightness<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u8>, D::Error> {
    let v: Option<i64> = Option::deserialize(d)?;
    Ok(v.map(|v| u8::try_from(v.clamp(0, 255)).expect("clamped to the u8 range")))
}

/// The USB speaker, when one is plugged in.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SoundConfig {
    /// Ring the speaker when a timed event starts. An absent key means on:
    /// a board with a speaker announces meetings without a config edit, and
    /// a board without one plays nothing either way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chime: Option<bool>,
}

impl SoundConfig {
    /// True unless the config says `"chime": false`.
    pub fn chime_enabled(&self) -> bool {
        self.chime.unwrap_or(true)
    }
}

/// Settings about the board itself.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceConfig {
    /// The name the board announces over DHCP, which puts it in the router's
    /// DNS. Empty means the name the image shipped with: renaming a device on
    /// first boot is not what anyone asked for.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub hostname: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Location {
    #[serde(default)]
    pub latitude: f64,
    #[serde(default)]
    pub longitude: f64,
    #[serde(default = "default_timezone")]
    pub timezone: String,
}

impl Default for Location {
    fn default() -> Self {
        Location {
            latitude: 0.0,
            longitude: 0.0,
            timezone: default_timezone(),
        }
    }
}

fn default_timezone() -> String {
    "UTC".to_owned()
}

/// The temperature unit of the weather fetch and the panel.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TemperatureUnit {
    #[default]
    Fahrenheit,
    Celsius,
}

impl TemperatureUnit {
    /// The name Open-Meteo takes in `temperature_unit`.
    pub fn as_str(self) -> &'static str {
        match self {
            TemperatureUnit::Fahrenheit => "fahrenheit",
            TemperatureUnit::Celsius => "celsius",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Units {
    #[serde(default)]
    pub temperature: TemperatureUnit,
    #[serde(default)]
    pub clock_24h: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refresh {
    #[serde(default)]
    pub weather_minutes: u32,
    #[serde(default)]
    pub calendar_minutes: u32,
}

impl Default for Refresh {
    fn default() -> Self {
        Refresh {
            weather_minutes: 15,
            calendar_minutes: 10,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Agenda {
    #[serde(default)]
    pub days_ahead: u32,
    #[serde(default)]
    pub max_events: u32,
}

impl Default for Agenda {
    fn default() -> Self {
        Agenda {
            days_ahead: 7,
            max_events: 40,
        }
    }
}

/// One event hidden from the panel by a tap on its card.
///
/// `key` is the identity (`calendar::Event::key`). The other fields are a
/// copy for the settings page, which would otherwise list opaque UIDs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MutedEvent {
    pub key: String,
    #[serde(default)]
    pub title: String,
    #[serde(with = "go_time")]
    pub start: Option<Timestamp>,
    /// When this occurrence ends; used to prune the list. `None` on entries
    /// written before the end was recorded.
    #[serde(default, with = "go_time")]
    pub end: Option<Timestamp>,
    #[serde(rename = "muted_at", default, with = "go_time")]
    pub muted_at: Option<Timestamp>,
}

/// Go writes an unset `time.Time` as `0001-01-01T00:00:00Z`. Both that and
/// an absent key read as `None`; `None` writes the Go form, so a file stays
/// readable by the Go binary during a rollback.
mod go_time {
    use super::*;

    const GO_ZERO: &str = "0001-01-01T00:00:00Z";

    pub fn serialize<S: Serializer>(t: &Option<Timestamp>, s: S) -> Result<S::Ok, S::Error> {
        match t {
            Some(t) => t.serialize(s),
            None => s.serialize_str(GO_ZERO),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Timestamp>, D::Error> {
        let t: Option<Timestamp> = Option::deserialize(d)?;
        let zero: Timestamp = GO_ZERO.parse().expect("valid timestamp");
        Ok(t.filter(|t| *t != zero))
    }
}

/// How long a mute outlives the event that it hides.
///
/// The agenda still shows events that finished, and the event in progress is
/// the one most likely to be muted. Pruning at the end time would delete
/// those mutes as they are written. A day covers the panel's visible window.
pub const MUTE_GRACE: SignedDuration = SignedDuration::from_hours(24);

/// The longest label that DNS permits.
pub const HOSTNAME_MAX_LEN: usize = 63;

/// The content of `config.json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub device: DeviceConfig,
    #[serde(default)]
    pub location: Location,
    #[serde(default)]
    pub units: Units,
    #[serde(default)]
    pub refresh: Refresh,
    #[serde(default)]
    pub agenda: Agenda,
    #[serde(default)]
    pub wifi: WifiConfig,
    #[serde(default)]
    pub portal: PortalConfig,
    #[serde(default)]
    pub display: DisplayConfig,
    #[serde(default)]
    pub sound: SoundConfig,
    #[serde(default)]
    pub calendars: Vec<CalendarSource>,
    /// Events hidden from the panel. Written by a tap on the panel, cleared
    /// from the settings page.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub muted: Vec<MutedEvent>,
}

/// The time zone database compiled into the binary.
///
/// The system database is not used. On the board's Buildroot image,
/// `zoneinfo/America` is a symlink to `posix/America`; jiff skips `posix` and
/// reads the symlink as a file, so `America/Chicago` was not found and the
/// panel showed UTC. The bundled copy gives the same answer on every system.
static TZDB: LazyLock<TimeZoneDatabase> = LazyLock::new(TimeZoneDatabase::bundled);

/// Looks up an IANA time zone name, such as `America/Chicago`.
pub fn time_zone(name: &str) -> Option<TimeZone> {
    TZDB.get(name).ok()
}

impl Config {
    /// Reads `config.json` and puts defaults in the fields that are not set.
    ///
    /// # Errors
    ///
    /// [`Error::Read`] when the file cannot be read, [`Error::Parse`] when it
    /// is not a valid config.
    pub fn load(path: impl AsRef<Path>) -> Result<Config, Error> {
        let path = path.as_ref();
        let bytes = fs::read(path).map_err(|source| Error::Read {
            path: path.to_owned(),
            source,
        })?;
        let mut c: Config = serde_json::from_slice(&bytes).map_err(|source| Error::Parse {
            path: path.to_owned(),
            source,
        })?;
        c.apply_defaults();
        Ok(c)
    }

    /// Replaces zero and empty values with the defaults, as the Go loader
    /// did: a board's file can hold `"weather_minutes": 0`.
    fn apply_defaults(&mut self) {
        if self.location.timezone.is_empty() {
            self.location.timezone = default_timezone();
        }
        let refresh = Refresh::default();
        if self.refresh.weather_minutes == 0 {
            self.refresh.weather_minutes = refresh.weather_minutes;
        }
        if self.refresh.calendar_minutes == 0 {
            self.refresh.calendar_minutes = refresh.calendar_minutes;
        }
        let agenda = Agenda::default();
        if self.agenda.days_ahead == 0 {
            self.agenda.days_ahead = agenda.days_ahead;
        }
        if self.agenda.max_events == 0 {
            self.agenda.max_events = agenda.max_events;
        }
    }

    /// The configured brightness, or [`DEFAULT_BRIGHTNESS`].
    pub fn brightness(&self) -> u8 {
        self.display.brightness.unwrap_or(DEFAULT_BRIGHTNESS)
    }

    /// The configured time zone, or UTC when the name is not known.
    pub fn time_zone(&self) -> TimeZone {
        time_zone(&self.location.timezone).unwrap_or(TimeZone::UTC)
    }

    /// Whether an event key is in the muted list.
    pub fn is_muted(&self, key: &str) -> bool {
        self.muted.iter().any(|m| m.key == key)
    }

    /// Adds an event to the muted list. A second mute of the same event
    /// does nothing, so a double tap cannot add a duplicate.
    pub fn mute(&mut self, m: MutedEvent) {
        if !self.is_muted(&m.key) {
            self.muted.push(m);
        }
    }

    /// Removes an event from the muted list. Returns whether it was there.
    pub fn unmute(&mut self, key: &str) -> bool {
        let before = self.muted.len();
        self.muted.retain(|m| m.key != key);
        self.muted.len() != before
    }

    /// Removes the mutes of occurrences that ended more than [`MUTE_GRACE`]
    /// ago, and returns how many were removed. Entries with no end are kept:
    /// a guessed expiry could unmute something that the user muted.
    pub fn prune_muted(&mut self, now: Timestamp) -> usize {
        let cutoff = now - MUTE_GRACE;
        let before = self.muted.len();
        self.muted.retain(|m| m.end.is_none_or(|end| end > cutoff));
        before - self.muted.len()
    }

    /// Writes the config atomically.
    ///
    /// The new content goes to a temporary file in the same directory, which
    /// is synced and then renamed over `path`. `/root` is UBI on NAND, and a
    /// torn write in a power cut would leave a board that cannot parse its
    /// own config at boot. The previous file is copied to `<path>.bak` first.
    /// The file is mode 0600: it holds the WiFi password.
    ///
    /// # Errors
    ///
    /// [`Error::Encode`] or [`Error::Write`]. On an error, `path` still holds
    /// the previous config.
    pub fn save(&self, path: impl AsRef<Path>) -> Result<(), Error> {
        let path = path.as_ref();
        let mut bytes = serde_json::to_vec_pretty(self).map_err(Error::Encode)?;
        bytes.push(b'\n');

        let dir = match path.parent() {
            Some(d) if !d.as_os_str().is_empty() => d,
            _ => Path::new("."),
        };
        let write_err = |what: &'static str, p: &Path| {
            let p = p.to_owned();
            move |source| Error::Write {
                what,
                path: p,
                source,
            }
        };

        // tempfile creates the file 0600 and deletes it on drop if the
        // rename below does not happen.
        let mut tmp = tempfile::Builder::new()
            .prefix(".config-")
            .suffix(".tmp")
            .tempfile_in(dir)
            .map_err(write_err("create temp config in", dir))?;
        tmp.write_all(&bytes)
            .map_err(write_err("write temp config", tmp.path()))?;
        // Sync before the rename: without it the rename can reach the flash
        // before the content does.
        tmp.as_file()
            .sync_all()
            .map_err(write_err("sync temp config", tmp.path()))?;

        // Copy, not rename: a rename would leave no file at `path` until the
        // install below, and a failed install would leave no config at all.
        match fs::read(path) {
            Ok(old) => write_private(&backup_path(path), &old)
                .map_err(write_err("back up config", &backup_path(path)))?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(Error::Read {
                    path: path.to_owned(),
                    source,
                });
            }
        }

        // The commit point. Before it, `path` holds the old config; after
        // it, the new one.
        tmp.persist(path)
            .map_err(|e| e.error)
            .map_err(write_err("install config", path))?;
        Ok(())
    }
}

fn backup_path(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".bak");
    PathBuf::from(s)
}

fn write_private(path: &Path, data: &[u8]) -> io::Result<()> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    opts.open(path)?.write_all(data)
}

/// Lower-cases and trims a hostname as DNS does, so "UpNext " and "upnext"
/// are the same setting.
pub fn normalize_hostname(s: &str) -> String {
    s.trim().to_ascii_lowercase()
}

/// A hostname that is not a valid DNS label. The message is shown on the
/// settings page as it is.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HostnameError {
    #[error("hostname cannot be empty")]
    Empty,
    #[error("hostname is {0} characters; the limit is {HOSTNAME_MAX_LEN}")]
    TooLong(usize),
    #[error("hostname cannot start or end with a hyphen")]
    EdgeHyphen,
    #[error("hostname may only contain letters, numbers and hyphens; {0:?} is not allowed")]
    BadChar(char),
}

/// Checks that a name is a DNS label: lower-case letters, digits and
/// interior hyphens, 1–63 characters.
///
/// This is stricter than the kernel. The board announces the name over
/// DHCP, and a DHCP server drops or changes a name that is not a label, which
/// looks like a setting that does nothing.
///
/// # Errors
///
/// A [`HostnameError`] that names the problem.
pub fn validate_hostname(s: &str) -> Result<(), HostnameError> {
    if s.is_empty() {
        return Err(HostnameError::Empty);
    }
    if s.len() > HOSTNAME_MAX_LEN {
        return Err(HostnameError::TooLong(s.len()));
    }
    if s.starts_with('-') || s.ends_with('-') {
        return Err(HostnameError::EdgeHyphen);
    }
    match s
        .chars()
        .find(|&c| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'))
    {
        Some(c) => Err(HostnameError::BadChar(c)),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_temp(body: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("config.json");
        fs::write(&p, body).unwrap();
        (dir, p)
    }

    fn load(body: &str) -> Config {
        let (_d, p) = write_temp(body);
        Config::load(&p).unwrap()
    }

    #[test]
    fn load_applies_defaults() {
        let c = load(r#"{"location":{"latitude":38.5,"longitude":-92.1}}"#);
        assert_eq!(c.refresh.weather_minutes, 15);
        assert_eq!(c.refresh.calendar_minutes, 10);
        assert_eq!(c.agenda.days_ahead, 7);
        assert_eq!(c.agenda.max_events, 40);
        assert_eq!(c.units.temperature, TemperatureUnit::Fahrenheit);
        assert_eq!(c.location.timezone, "UTC");
    }

    #[test]
    fn load_replaces_explicit_zeros_with_defaults() {
        let c = load(r#"{"refresh":{"weather_minutes":0},"location":{"timezone":""}}"#);
        assert_eq!(c.refresh.weather_minutes, 15);
        assert_eq!(c.location.timezone, "UTC");
    }

    #[test]
    fn load_respects_explicit_values() {
        let c = load(
            r#"{"refresh":{"weather_minutes":30,"calendar_minutes":5},
                "units":{"temperature":"celsius"}}"#,
        );
        assert_eq!(c.refresh.weather_minutes, 30);
        assert_eq!(c.refresh.calendar_minutes, 5);
        assert_eq!(c.units.temperature, TemperatureUnit::Celsius);
    }

    #[test]
    fn unknown_timezone_falls_back_to_utc() {
        let c = load(r#"{"location":{"timezone":"Not/AZone"}}"#);
        assert_eq!(c.time_zone(), TimeZone::UTC);
    }

    #[test]
    fn known_timezone_resolves_from_the_bundled_database() {
        let c = load(r#"{"location":{"timezone":"America/Chicago"}}"#);
        assert_eq!(c.time_zone().iana_name(), Some("America/Chicago"));
    }

    #[test]
    fn load_errors_on_bad_json_and_missing_file() {
        let (_d, p) = write_temp("{not json");
        assert!(matches!(Config::load(&p), Err(Error::Parse { .. })));
        assert!(matches!(
            Config::load("/nonexistent/config.json"),
            Err(Error::Read { .. })
        ));
    }

    #[test]
    fn load_new_sections() {
        let c = load(
            r#"{"wifi": {"ssid": "HomeNet", "password": "secret"},
                "portal": {"password_hash": "abc123"},
                "display": {"brightness": 120}}"#,
        );
        assert_eq!(c.wifi.ssid, "HomeNet");
        assert_eq!(c.wifi.password, "secret");
        assert_eq!(c.portal.password_hash, "abc123");
        assert_eq!(c.display.brightness, Some(120));
    }

    #[test]
    fn brightness_defaults_and_clamps() {
        let c = load("{}");
        assert_eq!(c.display.brightness, None);
        assert_eq!(c.brightness(), 200);

        // An explicit 0 is "screen off", not "use the default".
        let c = load(r#"{"display":{"brightness":0}}"#);
        assert_eq!(c.display.brightness, Some(0));
        assert_eq!(c.brightness(), 0);

        assert_eq!(load(r#"{"display":{"brightness":-10}}"#).brightness(), 0);
        assert_eq!(load(r#"{"display":{"brightness":999}}"#).brightness(), 255);
        assert_eq!(load(r#"{"display":{"brightness":null}}"#).brightness(), 200);
    }

    #[test]
    fn removed_keys_are_ignored() {
        let (_d, p) = write_temp(
            r#"{"location": {"name": "Home", "timezone": "UTC"},
                "units": {"wind_speed": "mph", "precipitation": "inch"}}"#,
        );
        Config::load(&p).expect("removed keys must be ignored, not rejected");
    }

    #[test]
    fn save_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("config.json");
        let mut c = Config::default();
        c.location.timezone = "America/Chicago".into();
        c.location.latitude = 38.5;
        c.wifi.ssid = "HomeNet".into();
        c.display.brightness = Some(120);
        c.calendars = vec![CalendarSource {
            name: "Work".into(),
            color: "#4f9cff".into(),
            url: "https://example.com/c.ics".into(),
            ..Default::default()
        }];
        c.muted = vec![MutedEvent {
            key: "uid|2026-01-01T10:00:00Z".into(),
            title: "Standup".into(),
            start: Some("2026-01-01T10:00:00Z".parse().unwrap()),
            end: None,
            muted_at: Some("2026-01-01T09:00:00Z".parse().unwrap()),
        }];
        c.save(&p).unwrap();
        assert_eq!(Config::load(&p).unwrap(), c);
    }

    #[cfg(unix)]
    #[test]
    fn save_writes_mode_0600() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("config.json");
        Config::default().save(&p).unwrap();
        Config::default().save(&p).unwrap();
        for f in [p.clone(), backup_path(&p)] {
            let mode = fs::metadata(&f).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{}", f.display());
        }
    }

    #[test]
    fn save_leaves_no_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        Config::default()
            .save(dir.path().join("config.json"))
            .unwrap();
        for e in fs::read_dir(dir.path()).unwrap() {
            let name = e.unwrap().file_name();
            assert!(!name.to_string_lossy().ends_with(".tmp"), "{name:?}");
        }
    }

    #[test]
    fn save_keeps_previous_as_backup() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("config.json");
        let mut first = Config::default();
        first.location.timezone = "UTC".into();
        first.save(&p).unwrap();
        let mut second = Config::default();
        second.location.timezone = "America/Chicago".into();
        second.save(&p).unwrap();
        let bak = Config::load(backup_path(&p)).unwrap();
        assert_eq!(bak.location.timezone, "UTC");
    }

    #[cfg(unix)]
    #[test]
    fn save_failure_leaves_previous_config() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("config.json");
        let mut old = Config::default();
        old.location.timezone = "UTC".into();
        old.save(&p).unwrap();

        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o555)).unwrap();
        let mut new = Config::default();
        new.location.timezone = "America/Chicago".into();
        let result = new.save(&p);
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();

        assert!(result.is_err(), "save into a read-only directory");
        assert_eq!(Config::load(&p).unwrap().location.timezone, "UTC");
    }

    #[test]
    fn existing_config_loads_as_ical() {
        let c = load(
            r##"{"calendars":[
                {"name":"Personal","color":"#8b97ab","url":"https://example.com/a.ics"},
                {"name":"Work","color":"#4f9cff","url":"https://example.com/b.ics"}]}"##,
        );
        assert_eq!(c.calendars.len(), 2);
        for src in &c.calendars {
            assert_eq!(src.kind, SourceKind::Ical);
            assert!(!src.url.is_empty());
        }
    }

    #[test]
    fn mixed_kinds_round_trip() {
        let c = load(
            r##"{"calendars":[
                {"name":"Legacy","color":"#111","url":"https://example.com/a.ics"},
                {"name":"Personal","color":"#222","kind":"google","cal_id":"me@example.com","account":"me@example.com"},
                {"name":"Work","color":"#333","kind":"google","cal_id":"work@example.com","account":"me@example.com"}]}"##,
        );
        let got: Vec<_> = c
            .calendars
            .iter()
            .map(|s| (s.kind, s.cal_id.as_str(), s.account.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                (SourceKind::Ical, "", ""),
                (SourceKind::Google, "me@example.com", "me@example.com"),
                (SourceKind::Google, "work@example.com", "me@example.com"),
            ]
        );
        // Writing back must not add keys to the iCal source, so an untouched
        // config stays byte-stable through a portal save.
        let blob = serde_json::to_string(&c.calendars[0]).unwrap();
        for absent in ["kind", "cal_id", "account"] {
            assert!(!blob.contains(&format!("\"{absent}\"")), "{blob}");
        }
    }

    #[test]
    fn go_zero_times_read_as_none_and_write_back() {
        let c = load(
            r#"{"muted":[{"key":"k","title":"t","start":"2026-01-01T10:00:00Z",
                "end":"0001-01-01T00:00:00Z","muted_at":"2026-01-01T09:00:00-06:00"}]}"#,
        );
        let m = &c.muted[0];
        assert_eq!(m.end, None);
        assert_eq!(m.muted_at, Some("2026-01-01T15:00:00Z".parse().unwrap()));
        let blob = serde_json::to_string(m).unwrap();
        assert!(blob.contains(r#""end":"0001-01-01T00:00:00Z""#), "{blob}");
    }

    #[test]
    fn mute_is_idempotent_and_unmute_reports() {
        let mut c = Config::default();
        let m = MutedEvent {
            key: "a".into(),
            title: String::new(),
            start: None,
            end: None,
            muted_at: None,
        };
        c.mute(m.clone());
        c.mute(m);
        assert_eq!(c.muted.len(), 1);
        assert!(c.is_muted("a"));
        assert!(c.unmute("a"));
        assert!(!c.unmute("a"));
    }

    #[test]
    fn prune_keeps_recent_and_undated_mutes() {
        let now: Timestamp = "2026-06-10T12:00:00Z".parse().unwrap();
        let ev = |key: &str, end: Option<&str>| MutedEvent {
            key: key.into(),
            title: String::new(),
            start: None,
            end: end.map(|e| e.parse().unwrap()),
            muted_at: None,
        };
        let mut c = Config {
            muted: vec![
                ev("old", Some("2026-06-09T11:00:00Z")),
                ev("in-grace", Some("2026-06-09T13:00:00Z")),
                ev("undated", None),
                ev("future", Some("2026-06-11T00:00:00Z")),
            ],
            ..Default::default()
        };
        assert_eq!(c.prune_muted(now), 1);
        let keys: Vec<_> = c.muted.iter().map(|m| m.key.as_str()).collect();
        assert_eq!(keys, ["in-grace", "undated", "future"]);
    }

    #[test]
    fn hostname_rules() {
        assert_eq!(normalize_hostname("  UpNext "), "upnext");
        assert_eq!(validate_hostname("upnext-1"), Ok(()));
        assert_eq!(validate_hostname(""), Err(HostnameError::Empty));
        assert_eq!(
            validate_hostname(&"a".repeat(64)),
            Err(HostnameError::TooLong(64))
        );
        assert_eq!(validate_hostname("-a"), Err(HostnameError::EdgeHyphen));
        assert_eq!(validate_hostname("a-"), Err(HostnameError::EdgeHyphen));
        assert_eq!(validate_hostname("a_b"), Err(HostnameError::BadChar('_')));
        assert_eq!(validate_hostname("Ab"), Err(HostnameError::BadChar('A')));
    }
}
