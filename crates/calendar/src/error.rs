//! The error of a fetch.

/// A fetch failed. Every failure is an error, never an empty calendar: an
/// empty agenda cannot be told apart from a free day, and an error at least
/// marks the panel stale.
///
/// `context` names the calendar (`calendar "Work"`) or the account
/// (`google "me@example.com"`). It never holds an iCal URL, as that URL
/// carries the private key of the feed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{context}: request failed")]
    Request {
        context: String,
        #[source]
        source: Box<ureq::Error>,
    },
    #[error("{context}: http status {status}")]
    Status { context: String, status: u16 },
    #[error("{context}: reading the response")]
    Read {
        context: String,
        #[source]
        source: std::io::Error,
    },
    /// The feed is larger than the cap. An error and not a silent trim: a
    /// short read parses as a calendar whose last events were deleted.
    #[error("{context}: feed exceeds maximum size (over {limit} bytes)")]
    Truncated { context: String, limit: usize },
    #[error("{context}: google source has no cal_id")]
    NoCalId { context: String },
    #[error("{context}: no google token source configured")]
    NoTokenSource { context: String },
    /// The token source failed. The source error is kept so that the caller
    /// can tell "reconnect the account" from a transient failure with
    /// `downcast_ref`.
    #[error("{context}: getting an access token")]
    Token {
        context: String,
        #[source]
        source: Box<dyn std::error::Error + Send + Sync + 'static>,
    },
    #[error("{context}: google api: {message}")]
    Api { context: String, message: String },
    #[error("{context}: decoding the response")]
    Decode {
        context: String,
        #[source]
        source: serde_json::Error,
    },
    #[error("{context}: more than {max} pages of results")]
    TooManyPages { context: String, max: usize },
}

impl Error {
    /// The token source error, if this is one, for a `downcast_ref` by the
    /// caller.
    pub fn token_error(&self) -> Option<&(dyn std::error::Error + Send + Sync + 'static)> {
        match self {
            Error::Token { source, .. } => Some(source.as_ref()),
            _ => None,
        }
    }
}
