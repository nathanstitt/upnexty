use std::sync::{Arc, Mutex};

use jiff::SignedDuration;
use serde_json::{Value, json as j};

use super::{FakeClock, Reply, TestServer, fixed_now, json};
use crate::{CALENDAR_READONLY_SCOPE, CancelToken, Config, Error, FlowState, Store};

/// The script of the fake Google.
#[derive(Default)]
struct Script {
    /// Replies of the token endpoint, in order; after them, a success.
    token_replies: Vec<Reply>,
    /// The primary calendar's id; default `nas@stitt.org`.
    user_email: Option<&'static str>,
    /// A non-200 status for the account lookup.
    account_status: Option<u16>,
    /// The device-code reply body; default Google's real shape.
    device_code: Option<Value>,
}

fn pending() -> Reply {
    json(428, j!({"error": "authorization_pending"}))
}

fn server(script: Script) -> TestServer {
    let replies = Mutex::new(script.token_replies.into_iter());
    TestServer::start(move |req| match req.path.as_str() {
        "/device/code" => json(
            200,
            script.device_code.clone().unwrap_or_else(|| {
                j!({
                    "device_code": "dev-code", "user_code": "VSBR-DGFB",
                    "expires_in": 1800, "interval": 5,
                    "verification_url": "https://www.google.com/device",
                })
            }),
        ),
        "/token" => replies.lock().unwrap().next().unwrap_or_else(|| {
            json(
                200,
                j!({
                    "access_token": "acc", "refresh_token": "ref", "expires_in": 3599,
                    "scope": CALENDAR_READONLY_SCOPE, "token_type": "Bearer",
                }),
            )
        }),
        // The account comes from calendarList; its primary entry's id is the
        // address.
        "/userinfo" => {
            if !req
                .header("authorization")
                .is_some_and(|h| h.starts_with("Bearer "))
            {
                return json(400, j!({"error": "no bearer token"}));
            }
            if let Some(status) = script.account_status {
                return json(
                    status,
                    j!({"error": {"code": status, "message": "Unauthorized"}}),
                );
            }
            json(
                200,
                j!({"items": [
                    {"id": "en.usa#holiday@group.v.calendar.google.com", "primary": false},
                    {"id": script.user_email.unwrap_or("nas@stitt.org"), "primary": true},
                ]}),
            )
        }
        _ => json(404, j!({})),
    })
}

/// A store against `srv` on a clock that never sleeps: a real 5s interval
/// would make these tests take minutes for no added coverage.
fn flow_store(srv: &TestServer) -> (Store, Arc<FakeClock>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config::new(dir.path(), "client-id.apps.googleusercontent.com", "secret");
    cfg.endpoints.token = srv.url("/token");
    cfg.endpoints.device_code = srv.url("/device/code");
    cfg.endpoints.user_info = srv.url("/userinfo");
    let clock = Arc::new(FakeClock::default());
    let store = Store::with_clock(cfg, Arc::clone(&clock) as _).unwrap();
    (store, clock, dir)
}

fn run(store: &Store) -> crate::Result<crate::StoredToken> {
    let auth = store.start_device_flow().unwrap();
    store.poll_device_flow(&auth, &CancelToken::new())
}

#[test]
fn start_device_flow_returns_the_code() {
    let srv = server(Script::default());
    let (s, _c, _d) = flow_store(&srv);
    let auth = s.start_device_flow().unwrap();
    assert_eq!(auth.user_code, "VSBR-DGFB");
    assert_eq!(auth.verification_url, "https://www.google.com/device");
    assert_eq!(auth.device_code, "dev-code");
    assert_eq!(auth.interval, SignedDuration::from_secs(5));
    assert_eq!(auth.expiry, fixed_now() + SignedDuration::from_mins(30));
    assert!(
        !format!("{auth:?}").contains("dev-code"),
        "Debug leaks the device code"
    );

    let form = srv.calls()[0].form();
    assert_eq!(form["client_id"], "client-id.apps.googleusercontent.com");
    assert_eq!(form["scope"], CALENDAR_READONLY_SCOPE);
}

/// Google sends verification_url; the RFC says verification_uri.
#[test]
fn start_device_flow_accepts_either_url_spelling() {
    let srv = server(Script {
        device_code: Some(j!({
            "device_code": "d", "user_code": "U-CODE", "expires_in": 1800, "interval": 5,
            "verification_uri": "https://example.test/device",
        })),
        ..Script::default()
    });
    let (s, _c, _d) = flow_store(&srv);
    assert_eq!(
        s.start_device_flow().unwrap().verification_url,
        "https://example.test/device"
    );
}

/// A missing interval must not turn the poll into a hot loop.
#[test]
fn start_device_flow_floors_the_interval() {
    let srv = server(Script {
        device_code: Some(j!({
            "device_code": "d", "user_code": "U", "expires_in": 1800,
            "verification_url": "https://example.test/device",
        })),
        ..Script::default()
    });
    let (s, _c, _d) = flow_store(&srv);
    assert!(s.start_device_flow().unwrap().interval >= SignedDuration::from_secs(1));
}

#[test]
fn start_device_flow_refusal_is_transient() {
    let srv = TestServer::start(|_| {
        json(
            401,
            j!({"error": "invalid_client", "error_description": "The OAuth client was not found."}),
        )
    });
    let (s, _c, _d) = flow_store(&srv);
    let err = s.start_device_flow().unwrap_err();
    assert!(err.is_transient(), "{err}");
    assert!(err.to_string().contains("invalid_client"), "{err}");
}

/// Poll through the pending answers, then store the token under the account
/// Google reports.
#[test]
fn poll_stores_the_token_after_pending() {
    let srv = server(Script {
        token_replies: vec![pending(), pending()],
        ..Script::default()
    });
    let (s, _c, _d) = flow_store(&srv);
    let tok = run(&s).unwrap();
    assert_eq!(tok.account, "nas@stitt.org");
    assert_eq!(tok.refresh_token, "ref");
    assert_eq!(tok.obtained, Some(fixed_now()));
    assert_eq!(srv.count("/token"), 3, "two pending, then success");

    let form = srv
        .calls()
        .iter()
        .find(|r| r.path == "/token")
        .unwrap()
        .form();
    assert_eq!(form["device_code"], "dev-code");
    assert_eq!(form["client_secret"], "secret");
    assert_eq!(
        form["grant_type"],
        "urn:ietf:params:oauth:grant-type:device_code"
    );

    // On disk under that account, ready for the next fetch, mode 0600.
    assert_eq!(s.load("nas@stitt.org").unwrap().access_token, "acc");
    let path = s.dir().join("nas@stitt.org.json");
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

/// slow_down widens the interval and keeps going.
#[test]
fn poll_handles_slow_down() {
    let slow = || json(403, j!({"error": "slow_down"}));
    let srv = server(Script {
        token_replies: vec![slow(), slow()],
        ..Script::default()
    });
    let (s, clock, _d) = flow_store(&srv);
    run(&s).unwrap();
    let sleeps = clock.sleeps.lock().unwrap().clone();
    assert_eq!(
        sleeps,
        [SignedDuration::from_secs(10), SignedDuration::from_secs(15)],
        "each slow_down adds 5s"
    );
}

/// An expired code is not a dead credential.
#[test]
fn poll_reports_expiry() {
    let srv = server(Script {
        token_replies: vec![json(400, j!({"error": "expired_token"}))],
        ..Script::default()
    });
    let (s, _c, _d) = flow_store(&srv);
    assert!(matches!(run(&s), Err(Error::AuthorizationExpired)));
}

/// The clock passing the code's expiry ends the poll even if Google never
/// says expired_token.
#[test]
fn poll_stops_at_the_code_expiry() {
    let srv = server(Script {
        token_replies: vec![pending(), pending(), pending()],
        ..Script::default()
    });
    let (s, _c, _d) = flow_store(&srv);
    let mut auth = s.start_device_flow().unwrap();
    auth.expiry = fixed_now();
    let err = s.poll_device_flow(&auth, &CancelToken::new()).unwrap_err();
    assert!(matches!(err, Error::AuthorizationExpired), "{err}");
    assert_eq!(srv.count("/token"), 1);
}

/// Declining at the consent screen is a decision, not a fault.
#[test]
fn poll_reports_denial() {
    let srv = server(Script {
        token_replies: vec![json(400, j!({"error": "access_denied"}))],
        ..Script::default()
    });
    let (s, _c, _d) = flow_store(&srv);
    assert!(matches!(run(&s), Err(Error::NeedsReauth { .. })));
}

/// Without a refresh token the grant dies in an hour.
#[test]
fn poll_rejects_a_grant_without_a_refresh_token() {
    let srv = server(Script {
        token_replies: vec![json(
            200,
            j!({"access_token": "acc", "expires_in": 3599, "token_type": "Bearer"}),
        )],
        ..Script::default()
    });
    let (s, _c, _d) = flow_store(&srv);
    let err = run(&s).unwrap_err();
    assert!(err.to_string().contains("refresh token"), "{err}");
}

/// A cancel ends the poll instead of running to the 30-minute expiry.
#[test]
fn poll_stops_on_cancel() {
    let srv = server(Script {
        token_replies: vec![pending()],
        ..Script::default()
    });
    let (s, _c, _d) = flow_store(&srv);
    let auth = s.start_device_flow().unwrap();
    let cancel = CancelToken::new();
    cancel.cancel();
    let err = s.poll_device_flow(&auth, &cancel).unwrap_err();
    assert!(err.is_transient(), "{err}");
}

/// No token value may be in an error: these reach the settings page.
#[test]
fn errors_carry_no_secrets() {
    let srv = server(Script {
        token_replies: vec![json(
            400,
            j!({"error": "invalid_client", "error_description": "bad client"}),
        )],
        ..Script::default()
    });
    let (s, _c, _d) = flow_store(&srv);
    let msg = run(&s).unwrap_err().to_string();
    for secret in ["secret", "dev-code", "ref", "acc"] {
        assert!(!msg.contains(secret), "error leaks {secret:?}: {msg}");
    }
}

/// A token that cannot be given an account fails loudly and is not stored
/// under an empty name. The first real sign-in hit this (the lookup 401'd).
/// This fake answers any path, so it cannot prove which Google endpoint a
/// calendar-only scope can reach; that was checked by hand.
#[test]
fn poll_fails_when_the_account_cannot_be_identified() {
    let srv = server(Script {
        account_status: Some(401),
        ..Script::default()
    });
    let (s, _c, _d) = flow_store(&srv);
    let err = run(&s).unwrap_err();
    assert!(err.to_string().contains("account"), "{err}");
    assert!(s.accounts().unwrap().is_empty());
}

/// A shared holiday calendar first in the list is the normal case.
#[test]
fn account_lookup_uses_the_primary_calendar() {
    let srv = server(Script {
        user_email: Some("nas@stitt.org"),
        ..Script::default()
    });
    let (s, _c, _d) = flow_store(&srv);
    assert_eq!(run(&s).unwrap().account, "nas@stitt.org");
}

/// The handle: code and URL at once, then Connected when the thread ends.
#[test]
fn connect_runs_the_flow_on_a_thread() {
    let srv = server(Script {
        token_replies: vec![pending()],
        ..Script::default()
    });
    let (s, _c, _d) = flow_store(&srv);
    let flow = s.connect().unwrap();
    assert_eq!(flow.user_code(), "VSBR-DGFB");
    assert_eq!(flow.verification_url(), "https://www.google.com/device");
    assert!(!format!("{flow:?}").contains("dev-code"));
    while !flow.is_finished() {
        std::thread::yield_now();
    }
    assert_eq!(
        flow.state(),
        FlowState::Connected("nas@stitt.org".to_owned())
    );
    assert_eq!(flow.wait().unwrap().account, "nas@stitt.org");
}

/// A cancel through the handle wakes a real sleep and ends as Failed.
#[test]
fn handle_cancel_wakes_a_real_sleep() {
    // Pending for ever, on the real clock with Google's 5s interval.
    let srv = TestServer::start(|req| match req.path.as_str() {
        "/device/code" => json(
            200,
            j!({"device_code": "d", "user_code": "U", "expires_in": 1800,
                "interval": 5, "verification_url": "https://example.test/device"}),
        ),
        _ => pending(),
    });
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config::new(dir.path(), "id", "secret");
    cfg.endpoints.token = srv.url("/token");
    cfg.endpoints.device_code = srv.url("/device/code");
    let s = Store::new(cfg).unwrap();

    let flow = s.connect().unwrap();
    assert_eq!(flow.state(), FlowState::Polling);
    // Let the first poll land, so the thread is in its 5s sleep.
    let started = std::time::Instant::now();
    while srv.count("/token") == 0 {
        assert!(started.elapsed().as_secs() < 5, "no poll was sent");
        std::thread::yield_now();
    }
    flow.cancel();
    let started = std::time::Instant::now();
    while !flow.is_finished() {
        assert!(
            started.elapsed().as_secs() < 2,
            "cancel did not wake the sleep"
        );
        std::thread::yield_now();
    }
    assert!(matches!(flow.state(), FlowState::Failed(m) if m.contains("cancelled")));
    assert!(flow.wait().unwrap_err().is_transient());
}
