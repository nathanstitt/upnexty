use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use jiff::SignedDuration;
use serde_json::json as j;

use super::{FakeClock, Reply, TestServer, dead_url, fixed_now, json};
use crate::store::file_name;
use crate::token::REFRESH_SKEW;
use crate::{Config, Error, Store, StoredToken};

/// A store over a temp dir, with its token endpoint at `token_url`.
fn new_store(token_url: &str) -> (Store, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config::new(
        dir.path().join("tokens"),
        "client-id.apps.googleusercontent.com",
        "client-secret",
    );
    cfg.endpoints.token = token_url.to_owned();
    let store = Store::with_clock(cfg, Arc::new(FakeClock::default())).unwrap();
    (store, dir)
}

const UNUSED: &str = "http://unused.invalid/token";

/// A stored token whose access token needs a refresh.
fn expired_token(account: &str) -> StoredToken {
    StoredToken {
        account: account.to_owned(),
        refresh_token: format!("refresh-{account}"),
        access_token: "stale-access".to_owned(),
        expiry: Some(fixed_now() - SignedDuration::from_hours(1)),
        scope: "https://www.googleapis.com/auth/calendar.readonly".to_owned(),
        obtained: Some(fixed_now() - SignedDuration::from_hours(48)),
    }
}

fn ok_token(access: &str) -> Reply {
    json(
        200,
        j!({"access_token": access, "expires_in": 3599, "token_type": "Bearer"}),
    )
}

#[test]
fn save_load_round_trip() {
    let (s, _d) = new_store(UNUSED);
    let mut want = expired_token("nas@stitt.org");
    want.expiry = Some(fixed_now() + SignedDuration::from_hours(1));
    s.save(&want).unwrap();
    let got = s.load("nas@stitt.org").unwrap();
    // Obtained must survive, so the 7-day testing expiry is predictable.
    assert_eq!(got, want);
    assert_eq!(s.accounts().unwrap(), ["nas@stitt.org"]);
}

/// The board keeps the files the Go version wrote, including Go's zero time.
#[test]
fn reads_a_token_file_written_by_go() {
    let (s, _d) = new_store(UNUSED);
    fs::write(
        s.path("nas@stitt.org").unwrap(),
        r#"{
  "account": "nas@stitt.org",
  "refresh_token": "r",
  "access_token": "a",
  "expiry": "2026-09-14T13:00:00.123456789Z",
  "scope": "s",
  "obtained": "0001-01-01T00:00:00Z"
}
"#,
    )
    .unwrap();
    let tok = s.load("nas@stitt.org").unwrap();
    assert_eq!(
        tok.expiry,
        Some("2026-09-14T13:00:00.123456789Z".parse().unwrap())
    );
    assert_eq!(tok.obtained, None);
}

/// The file name is case-folded, but the portal shows the address as typed.
#[test]
fn load_is_case_insensitive_but_preserves_typed_address() {
    let (s, _d) = new_store(UNUSED);
    s.save(&expired_token("Nas@Stitt.ORG")).unwrap();
    assert_eq!(s.load("nas@stitt.org").unwrap().account, "Nas@Stitt.ORG");
}

#[test]
fn file_names() {
    let ok = [
        ("nas@stitt.org", "nas@stitt.org.json"),
        ("NAS@Stitt.Org", "nas@stitt.org.json"),
        ("  nas@stitt.org \t", "nas@stitt.org.json"),
        ("nas+board@stitt.org", "nas+board@stitt.org.json"),
        ("a/b@c.org", "a_b@c.org.json"),
        (r"a\b@c.org", "a_b@c.org.json"),
        ("../../etc/passwd", ".._.._etc_passwd.json"),
        ("nas\0@stitt.org", "nas_@stitt.org.json"),
        ("nas\n@stitt.org", "nas_@stitt.org.json"),
        ("nås@stitt.org", "n_s@stitt.org.json"),
        // Separators become '_', so this is a safe literal name. Only names
        // that are nothing but dots are rejected.
        ("/././", "_._._.json"),
    ];
    for (account, want) in ok {
        let got = file_name(account).unwrap();
        assert_eq!(got, want, "file_name({account:?})");
        assert!(!got.contains(['/', '\\']), "{got:?} has a separator");
    }
    for account in ["", "   ", ".", "..", " . ", "...."] {
        assert!(
            matches!(file_name(account), Err(Error::InvalidAccount(_))),
            "file_name({account:?}) must fail"
        );
    }
}

#[test]
fn path_stays_inside_dir() {
    let (s, _d) = new_store(UNUSED);
    for account in ["../../etc/passwd", "a/b@c.org", r"..\..\evil"] {
        let p = s.path(account).unwrap();
        assert_eq!(p.parent().unwrap(), s.dir(), "{account:?} escapes");
    }
}

#[test]
fn file_permissions() {
    let (s, _d) = new_store(UNUSED);
    s.save(&expired_token("nas@stitt.org")).unwrap();
    let mode = |p: &std::path::Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&s.path("nas@stitt.org").unwrap()), 0o600);
    assert_eq!(mode(s.dir()), 0o700);
}

/// create_dir_all keeps a looser mode on an existing directory.
#[test]
fn new_tightens_existing_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("tokens");
    fs::create_dir(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    Store::new(Config::new(&dir, "id", "secret")).unwrap();
    assert_eq!(
        fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
}

#[test]
fn new_requires_dir() {
    assert!(matches!(
        Store::new(Config::new("", "id", "secret")),
        Err(Error::Config(_))
    ));
}

#[test]
fn save_rejects_token_without_refresh_token() {
    let (s, _d) = new_store(UNUSED);
    let mut tok = expired_token("nas@stitt.org");
    tok.refresh_token.clear();
    assert!(matches!(s.save(&tok), Err(Error::NoRefreshToken)));
}

#[test]
fn access_token_no_stored_token() {
    let (s, _d) = new_store(UNUSED);
    let err = s.access_token("nobody@example.com").unwrap_err();
    assert!(matches!(err, Error::NoToken), "{err}");
    assert!(err.needs_user() && !err.is_transient());
}

/// An unexpired token comes from disk with no request at all.
#[test]
fn access_token_skips_refresh_when_fresh() {
    let srv = TestServer::start(|_| ok_token("nope"));
    let (s, _d) = new_store(&srv.url("/token"));
    let mut tok = expired_token("nas@stitt.org");
    tok.access_token = "still-good".to_owned();
    tok.expiry = Some(fixed_now() + SignedDuration::from_hours(1));
    s.save(&tok).unwrap();
    assert_eq!(s.access_token("nas@stitt.org").unwrap(), "still-good");
    assert_eq!(
        srv.calls().len(),
        0,
        "token endpoint called for a fresh token"
    );
}

/// Inside the skew window the token is refreshed, not used: a frame takes
/// seconds, so a token with seconds left is dead when the request lands.
#[test]
fn access_token_refreshes_inside_skew_window() {
    let srv = TestServer::start(|_| ok_token("fresh-access"));
    let (s, _d) = new_store(&srv.url("/token"));
    let mut tok = expired_token("nas@stitt.org");
    tok.access_token = "about-to-die".to_owned();
    // From the constant: a literal stops testing the boundary when it moves.
    tok.expiry = Some(fixed_now() + REFRESH_SKEW / 2);
    s.save(&tok).unwrap();
    assert_eq!(s.access_token("nas@stitt.org").unwrap(), "fresh-access");
}

#[test]
fn refresh_success() {
    // The shape Google returned on 2026-09-14.
    let srv = TestServer::start(|_| {
        json(
            200,
            j!({
                "access_token": "new-access",
                "expires_in": 3599,
                "scope": "https://www.googleapis.com/auth/calendar.readonly",
                "token_type": "Bearer",
                "refresh_token": "rotated-refresh",
                "refresh_token_expires_in": 604_799,
            }),
        )
    });
    let (s, _d) = new_store(&srv.url("/token"));
    s.save(&expired_token("nas@stitt.org")).unwrap();

    let got = s.ensure_fresh("nas@stitt.org").unwrap();
    assert_eq!(got.access_token, "new-access");
    assert_eq!(got.refresh_token, "rotated-refresh");
    assert_eq!(
        got.expiry,
        Some(fixed_now() + SignedDuration::from_secs(3599))
    );

    // Persisted: a restart must not need another refresh.
    let reloaded = s.load("nas@stitt.org").unwrap();
    assert_eq!(reloaded, got);

    let calls = srv.calls();
    assert_eq!(calls.len(), 1);
    let form = calls[0].form();
    assert_eq!(form["client_id"], "client-id.apps.googleusercontent.com");
    assert_eq!(form["client_secret"], "client-secret");
    assert_eq!(form["refresh_token"], "refresh-nas@stitt.org");
    assert_eq!(form["grant_type"], "refresh_token");
}

/// Google usually omits refresh_token on a refresh. Copying the blank would
/// destroy the credential.
#[test]
fn refresh_without_new_refresh_token_keeps_the_old_one() {
    let srv = TestServer::start(|_| ok_token("new-access"));
    let (s, _d) = new_store(&srv.url("/token"));
    s.save(&expired_token("nas@stitt.org")).unwrap();

    let got = s.ensure_fresh("nas@stitt.org").unwrap();
    assert_eq!(got.refresh_token, "refresh-nas@stitt.org");
    let reloaded = s.load("nas@stitt.org").unwrap();
    assert_eq!(reloaded.refresh_token, "refresh-nas@stitt.org");
    // The scope is kept when the response has none.
    assert_eq!(reloaded.scope, expired_token("x").scope);
    // Obtained predicts the 7-day expiry; a refresh must not reset it.
    assert_eq!(reloaded.obtained, expired_token("x").obtained);
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Class {
    Reauth,
    Transient,
}

/// Classification is what the retry policy hangs on: wrong in either
/// direction is expensive.
#[test]
fn refresh_classification() {
    let cases: [(&str, u16, &str, Class, Option<&str>); 11] = [
        (
            "invalid_grant is terminal",
            400,
            r#"{"error":"invalid_grant","error_description":"Token has been expired or revoked."}"#,
            Class::Reauth,
            Some("Token has been expired or revoked."),
        ),
        (
            "invalid_grant with no description",
            400,
            r#"{"error":"invalid_grant"}"#,
            Class::Reauth,
            None,
        ),
        (
            // Seen when the testing-status 7-day window closes.
            "invalid_grant on a 401",
            401,
            r#"{"error":"invalid_grant","error_description":"Bad Request"}"#,
            Class::Reauth,
            Some("Bad Request"),
        ),
        (
            "500",
            500,
            r#"{"error":"internal_failure"}"#,
            Class::Transient,
            None,
        ),
        (
            "503 html",
            503,
            "<html>backend error</html>",
            Class::Transient,
            None,
        ),
        (
            "429",
            429,
            r#"{"error":"rateLimitExceeded"}"#,
            Class::Transient,
            None,
        ),
        (
            // A mistyped secret is a config problem, not a dead grant.
            "invalid_client",
            401,
            r#"{"error":"invalid_client"}"#,
            Class::Transient,
            None,
        ),
        (
            "428 authorization_pending",
            428,
            r#"{"error":"authorization_pending"}"#,
            Class::Transient,
            None,
        ),
        (
            "200 captive portal",
            200,
            "<html>sign in to the network</html>",
            Class::Transient,
            None,
        ),
        (
            "200 no access token",
            200,
            r#"{"expires_in":3599}"#,
            Class::Transient,
            None,
        ),
        (
            "200 no expiry",
            200,
            r#"{"access_token":"a"}"#,
            Class::Transient,
            None,
        ),
    ];
    for (name, status, body, want, text) in cases {
        let body = body.to_owned();
        let srv = TestServer::start(move |_| Reply {
            status,
            body: body.clone(),
        });
        let (s, _d) = new_store(&srv.url("/token"));
        s.save(&expired_token("nas@stitt.org")).unwrap();

        let err = s.access_token("nas@stitt.org").unwrap_err();
        let got = match &err {
            Error::NeedsReauth { .. } => Class::Reauth,
            Error::Transient { .. } => Class::Transient,
            other => panic!("{name}: unexpected error {other:?}"),
        };
        assert_eq!(got, want, "{name}: {err}");
        let msg = err.to_string();
        if let Some(text) = text {
            assert!(msg.contains(text), "{name}: {msg:?} lacks {text:?}");
        }
        // No error may carry credential material to the panel.
        for secret in ["refresh-nas@stitt.org", "client-secret", "stale-access"] {
            assert!(!msg.contains(secret), "{name}: {msg:?} leaks {secret:?}");
        }
        // A failed refresh leaves the stored token alone.
        let reloaded = s.load("nas@stitt.org").unwrap();
        assert_eq!(reloaded.refresh_token, "refresh-nas@stitt.org", "{name}");
    }
}

/// Nothing listening is transient: the board is in that state for the first
/// seconds of each boot.
#[test]
fn refresh_transport_error_is_transient() {
    let (s, _d) = new_store(&dead_url());
    s.save(&expired_token("nas@stitt.org")).unwrap();
    let err = s.access_token("nas@stitt.org").unwrap_err();
    assert!(err.is_transient(), "{err}");
    assert!(!err.to_string().contains("refresh-nas@stitt.org"));
}

#[test]
fn corrupt_token_file() {
    let cases = [
        (
            "truncated json",
            r#"{"account":"nas@stitt.org","refresh_to"#,
        ),
        ("not json at all", "\0\u{ff}\0 garbage"),
        ("empty file", ""),
        (
            "no refresh token",
            r#"{"account":"nas@stitt.org","access_token":"a"}"#,
        ),
    ];
    for (name, content) in cases {
        let (s, _d) = new_store(UNUSED);
        fs::write(s.path("nas@stitt.org").unwrap(), content).unwrap();

        let err = s.access_token("nas@stitt.org").unwrap_err();
        // Not transient: a corrupt file must not be retried for ever.
        assert!(matches!(err, Error::NeedsReauth { .. }), "{name}: {err}");
        if !content.is_empty() {
            // The contents can be a partial credential.
            assert!(!err.to_string().contains(content), "{name}");
        }

        // It must not break the listing of healthy accounts.
        s.save(&expired_token("other@example.com")).unwrap();
        assert_eq!(s.accounts().unwrap(), ["other@example.com"], "{name}");
    }
}

/// One account's revoked grant must not touch the other's token or stop it
/// refreshing.
#[test]
fn accounts_are_isolated() {
    const DEAD: &str = "revoked@example.com";
    const ALIVE: &str = "working@example.com";
    let srv = TestServer::start(|req| {
        let form = req.form();
        match form.get("refresh_token").map(String::as_str) {
            Some(t) if t == format!("refresh-{DEAD}") => json(
                400,
                j!({"error": "invalid_grant", "error_description": "Token has been expired or revoked."}),
            ),
            Some(t) if t == format!("refresh-{ALIVE}") => ok_token("good-access"),
            _ => json(500, j!({"error": "unexpected refresh token"})),
        }
    });
    let (s, _d) = new_store(&srv.url("/token"));
    for a in [DEAD, ALIVE] {
        s.save(&expired_token(a)).unwrap();
    }

    // The failure first: the healthy account must work after it.
    assert!(matches!(
        s.access_token(DEAD),
        Err(Error::NeedsReauth { .. })
    ));
    assert_eq!(s.access_token(ALIVE).unwrap(), "good-access");

    // The live refresh must not disturb the dead file, which the portal
    // still lists and disconnects.
    let dead = s.load(DEAD).unwrap();
    assert_eq!(dead.refresh_token, format!("refresh-{DEAD}"));
    assert_eq!(dead.access_token, "stale-access");

    // The caller sets the retry interval, so the class must be stable.
    for _ in 0..3 {
        assert!(matches!(
            s.access_token(DEAD),
            Err(Error::NeedsReauth { .. })
        ));
    }
    assert_eq!(s.load(ALIVE).unwrap().access_token, "good-access");
}

#[test]
fn delete() {
    let (s, _d) = new_store(UNUSED);
    s.save(&expired_token("nas@stitt.org")).unwrap();
    s.delete("nas@stitt.org").unwrap();
    assert!(matches!(s.load("nas@stitt.org"), Err(Error::NoToken)));
    // Idempotent: the portal form can be submitted twice.
    s.delete("nas@stitt.org").unwrap();
}

/// Two sources that share an account is the normal setup: many threads must
/// produce one refresh, not one each.
#[test]
fn concurrent_refresh_of_same_account_hits_endpoint_once() {
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&hits);
    let srv = TestServer::start(move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_millis(20)); // widen the race
        ok_token("shared-access")
    });
    let (s, _d) = new_store(&srv.url("/token"));
    s.save(&expired_token("nas@stitt.org")).unwrap();

    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..8)
            .map(|_| scope.spawn(|| s.access_token("nas@stitt.org")))
            .collect();
        for h in handles {
            assert_eq!(h.join().unwrap().unwrap(), "shared-access");
        }
    });
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

/// Concurrent work across accounts must not mix up the files.
#[test]
fn concurrent_across_accounts() {
    let srv = TestServer::start(|req| {
        let form = req.form();
        ok_token(&format!("access-for-{}", form["refresh_token"]))
    });
    let (s, _d) = new_store(&srv.url("/token"));
    let accounts = ["a@example.com", "b@example.com", "c@example.com"];
    for a in accounts {
        s.save(&expired_token(a)).unwrap();
    }
    std::thread::scope(|scope| {
        for _ in 0..4 {
            for a in accounts {
                let s = &s;
                scope.spawn(move || {
                    assert_eq!(
                        s.access_token(a).unwrap(),
                        format!("access-for-refresh-{a}")
                    );
                });
            }
        }
    });
}

/// Neither `Debug` of a token nor of the config shows a secret.
#[test]
fn debug_redacts_secrets() {
    let tok = expired_token("nas@stitt.org");
    let dbg = format!("{tok:?}");
    assert!(
        !dbg.contains("refresh-nas") && !dbg.contains("stale-access"),
        "{dbg}"
    );
    let cfg = Config::new("/x", "id", "client-secret");
    assert!(!format!("{cfg:?}").contains("client-secret"));
}
