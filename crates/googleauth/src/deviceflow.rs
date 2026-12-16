//! The OAuth 2.0 device authorization grant (RFC 8628).
//!
//! The board has no browser and no keyboard. It asks Google for a short code,
//! shows it on the panel, and polls while the user types it on a phone.
//! Response shapes were verified against Google on 2026-09-14 with a "TV and
//! Limited Input device" client.

use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;

use jiff::{SignedDuration, Timestamp};
use serde::Deserialize;

use crate::clock::CancelToken;
use crate::http::{self, Response};
use crate::store::{Store, TokenResponse, expiry_after};
use crate::token::StoredToken;
use crate::{Error, Result};

/// Google's device authorization endpoint.
pub const DEFAULT_DEVICE_CODE_URL: &str = "https://oauth2.googleapis.com/device/code";

/// The only scope this application asks for. A panel that shows a calendar
/// has no reason to hold a credential that can change one.
pub const CALENDAR_READONLY_SCOPE: &str = "https://www.googleapis.com/auth/calendar.readonly";

/// Identifies the account that a token belongs to.
///
/// calendarList, not `oauth2/v2/userinfo`: userinfo needs the email or openid
/// scope, and a calendar-only token gets a bare 401 from it. That is what made
/// the first real sign-in discard its own token. The primary calendar's id is
/// the account's address, and needs no extra scope.
pub const DEFAULT_USER_INFO_URL: &str =
    "https://www.googleapis.com/calendar/v3/users/me/calendarList?minAccessRole=owner";

const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";

/// Used when Google sends no interval (or less than 1s): a hot loop against a
/// rate-limited endpoint is the alternative.
const DEFAULT_INTERVAL: SignedDuration = SignedDuration::from_secs(5);
/// RFC 8628: add 5 seconds on each `slow_down`.
const SLOW_DOWN_STEP: SignedDuration = SignedDuration::from_secs(5);
const DEFAULT_EXPIRY: SignedDuration = SignedDuration::from_mins(30);

/// A started device flow that waits for the user.
#[derive(Clone)]
pub struct DeviceAuth {
    /// What the user types, for example `VSBR-DGFB`.
    pub user_code: String,
    /// Where the user types it.
    pub verification_url: String,
    /// The board's own handle on the flow. It is the bearer of the eventual
    /// token: a secret, never shown.
    pub device_code: String,
    /// Google's requested poll period.
    pub interval: SignedDuration,
    /// When the code stops working.
    pub expiry: Timestamp,
}

/// Redacts the device code.
impl fmt::Debug for DeviceAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceAuth")
            .field("user_code", &self.user_code)
            .field("verification_url", &self.verification_url)
            .field("device_code", &crate::token::redacted(&self.device_code))
            .field("interval", &self.interval)
            .field("expiry", &self.expiry)
            .finish()
    }
}

/// The device authorization endpoint's reply. Google sends
/// `verification_url`; the RFC says `verification_uri`. Both are read, so a
/// change of spelling does not put an empty URL on the panel.
#[derive(Deserialize)]
struct DeviceCodeResponse {
    #[serde(default)]
    device_code: String,
    #[serde(default)]
    user_code: String,
    #[serde(default)]
    expires_in: i64,
    #[serde(default)]
    interval: i64,
    #[serde(default)]
    verification_url: String,
    #[serde(default)]
    verification_uri: String,
}

/// Where a device flow on its thread is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlowState {
    /// Waiting for the user.
    Polling,
    /// Signed in; the token is stored under this account.
    Connected(String),
    /// Ended without a token. The message is safe to show.
    Failed(String),
}

/// A device flow that polls on its own thread. Dropping the handle does not
/// stop the thread; call [`DeviceFlow::cancel`].
pub struct DeviceFlow {
    auth: DeviceAuth,
    cancel: CancelToken,
    state: Arc<Mutex<FlowState>>,
    thread: JoinHandle<Result<StoredToken>>,
}

impl fmt::Debug for DeviceFlow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceFlow")
            .field("auth", &self.auth)
            .field("state", &self.state())
            .finish_non_exhaustive()
    }
}

impl DeviceFlow {
    /// The code to show on the panel.
    #[must_use]
    pub fn user_code(&self) -> &str {
        &self.auth.user_code
    }

    /// Where the user types the code.
    #[must_use]
    pub fn verification_url(&self) -> &str {
        &self.auth.verification_url
    }

    /// When the code stops working.
    #[must_use]
    pub fn expiry(&self) -> Timestamp {
        self.auth.expiry
    }

    /// The current state.
    #[must_use]
    pub fn state(&self) -> FlowState {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Stops the poll at its next wait. The flow then fails as transient.
    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    /// A token that cancels this flow, for a caller that keeps it apart from
    /// the handle.
    #[must_use]
    pub fn cancel_token(&self) -> CancelToken {
        self.cancel.clone()
    }

    /// True when the thread has ended.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.thread.is_finished()
    }

    /// Blocks until the flow ends, and returns the stored token.
    pub fn wait(self) -> Result<StoredToken> {
        self.thread
            .join()
            .unwrap_or_else(|_| Err(Error::transient("sign-in thread panicked")))
    }
}

impl Store {
    /// Asks Google for a code to show on the panel, and starts polling for
    /// it on a thread.
    pub fn connect(&self) -> Result<DeviceFlow> {
        let auth = self.start_device_flow()?;
        self.spawn_device_flow(auth)
    }

    /// Asks Google for a code to show on the panel.
    pub fn start_device_flow(&self) -> Result<DeviceAuth> {
        let cfg = &self.inner.cfg;
        let resp = http::post_form(
            &self.inner.agent,
            &cfg.endpoints.device_code,
            &[
                ("client_id", &cfg.client_id),
                ("scope", CALENDAR_READONLY_SCOPE),
            ],
        )
        .map_err(|e| Error::transient_from("requesting a sign-in code", e))?;
        if resp.status != 200 {
            // Nearly always the app's own configuration (wrong client type,
            // scope not enabled). There is no account yet, so this is not
            // "reconnect your account".
            return Err(Error::transient(format!(
                "sign-in code refused: {}",
                oauth_error_message(&resp)
            )));
        }
        let dc: DeviceCodeResponse = serde_json::from_slice(&resp.body)
            .map_err(|e| Error::transient_from("decoding the sign-in code", e))?;
        if dc.device_code.is_empty() || dc.user_code.is_empty() {
            return Err(Error::transient("sign-in response carried no code"));
        }

        let interval = if dc.interval >= 1 {
            SignedDuration::from_secs(dc.interval)
        } else {
            DEFAULT_INTERVAL
        };
        let now = self.inner.clock.now();
        let expiry = if dc.expires_in > 0 {
            expiry_after(now, dc.expires_in)?
        } else {
            expiry_after(now, DEFAULT_EXPIRY.as_secs())?
        };
        let verification_url = if dc.verification_url.is_empty() {
            dc.verification_uri
        } else {
            dc.verification_url
        };
        Ok(DeviceAuth {
            user_code: dc.user_code,
            verification_url,
            device_code: dc.device_code,
            interval,
            expiry,
        })
    }

    /// Polls for `auth` on a new thread.
    pub fn spawn_device_flow(&self, auth: DeviceAuth) -> Result<DeviceFlow> {
        let cancel = CancelToken::new();
        let state = Arc::new(Mutex::new(FlowState::Polling));
        let thread = {
            let store = self.clone();
            let auth = auth.clone();
            let cancel = cancel.clone();
            let state = Arc::clone(&state);
            std::thread::Builder::new()
                .name("google-device-flow".to_owned())
                .spawn(move || {
                    let result = store.poll_device_flow(&auth, &cancel);
                    let end = match &result {
                        Ok(tok) => FlowState::Connected(tok.account.clone()),
                        Err(e) => FlowState::Failed(e.to_string()),
                    };
                    *state.lock().unwrap_or_else(PoisonError::into_inner) = end;
                    result
                })
                .map_err(|e| Error::io("start the sign-in thread", e))?
        };
        Ok(DeviceFlow {
            auth,
            cancel,
            state,
            thread,
        })
    }

    /// Waits for the user, then stores the token and returns it. Blocks for
    /// as long as the code is valid (up to 30 minutes), or until `cancel`.
    pub fn poll_device_flow(&self, auth: &DeviceAuth, cancel: &CancelToken) -> Result<StoredToken> {
        let cfg = &self.inner.cfg;
        let mut interval = if auth.interval < SignedDuration::from_secs(1) {
            DEFAULT_INTERVAL
        } else {
            auth.interval
        };
        let form = [
            ("client_id", cfg.client_id.as_str()),
            ("client_secret", cfg.client_secret.as_str()),
            ("device_code", auth.device_code.as_str()),
            ("grant_type", DEVICE_GRANT),
        ];

        loop {
            if cancel.is_cancelled() {
                return Err(cancelled());
            }
            // A transport error keeps the poll going: the board may be
            // reassociating, or the user may have just moved it onto the
            // network they sign in from. The code's expiry is the deadline.
            if let Ok(resp) = http::post_form(&self.inner.agent, &cfg.endpoints.token, &form) {
                match oauth_error_code(&resp).as_deref() {
                    None => return self.store_token_response(&resp.body),
                    // The expected answer until the user finishes.
                    Some("authorization_pending") => {}
                    Some("slow_down") => interval += SLOW_DOWN_STEP,
                    Some("expired_token") => return Err(Error::AuthorizationExpired),
                    // The user pressed "cancel" on the consent screen.
                    Some("access_denied") => {
                        return Err(Error::needs_reauth("sign-in was declined"));
                    }
                    Some(_) => {
                        return Err(Error::transient(format!(
                            "sign-in failed: {}",
                            oauth_error_message(&resp)
                        )));
                    }
                }
            }

            if !self.inner.clock.sleep(interval, cancel) {
                return Err(cancelled());
            }
            // Google normally says expired_token first, but a clock that
            // jumped (rdate after boot) or a server that never says it must
            // not leave this polling for ever.
            if self.inner.clock.now() >= auth.expiry {
                return Err(Error::AuthorizationExpired);
            }
        }
    }

    /// Turns a successful device-flow token response into a stored token
    /// under the account Google reports.
    fn store_token_response(&self, body: &[u8]) -> Result<StoredToken> {
        let tr: TokenResponse = serde_json::from_slice(body)
            .map_err(|e| Error::transient_from("decoding the sign-in token", e))?;
        if tr.access_token.is_empty() || tr.refresh_token.is_empty() {
            // Without a refresh token the grant dies in an hour, and nobody
            // stands at the board to sign in again.
            return Err(Error::transient("sign-in returned no refresh token"));
        }
        let now = self.inner.clock.now();
        let account = self.lookup_account(&tr.access_token)?;
        let tok = StoredToken {
            account,
            refresh_token: tr.refresh_token,
            expiry: Some(expiry_after(now, tr.expires_in)?),
            access_token: tr.access_token,
            scope: tr.scope,
            obtained: Some(now),
        };
        self.save(&tok)?;
        Ok(tok)
    }

    /// Asks Google which account an access token belongs to: the id of the
    /// primary calendar. The user picks the account at Google's consent
    /// screen and never types it, so the board learns it only by asking.
    fn lookup_account(&self, access_token: &str) -> Result<String> {
        #[derive(Deserialize)]
        struct List {
            #[serde(default)]
            items: Vec<Item>,
        }
        #[derive(Deserialize)]
        struct Item {
            #[serde(default)]
            id: String,
            #[serde(default)]
            primary: bool,
        }

        let resp = http::get_bearer(
            &self.inner.agent,
            &self.inner.cfg.endpoints.user_info,
            access_token,
        )
        .map_err(|e| Error::transient_from("identifying the account", e))?;
        if resp.status != 200 {
            return Err(Error::transient(format!(
                "identifying the account: {}",
                oauth_error_message(&resp)
            )));
        }
        serde_json::from_slice::<List>(&resp.body)
            .ok()
            .and_then(|list| {
                list.items
                    .into_iter()
                    .find(|it| it.primary && !it.id.is_empty())
            })
            .map(|it| it.id)
            .ok_or_else(|| Error::transient("Google did not say which account was connected"))
    }
}

fn cancelled() -> Error {
    Error::transient("sign-in cancelled")
}

#[derive(Deserialize)]
struct OAuthError {
    #[serde(default)]
    error: String,
    #[serde(default)]
    error_description: String,
}

fn parse_error(resp: &Response) -> Option<OAuthError> {
    serde_json::from_slice::<OAuthError>(&resp.body).ok()
}

/// The OAuth `error` field, or `None` for a success (a 200 with no error).
fn oauth_error_code(resp: &Response) -> Option<String> {
    match parse_error(resp) {
        Some(e) if !e.error.is_empty() => Some(e.error),
        _ if resp.status == 200 => None,
        _ => Some("unexpected_status".to_owned()),
    }
}

/// A failure for a person, preferring Google's description. Never the raw
/// body: it can echo request parameters.
fn oauth_error_message(resp: &Response) -> String {
    match parse_error(resp) {
        Some(e) if !e.error.is_empty() && !e.error_description.is_empty() => {
            format!("{} ({})", e.error, e.error_description)
        }
        Some(e) if !e.error.is_empty() => e.error,
        _ => format!("HTTP {}", resp.status),
    }
}
