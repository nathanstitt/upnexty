//! The stored token and its on-disk JSON shape.

use std::fmt;

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};

/// How far before expiry a token is treated as expired.
///
/// A frame takes seconds on this hardware and the calendar fetch is inside
/// it, and a fetch cycle walks every calendar behind the same token, one
/// after the other, on a slow link. Two minutes, not Google's suggested one:
/// the cost is at most one extra refresh an hour.
pub(crate) const REFRESH_SKEW: SignedDuration = SignedDuration::from_secs(120);

/// What is in `<dir>/<account>.json`. The field names and time format are
/// the ones the Go version wrote, so a board keeps its tokens across the port.
///
/// Expiry is an absolute instant, not Google's `expires_in`: a duration means
/// nothing without the arrival time. The board has no RTC and boots at 1970,
/// so a token saved before `rdate` has a wrong expiry. That is safe: an expiry
/// in the past causes a refresh, which is what recovers.
#[derive(Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct StoredToken {
    /// The email address this token authorises. Also in the file, not only
    /// in its name, so a token copied to the wrong name can be detected.
    #[serde(default)]
    pub account: String,

    /// The long-lived credential. Never log, show, or put in an error.
    #[serde(default)]
    pub refresh_token: String,

    /// The ~1h bearer token. Persisted so a dashboard restart does not spend
    /// a refresh.
    #[serde(default)]
    pub access_token: String,

    /// When `access_token` stops working. `None` is treated as expired.
    #[serde(default, with = "go_time", skip_serializing_if = "Option::is_none")]
    pub expiry: Option<Timestamp>,

    /// What Google says was granted (not always what was asked for). A
    /// calendar that 403s with a valid token is a scope problem; this is the
    /// only record of it on the board.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub scope: String,

    /// When the account was first authorised; refreshes keep it. While the
    /// OAuth app is in "testing" status, Google expires the refresh token 7
    /// days after this.
    #[serde(default, with = "go_time", skip_serializing_if = "Option::is_none")]
    pub obtained: Option<Timestamp>,
}

impl StoredToken {
    /// True when the access token can be used at `now`, with the skew margin.
    /// A token with no expiry is expired: refreshing a good token costs one
    /// request, trusting a dead one costs a failed fetch.
    #[must_use]
    pub fn valid(&self, now: Timestamp) -> bool {
        let Some(expiry) = self.expiry else {
            return false;
        };
        !self.access_token.is_empty()
            && now
                .checked_add(REFRESH_SKEW)
                .is_ok_and(|deadline| deadline < expiry)
    }
}

/// Redacts the two credentials.
impl fmt::Debug for StoredToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredToken")
            .field("account", &self.account)
            .field("refresh_token", &redacted(&self.refresh_token))
            .field("access_token", &redacted(&self.access_token))
            .field("expiry", &self.expiry)
            .field("scope", &self.scope)
            .field("obtained", &self.obtained)
            .finish()
    }
}

pub(crate) fn redacted(secret: &str) -> &'static str {
    if secret.is_empty() { "" } else { "<redacted>" }
}

/// `Option<Timestamp>` as RFC 3339. Go wrote its zero time
/// (`0001-01-01T00:00:00Z`) for an unset value; that reads as `None`.
mod go_time {
    use jiff::Timestamp;
    use serde::{Deserialize, Deserializer, Serializer, de::Error as _};

    /// Go's zero `time.Time`, in Unix seconds.
    const GO_ZERO_SECONDS: i64 = -62_135_596_800;

    pub(super) fn serialize<S: Serializer>(t: &Option<Timestamp>, s: S) -> Result<S::Ok, S::Error> {
        match t {
            Some(t) => s.collect_str(t),
            None => s.serialize_none(),
        }
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<Option<Timestamp>, D::Error> {
        let Some(text) = Option::<String>::deserialize(d)? else {
            return Ok(None);
        };
        let t: Timestamp = text.parse().map_err(D::Error::custom)?;
        Ok((t.as_second() > GO_ZERO_SECONDS).then_some(t))
    }
}
