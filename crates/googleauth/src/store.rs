//! The per-account token store and refresh.

use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use serde::Deserialize;

use crate::clock::{Clock, SystemClock};
use crate::deviceflow::{DEFAULT_DEVICE_CODE_URL, DEFAULT_USER_INFO_URL};
use crate::http;
use crate::token::StoredToken;
use crate::{Error, Result};

/// Google's OAuth 2.0 token endpoint.
pub const DEFAULT_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";

/// Where tokens live on the board. `/root` is the persistent UBI volume;
/// `/tmp` and `/var` are tmpfs and would lose the grant at each reboot.
pub const DEFAULT_DIR: &str = "/root/google-tokens";

/// The endpoints this crate calls. Tests point them at a local server: the
/// `invalid_grant`, pending, `slow_down` and expiry paths cannot be reached
/// against Google without burning a credential or waiting 30 minutes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoints {
    pub token: String,
    pub device_code: String,
    pub user_info: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            token: DEFAULT_TOKEN_URL.to_owned(),
            device_code: DEFAULT_DEVICE_CODE_URL.to_owned(),
            user_info: DEFAULT_USER_INFO_URL.to_owned(),
        }
    }
}

/// Identifies the OAuth application and locates the store.
///
/// The client id and secret identify the app, not the user, and every
/// account shares them.
#[derive(Clone)]
pub struct Config {
    pub dir: PathBuf,
    pub client_id: String,
    pub client_secret: String,
    pub endpoints: Endpoints,
    /// Timeout of each request. A stalled TLS handshake on a weak AP must not
    /// hang a refresh, which is called from the render path.
    pub timeout: Duration,
}

impl Config {
    /// Google's endpoints and a 30s request timeout.
    pub fn new(
        dir: impl Into<PathBuf>,
        client_id: impl Into<String>,
        client_secret: impl Into<String>,
    ) -> Self {
        Self {
            dir: dir.into(),
            client_id: client_id.into(),
            client_secret: client_secret.into(),
            endpoints: Endpoints::default(),
            timeout: Duration::from_secs(30),
        }
    }
}

/// Redacts the client secret.
impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("dir", &self.dir)
            .field("client_id", &self.client_id)
            .field(
                "client_secret",
                &crate::token::redacted(&self.client_secret),
            )
            .field("endpoints", &self.endpoints)
            .field("timeout", &self.timeout)
            .finish()
    }
}

/// The token store. Cheap to clone; the clones share state.
///
/// Safe for concurrent use: the dashboard fetches calendars on several
/// threads and two sources can share one account, so two refreshes of one
/// credential at the same time is the normal case.
#[derive(Clone)]
pub struct Store {
    pub(crate) inner: Arc<Inner>,
}

pub(crate) struct Inner {
    pub(crate) cfg: Config,
    pub(crate) agent: ureq::Agent,
    pub(crate) clock: Arc<dyn Clock>,
    /// One lock for each account file. The map lock is held only to find the
    /// entry, never across a network call, so one account's slow refresh
    /// does not block another account. The account lock is held across the
    /// refresh: the second caller then reads the first caller's new token
    /// instead of spending a second refresh on the same grant.
    locks: Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>,
}

impl fmt::Debug for Store {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Store")
            .field("cfg", &self.inner.cfg)
            .finish_non_exhaustive()
    }
}

impl Store {
    /// Opens the store on the system clock. Creates the directory with mode
    /// 0700, and tightens an existing one: the mode is the only thing between
    /// the tokens and any other process on the board.
    pub fn new(cfg: Config) -> Result<Self> {
        Self::with_clock(cfg, Arc::new(SystemClock))
    }

    /// [`Store::new`] with a given clock, for tests.
    pub fn with_clock(cfg: Config, clock: Arc<dyn Clock>) -> Result<Self> {
        if cfg.dir.as_os_str().is_empty() {
            return Err(Error::Config("dir is required"));
        }
        fs::create_dir_all(&cfg.dir).map_err(|e| Error::io("create token dir", e))?;
        // create_dir_all keeps the mode of an existing directory.
        fs::set_permissions(&cfg.dir, fs::Permissions::from_mode(0o700))
            .map_err(|e| Error::io("set token dir permissions", e))?;
        let agent = ureq::AgentBuilder::new().timeout(cfg.timeout).build();
        Ok(Self {
            inner: Arc::new(Inner {
                cfg,
                agent,
                clock,
                locks: Mutex::new(HashMap::new()),
            }),
        })
    }

    /// The store directory.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.inner.cfg.dir
    }

    /// Where an account's token is stored, so the portal and a person on adb
    /// look at the name this crate writes.
    pub fn path(&self, account: &str) -> Result<PathBuf> {
        Ok(self.inner.cfg.dir.join(file_name(account)?))
    }

    fn lock(&self, path: &Path) -> Arc<Mutex<()>> {
        let mut locks = self
            .inner
            .locks
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        Arc::clone(locks.entry(path.to_owned()).or_default())
    }

    /// Writes a token, replacing the account's old one. Atomic (temp file,
    /// fsync, rename): this file is the only copy of a credential that took a
    /// phone and a typed code to get, and a power cut must not truncate it.
    pub fn save(&self, tok: &StoredToken) -> Result<()> {
        let path = self.path(&tok.account)?;
        if tok.refresh_token.is_empty() {
            return Err(Error::NoRefreshToken);
        }
        let lock = self.lock(&path);
        let _guard = hold(&lock);
        write_token_file(&path, tok)
    }

    /// Reads an account's token without a refresh. For the portal's account
    /// list and for tests; use [`Store::access_token`] for a usable token.
    pub fn load(&self, account: &str) -> Result<StoredToken> {
        let path = self.path(account)?;
        let lock = self.lock(&path);
        let _guard = hold(&lock);
        read_token_file(&path)
    }

    /// Removes an account's token. A missing token is success: the portal
    /// form can be submitted twice.
    pub fn delete(&self, account: &str) -> Result<()> {
        let path = self.path(account)?;
        let lock = self.lock(&path);
        let _guard = hold(&lock);
        match fs::remove_file(&path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(Error::io("delete token", e)),
            _ => Ok(()),
        }
    }

    /// The accounts with a stored token, as the user typed them.
    ///
    /// The names come from inside the files: the file name is sanitised and
    /// lower-cased and cannot be turned back. A file that does not parse is
    /// skipped, so one corrupt token does not hide the healthy accounts.
    pub fn accounts(&self) -> Result<Vec<String>> {
        let entries = match fs::read_dir(&self.inner.cfg.dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(Error::io("list tokens", e)),
        };
        let mut out = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|e| Error::io("list tokens", e))?;
            let path = entry.path();
            if !entry.file_type().is_ok_and(|t| t.is_file())
                || path.extension().is_none_or(|ext| ext != "json")
            {
                continue;
            }
            if let Ok(tok) = read_token_file(&path)
                && !tok.account.is_empty()
            {
                out.push(tok.account);
            }
        }
        out.sort();
        Ok(out)
    }

    /// A usable bearer token for the account, refreshed first when it is
    /// expired or within two minutes of expiry.
    pub fn access_token(&self, account: &str) -> Result<String> {
        Ok(self.ensure_fresh(account)?.access_token)
    }

    /// [`Store::access_token`] with the whole record, for callers that also
    /// want the scope or the times.
    pub fn ensure_fresh(&self, account: &str) -> Result<StoredToken> {
        let path = self.path(account)?;
        let lock = self.lock(&path);
        // Held across the refresh on purpose; see `Inner::locks`.
        let _guard = hold(&lock);

        let tok = read_token_file(&path)?;
        if tok.valid(self.inner.clock.now()) {
            return Ok(tok);
        }
        let refreshed = self.refresh(&tok)?;
        if let Err(e) = write_token_file(&path, &refreshed) {
            // The refresh worked; only the write failed. Give the caller its
            // working hour; the next refresh tries the write again. Failing
            // here would turn a full NAND into a dead calendar.
            tracing::warn!(account, error = %e, "could not persist a refreshed google token");
        }
        Ok(refreshed)
    }

    /// Exchanges the refresh token for a new access token. The result keeps
    /// the account, the refresh token and `obtained`; it takes the access
    /// token, expiry and scope from the response, and a refresh token only
    /// when Google rotated it.
    fn refresh(&self, tok: &StoredToken) -> Result<StoredToken> {
        let cfg = &self.inner.cfg;
        let resp = http::post_form(
            &self.inner.agent,
            &cfg.endpoints.token,
            &[
                ("client_id", &cfg.client_id),
                ("client_secret", &cfg.client_secret),
                ("refresh_token", &tok.refresh_token),
                ("grant_type", "refresh_token"),
            ],
        )
        // A transport error says nothing about the grant: the board boots
        // with no network and a weak AP drops requests all day.
        .map_err(|e| Error::transient_from("cannot reach google token endpoint", e))?;

        // A decode failure is not decided here: the status comes first, and a
        // captive portal's HTML 200 must not read as a success.
        let parsed = serde_json::from_slice::<TokenResponse>(&resp.body).ok();
        let (access_token, expires_in) = classify(resp.status, parsed.as_ref())?;
        let tr = parsed.unwrap_or_default();

        let mut out = tok.clone();
        out.access_token = access_token;
        // From the local clock: if it is wrong, the expiry is wrong in the
        // same direction, and an early expiry costs only a redundant refresh.
        out.expiry = Some(expiry_after(self.inner.clock.now(), expires_in)?);
        if !tr.scope.is_empty() {
            out.scope = tr.scope;
        }
        if !tr.refresh_token.is_empty() {
            out.refresh_token = tr.refresh_token;
        }
        Ok(out)
    }
}

fn hold(lock: &Mutex<()>) -> MutexGuard<'_, ()> {
    // The lock guards no data, only file access, so poison means nothing.
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn expiry_after(now: Timestamp, seconds: i64) -> Result<Timestamp> {
    now.checked_add(SignedDuration::from_secs(seconds))
        .map_err(|_| Error::transient("token endpoint returned an impossible expiry"))
}

/// Maps an account to its file name in the store.
///
/// The account becomes part of a path, so it is sanitised with an allowlist:
/// letters, digits and `@ . - _ +` stay; anything else becomes `_`, separators
/// included. Non-ASCII is mapped too, because UBIFS and APFS disagree on
/// Unicode normalisation. Case is folded: email addresses are case-insensitive
/// in practice, and host-side development can run on a case-insensitive file
/// system. The name is not a hash because a person reads this directory on adb
/// to see which account is broken.
pub(crate) fn file_name(account: &str) -> Result<String> {
    let lower = account.trim().to_lowercase();
    if lower.is_empty() {
        return Err(Error::InvalidAccount(account.to_owned()));
    }
    let name: String = lower
        .chars()
        .map(|c| match c {
            'a'..='z' | '0'..='9' | '@' | '.' | '-' | '_' | '+' => c,
            _ => '_',
        })
        .collect();
    // The allowlist cannot make a separator, so "." and ".." (and anything
    // that becomes only dots) are the only traversal shapes left.
    if name.chars().all(|c| c == '.') {
        return Err(Error::InvalidAccount(account.to_owned()));
    }
    Ok(name + ".json")
}

fn write_token_file(path: &Path, tok: &StoredToken) -> Result<()> {
    let mut json =
        serde_json::to_vec_pretty(tok).map_err(|e| Error::io("encode token", e.into()))?;
    json.push(b'\n');

    // Same directory as the target, so the rename stays on one file system.
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let mut tmp = tempfile::Builder::new()
        .prefix(".token-")
        .suffix(".tmp")
        .tempfile_in(dir)
        .map_err(|e| Error::io("create temp token", e))?;
    tmp.write_all(&json)
        .map_err(|e| Error::io("write temp token", e))?;
    // Rename does not order the data before itself; without the sync a power
    // loss can keep the rename and lose the contents.
    tmp.as_file()
        .sync_all()
        .map_err(|e| Error::io("sync temp token", e))?;
    // tempfile already uses 0600; state it so the guarantee does not depend
    // on that default.
    tmp.as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))
        .map_err(|e| Error::io("set token permissions", e))?;
    tmp.persist(path)
        .map_err(|e| Error::io("install token", e.error))?;
    // Make the rename itself durable.
    if let Err(e) = fs::File::open(dir).and_then(|d| d.sync_all()) {
        tracing::warn!(error = %e, "could not sync the token directory");
    }
    Ok(())
}

fn read_token_file(path: &Path) -> Result<StoredToken> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(Error::NoToken),
        // Permissions, or NAND giving up on a block: not evidence that the
        // grant is dead, so the user must not be told to reconnect.
        Err(e) => return Err(Error::transient_from("read token", e)),
    };
    // Corrupt on disk: retrying reads the same bytes forever, so only the
    // user can recover. The error carries no file contents, because a
    // partly written token file holds a partial credential.
    let tok: StoredToken = serde_json::from_slice(&bytes)
        .map_err(|_| Error::needs_reauth("stored token is unreadable"))?;
    if tok.refresh_token.is_empty() {
        return Err(Error::needs_reauth("stored token has no refresh token"));
    }
    Ok(tok)
}

/// Google's token endpoint reply, success and error in one shape: the status
/// alone does not tell "this grant is dead" from "this request was bad".
#[derive(Default, Deserialize)]
#[serde(default)]
pub(crate) struct TokenResponse {
    pub access_token: String,
    pub expires_in: i64,
    pub scope: String,
    /// Often absent on a refresh: Google sends one only when it rotates the
    /// grant. Copying it blindly would blank the stored refresh token and
    /// kill the credential an hour later.
    pub refresh_token: String,
    pub error: String,
    pub error_description: String,
}

/// Turns a refresh response into the access token and its lifetime, or an
/// error.
///
/// Only `invalid_grant` is terminal. Every other failure is transient, also
/// `invalid_client` and `invalid_request`: telling the user to reconnect
/// because the client secret is mistyped sends them to fix the wrong thing,
/// and the retry cost is bounded by the calendar interval. The device flow's
/// `authorization_pending` is transient too, so it can never inherit "give
/// up forever".
fn classify(status: u16, tr: Option<&TokenResponse>) -> Result<(String, i64)> {
    if let Some(tr) = tr
        && tr.error == "invalid_grant"
    {
        // Google's description is a short English phrase with no credential
        // in it, and the only thing that tells the ways a grant dies apart.
        return Err(Error::NeedsReauth {
            detail: (!tr.error_description.is_empty()).then(|| tr.error_description.clone()),
        });
    }
    if status != 200 {
        return Err(match tr.filter(|tr| !tr.error.is_empty()) {
            Some(tr) => Error::transient(format!(
                "token endpoint returned {} (HTTP {status})",
                tr.error
            )),
            None => Error::transient(format!("token endpoint returned HTTP {status}")),
        });
    }
    // A 200 that is not our JSON is a captive portal or a proxy.
    let tr =
        tr.ok_or_else(|| Error::transient("token endpoint returned an unreadable response"))?;
    if tr.access_token.is_empty() {
        return Err(Error::transient("token endpoint returned no access token"));
    }
    // A zero expiry stores a token that is invalid at once: a refresh on
    // every fetch.
    if tr.expires_in <= 0 {
        return Err(Error::transient("token endpoint returned no expiry"));
    }
    Ok((tr.access_token.clone(), tr.expires_in))
}
