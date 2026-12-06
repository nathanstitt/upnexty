//! Google OAuth tokens: one file for each account, refresh against Google's
//! token endpoint, and the RFC 8628 device flow that gets the first token.
//!
//! Tokens are kept one file per account, not in `config.json`. The portal
//! serves config-derived state to a browser, and a refresh token is a bearer
//! credential that must never reach a page. A refresh failure is also per
//! account: one dead grant must not stop another account's calendars. Separate
//! files make both properties structural.
//!
//! No token value is ever logged, put in an error, or shown by `Debug`.

mod clock;
mod deviceflow;
mod http;
mod store;
mod token;

#[cfg(test)]
mod tests;

pub use clock::{CancelToken, Clock, SystemClock};
pub use deviceflow::{
    CALENDAR_READONLY_SCOPE, DEFAULT_DEVICE_CODE_URL, DEFAULT_USER_INFO_URL, DeviceAuth,
    DeviceFlow, FlowState,
};
pub use store::{Config, DEFAULT_DIR, DEFAULT_TOKEN_URL, Endpoints, Store};
pub use token::StoredToken;

/// Boxed cause of a transient failure.
pub type Cause = Box<dyn std::error::Error + Send + Sync + 'static>;

/// Every failure of this crate.
///
/// The variant drives retry policy. [`Error::NeedsReauth`] must not be
/// retried on the 30s calendar cadence: the credential cannot recover, and
/// 2,880 requests a day against a dead grant is how a small project meets
/// Google's quota limits. [`Error::Transient`] may well work on the next try.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// No token is stored for the account. Same user action as
    /// `NeedsReauth`; only the wording differs ("connect" against
    /// "reconnect").
    #[error("no stored google token for account")]
    NoToken,

    /// The credential will never work again without the user. Google says
    /// this with `invalid_grant`: a revoked grant, a password change, or the
    /// 7-day refresh-token expiry of an OAuth app in "testing" status.
    #[error("google account needs to be reconnected{}", suffix(.detail))]
    NeedsReauth { detail: Option<String> },

    /// A failure that may succeed on the next try: no network, DNS, a 5xx,
    /// a timeout. The board boots without a network, so this is the normal
    /// state at startup.
    #[error("temporary google authorization failure: {reason}")]
    Transient {
        reason: String,
        #[source]
        source: Option<Cause>,
    },

    /// The device code timed out before the user finished. Nothing is
    /// broken; the user has to press the button again.
    #[error("the sign-in code expired before it was used")]
    AuthorizationExpired,

    /// The account name cannot be made into a file name.
    #[error("account {0:?} has no usable characters")]
    InvalidAccount(String),

    /// A token without a refresh token is a 1h credential that cannot be
    /// renewed; it is refused where the mistake is still traceable.
    #[error("refusing to save a token with no refresh token")]
    NoRefreshToken,

    /// The store configuration is not usable.
    #[error("invalid token store configuration: {0}")]
    Config(&'static str),

    /// A file-system operation on the store failed.
    #[error("{context}")]
    Io {
        context: &'static str,
        #[source]
        source: std::io::Error,
    },
}

fn suffix(detail: &Option<String>) -> String {
    detail
        .as_deref()
        .map(|d| format!(": {d}"))
        .unwrap_or_default()
}

impl Error {
    pub(crate) fn transient(reason: impl Into<String>) -> Self {
        Self::Transient {
            reason: reason.into(),
            source: None,
        }
    }

    pub(crate) fn transient_from(reason: impl Into<String>, source: impl Into<Cause>) -> Self {
        Self::Transient {
            reason: reason.into(),
            source: Some(source.into()),
        }
    }

    pub(crate) fn needs_reauth(detail: impl Into<String>) -> Self {
        Self::NeedsReauth {
            detail: Some(detail.into()),
        }
    }

    pub(crate) fn io(context: &'static str, source: std::io::Error) -> Self {
        Self::Io { context, source }
    }

    /// True when only the user can fix this: connect or reconnect the
    /// account. The caller should back off for a long time.
    #[must_use]
    pub fn needs_user(&self) -> bool {
        matches!(self, Self::NoToken | Self::NeedsReauth { .. })
    }

    /// True when a retry on the normal cadence can succeed.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        matches!(self, Self::Transient { .. })
    }
}

/// Result type of this crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;
