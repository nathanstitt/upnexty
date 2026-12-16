//! The admin password and the session cookie.

use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::Error;

/// The name of the cookie that holds a portal session.
pub const SESSION_COOKIE: &str = "upnext_session";

/// How long a browser keeps the session cookie.
pub(crate) const SESSION_MAX_AGE_SECS: u64 = 12 * 60 * 60;

/// Hashes an admin password for `portal.password_hash` in `config.json`:
/// lower-case hex of SHA-256, the format the Go dashboard wrote.
///
/// This is a fast, unsalted hash, so a stolen config file is open to an
/// offline guess. It is kept because every board in the field has a hash in
/// this format, and the threat is a guest on the LAN, not a stolen file.
pub fn hash_password(password: &str) -> String {
    hex(&Sha256::digest(password.as_bytes()))
}

/// Whether `password` is correct.
///
/// With no hash configured, the default derived from the MAC is accepted;
/// once a hash is set, the default stops working. An empty password never
/// authenticates, and neither does anything when there is no hash and no
/// usable MAC.
pub fn check_password(password: &str, hash: &str, mac: Option<&str>) -> bool {
    if password.is_empty() {
        return false;
    }
    if hash.is_empty() {
        // The comparison leaks whether the guess has the default's length
        // (6). That is accepted under the threat model above.
        return mac
            .and_then(upnext_wifi::default_password)
            .is_some_and(|def| bool::from(password.as_bytes().ct_eq(def.as_bytes())));
    }
    bool::from(hash_password(password).as_bytes().ct_eq(hash.as_bytes()))
}

/// Mints and checks session tokens.
///
/// A token is HMAC(secret, hash ‖ 0 ‖ mac), not a random value in a server
/// side table: there is no table to grow or lock, and a password change
/// invalidates every session because the recomputed HMAC no longer matches.
/// The MAC makes the token per device while no password is set.
///
/// The secret is minted once per process, so sessions do not survive a
/// restart. A session that outlived a reboot would need a secret stored on
/// NAND; typing the password again after a reboot costs less.
#[derive(Clone)]
pub(crate) struct Sessions {
    secret: [u8; 32],
}

impl Sessions {
    /// A new secret from the OS entropy source. A failure is an error, not
    /// a fallback: a predictable secret is worse than no portal.
    pub(crate) fn new() -> Result<Self, Error> {
        let mut secret = [0u8; 32];
        getrandom::fill(&mut secret).map_err(Error::Entropy)?;
        Ok(Self { secret })
    }

    pub(crate) fn token(&self, hash: &str, mac: Option<&str>) -> String {
        let mut m = <Hmac<Sha256> as Mac>::new_from_slice(&self.secret)
            .expect("hmac accepts a key of any length");
        m.update(hash.as_bytes());
        m.update(&[0]); // hash and mac cannot run together
        m.update(mac.unwrap_or("").as_bytes());
        hex(&m.finalize().into_bytes())
    }

    pub(crate) fn is_valid(&self, token: &str, hash: &str, mac: Option<&str>) -> bool {
        !token.is_empty() && bool::from(token.as_bytes().ct_eq(self.token(hash, mac).as_bytes()))
    }
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        write!(s, "{b:02x}").expect("writing to a String cannot fail");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAC: Option<&str> = Some("54:01:4a:4c:1b:fd");

    #[test]
    fn hash_matches_go_format() {
        // sha256("hunter2"), as the Go dashboard stored it.
        assert_eq!(
            hash_password("hunter2"),
            "f52fbd32b2b3b86ff88ef6c490628285f482af15ddcb29541f94bcf526a3f6c7"
        );
    }

    #[test]
    fn mac_default_accepted_when_no_hash() {
        assert!(check_password("4c1bfd", "", MAC));
        assert!(!check_password("wrong", "", MAC));
    }

    #[test]
    fn hash_replaces_mac_default() {
        let h = hash_password("chosen-by-user");
        assert!(check_password("chosen-by-user", &h, MAC));
        assert!(!check_password("4c1bfd", &h, MAC), "default still accepted");
    }

    #[test]
    fn hash_is_not_plaintext_and_is_deterministic() {
        let h = hash_password("hunter2");
        assert_ne!(h, "hunter2");
        assert!(!h.is_empty());
        assert_eq!(hash_password("hunter2"), h);
    }

    #[test]
    fn empty_password_never_authenticates() {
        assert!(!check_password("", "", MAC));
        assert!(!check_password("", &hash_password("x"), MAC));
        assert!(!check_password("", "", None));
    }

    #[test]
    fn malformed_mac_never_authenticates() {
        for mac in ["unknown", "N/A driver", "??????", "54:01:4a:4c 1b:fd", ""] {
            assert!(!check_password("", "", Some(mac)), "{mac:?}");
            assert!(!check_password("c 1bfd", "", Some(mac)), "{mac:?}");
        }
        assert!(!check_password("4c1bfd", "", None));
    }

    #[test]
    fn mac_with_whitespace_still_works() {
        // A sysfs read ends in a newline.
        assert!(check_password("4c1bfd", "", Some("54:01:4a:4c:1b:fd\n")));
    }

    #[test]
    fn session_bound_to_hash_and_mac() {
        let s = Sessions::new().unwrap();
        let tok = s.token("", MAC);
        assert!(s.is_valid(&tok, "", MAC));
        assert!(!s.is_valid(&tok, &hash_password("new"), MAC));
        assert!(!s.is_valid(&tok, "", Some("00:00:00:00:00:01")));
        assert!(!s.is_valid("", "", MAC));
        assert!(!s.is_valid("bogus", "", MAC));
    }

    #[test]
    fn sessions_do_not_cross_processes() {
        // Two secrets stand for two processes.
        let a = Sessions::new().unwrap();
        let b = Sessions::new().unwrap();
        assert!(!b.is_valid(&a.token("", MAC), "", MAC));
    }
}
