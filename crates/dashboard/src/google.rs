//! The Google token source that the calendar fetch and the portal share.
//!
//! One instance, because the re-auth backoff that it holds is meaningful
//! only when both see the same state: a reconnect in the portal must clear
//! the block that the fetch loop set.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use anyhow::Context as _;
use jiff::{SignedDuration, Timestamp};
use serde::Deserialize;
use upnext_googleauth as googleauth;

/// The OAuth client credentials. Absent means no Google calendars.
pub const CLIENT_FILE: &str = "/root/google-client.json";

/// How long an account that needs the user is left alone. Without it, a
/// revoked account costs a refresh request on each fetch, for ever.
const REAUTH_RETRY: SignedDuration = SignedDuration::from_hours(1);

#[derive(Debug, thiserror::Error)]
pub enum TokenError {
    #[error("google account needs to be reconnected (retrying in {}m)", .0.as_mins())]
    Blocked(SignedDuration),
    #[error(transparent)]
    Auth(#[from] googleauth::Error),
}

pub struct Linker {
    store: googleauth::Store,
    /// When each account was first seen to need the user.
    reauth: Mutex<HashMap<String, Timestamp>>,
    now: fn() -> Timestamp,
}

impl Linker {
    pub fn new(store: googleauth::Store) -> Self {
        Self::with_clock(store, Timestamp::now)
    }

    fn with_clock(store: googleauth::Store, now: fn() -> Timestamp) -> Self {
        Linker {
            store,
            reauth: Mutex::default(),
            now,
        }
    }

    /// Reads the client credentials and opens the token store. `Ok(None)`
    /// when the file does not exist: the normal case for an iCal-only board.
    ///
    /// # Errors
    ///
    /// The file exists and is not usable.
    pub fn load(client_file: &Path) -> anyhow::Result<Option<Linker>> {
        #[derive(Deserialize)]
        struct Client {
            #[serde(default)]
            client_id: String,
            #[serde(default)]
            client_secret: String,
        }
        let raw = match std::fs::read(client_file) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(e).with_context(|| {
                    format!("google client credentials {}", client_file.display())
                });
            }
        };
        let c: Client = serde_json::from_slice(&raw)
            .with_context(|| format!("google client credentials {}", client_file.display()))?;
        anyhow::ensure!(
            !c.client_id.is_empty() && !c.client_secret.is_empty(),
            "google client credentials {} have no client_id/client_secret",
            client_file.display()
        );
        let store = googleauth::Store::new(googleauth::Config::new(
            googleauth::DEFAULT_DIR,
            c.client_id,
            c.client_secret,
        ))?;
        Ok(Some(Linker::new(store)))
    }

    pub fn store(&self) -> &googleauth::Store {
        &self.store
    }

    fn reauth(&self) -> std::sync::MutexGuard<'_, HashMap<String, Timestamp>> {
        self.reauth.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn blocked(&self, account: &str) -> Option<SignedDuration> {
        let since = *self.reauth().get(account)?;
        let left = REAUTH_RETRY - (self.now)().duration_since(since);
        left.is_positive().then_some(left)
    }

    fn record(&self, account: &str, result: &Result<String, googleauth::Error>) {
        let mut reauth = self.reauth();
        match result {
            Err(e) if e.needs_user() => {
                // The first sighting starts the hour; later ones do not
                // extend it.
                reauth.entry(account.to_owned()).or_insert_with(self.now);
            }
            _ => {
                reauth.remove(account);
            }
        }
    }

    /// Clears the backoff of an account: it was just connected or removed.
    pub fn clear(&self, account: &str) {
        self.reauth().remove(account);
    }
}

impl upnext_calendar::TokenSource for Linker {
    type Error = TokenError;

    fn access_token(&self, account: &str) -> Result<String, TokenError> {
        if let Some(left) = self.blocked(account) {
            return Err(TokenError::Blocked(left));
        }
        let result = self.store.access_token(account);
        self.record(account, &result);
        Ok(result?)
    }
}

/// A board whose clock was never set reads 1970, and Google refuses every
/// request then; the fetch would also mark accounts as needing the user.
pub fn clock_is_sane(now: Timestamp) -> bool {
    now > Timestamp::constant(1_577_836_800, 0) // 2020-01-01
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicI64, Ordering};
    use upnext_calendar::TokenSource as _;

    static NOW: AtomicI64 = AtomicI64::new(1_800_000_000);

    fn now() -> Timestamp {
        Timestamp::from_second(NOW.load(Ordering::SeqCst)).unwrap()
    }

    #[test]
    fn a_missing_account_is_blocked_for_an_hour() {
        let dir = tempfile::tempdir().unwrap();
        let store =
            googleauth::Store::new(googleauth::Config::new(dir.path(), "id", "secret")).unwrap();
        let l = Linker::with_clock(store, now);

        let e = l.access_token("me@example.com").unwrap_err();
        assert!(
            matches!(e, TokenError::Auth(googleauth::Error::NoToken)),
            "{e}"
        );

        NOW.fetch_add(30 * 60, Ordering::SeqCst);
        let e = l.access_token("me@example.com").unwrap_err();
        assert!(
            matches!(e, TokenError::Blocked(left) if left.as_mins() == 30),
            "{e}"
        );

        NOW.fetch_add(31 * 60, Ordering::SeqCst);
        assert!(matches!(
            l.access_token("me@example.com"),
            Err(TokenError::Auth(_))
        ));

        l.clear("me@example.com");
        assert!(l.blocked("me@example.com").is_none());
    }

    #[test]
    fn missing_client_file_is_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(
            Linker::load(&dir.path().join("none.json"))
                .unwrap()
                .is_none()
        );
        let p = dir.path().join("c.json");
        std::fs::write(&p, r#"{"client_id":""}"#).unwrap();
        assert!(Linker::load(&p).is_err());
    }

    #[test]
    fn the_clock_check() {
        assert!(!clock_is_sane(Timestamp::UNIX_EPOCH));
        assert!(clock_is_sane("2026-01-01T00:00:00Z".parse().unwrap()));
    }
}
