//! Keeps the system clock right.
//!
//! The board has no RTC and the image has no NTP daemon. `S99wlan0` sets the
//! clock with `rdate` once at boot; after that it drifted about 3.7 s a day
//! (board 1 was 1m54s slow after 30 days, 2026-11-12), which showed as a late
//! clock and a late chime. `rdate` speaks RFC 868, whole seconds, so each sync
//! is good to about a second.

use std::io;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

pub const SYNC_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// Tried in order. Keep in step with `RDATE_HOSTS` in
/// `board/etc/init.d/S99wlan0`.
pub const HOSTS: &[&str] = &["time.nist.gov", "pool.ntp.org"];

/// `rdate` has no timeout of its own; a connection that never completes
/// would stop every later sync.
const HOST_TIMEOUT: Duration = Duration::from_secs(15);

/// Runs a command to completion within a timeout. A trait so that tests
/// need no `rdate`.
pub trait Run {
    fn run(&self, program: &str, args: &[&str], timeout: Duration) -> io::Result<()>;
}

/// Runs the real command; kills it at the timeout.
pub struct Exec;

impl Run for Exec {
    fn run(&self, program: &str, args: &[&str], timeout: Duration) -> io::Result<()> {
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = child.try_wait()? {
                return if status.success() {
                    Ok(())
                } else {
                    Err(io::Error::other(format!("{program} exited with {status}")))
                };
            }
            if Instant::now() >= deadline {
                // Kill can fail only if it already exited; wait reaps it.
                let _ = child.kill();
                let _ = child.wait();
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("{program} timed out after {timeout:?}"),
                ));
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
}

/// Sets the system clock from the first host that answers, and returns it.
///
/// # Errors
///
/// The error of the last host, when none answered.
pub fn sync_clock<'h>(run: &impl Run, hosts: &[&'h str]) -> io::Result<&'h str> {
    let mut last = io::Error::other("no time hosts configured");
    for &host in hosts {
        match run.run("rdate", &["-s", host], HOST_TIMEOUT) {
            Ok(()) => return Ok(host),
            Err(e) => last = io::Error::new(e.kind(), format!("rdate {host}: {e}")),
        }
    }
    Err(last)
}

/// Syncs the clock every `interval`, for ever. The first sync is one
/// interval after the start, as `S99wlan0` has just set the clock. A failure
/// is logged; with no network the clock drifts, as it did before.
pub fn sync_loop(run: &impl Run, hosts: &[&str], interval: Duration) -> ! {
    loop {
        thread::sleep(interval);
        let (wall0, mono0) = (SystemTime::now(), Instant::now());
        if let Err(e) = sync_clock(run, hosts) {
            tracing::warn!(error = %e, "clock sync failed");
            continue;
        }
        // The wall clock moved by wall, the time that passed is mono; the
        // difference is the correction rdate made.
        let mono = mono0.elapsed().as_secs_f64();
        let wall = match SystemTime::now().duration_since(wall0) {
            Ok(d) => d.as_secs_f64(),
            Err(e) => -e.duration().as_secs_f64(),
        };
        let step = wall - mono;
        // An hour of drift is a fraction of a second, so a large step means
        // that something else moved the clock.
        if step.abs() > 2.0 {
            tracing::info!(step_secs = step.round(), "clock sync stepped the clock");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct Fake {
        fail: Vec<&'static str>,
        calls: RefCell<Vec<String>>,
    }

    impl Run for Fake {
        fn run(&self, program: &str, args: &[&str], _: Duration) -> io::Result<()> {
            self.calls
                .borrow_mut()
                .push(format!("{program} {}", args.join(" ")));
            if self.fail.contains(&args[1]) {
                Err(io::Error::other("unreachable"))
            } else {
                Ok(())
            }
        }
    }

    #[test]
    fn the_first_host_that_answers_wins() {
        let f = Fake {
            fail: vec!["a"],
            calls: RefCell::default(),
        };
        assert_eq!(sync_clock(&f, &["a", "b", "c"]).unwrap(), "b");
        assert_eq!(*f.calls.borrow(), ["rdate -s a", "rdate -s b"]);
    }

    #[test]
    fn all_hosts_failing_names_the_last() {
        let f = Fake {
            fail: vec!["a", "b"],
            calls: RefCell::default(),
        };
        let e = sync_clock(&f, &["a", "b"]).unwrap_err();
        assert!(e.to_string().contains("rdate b"), "{e}");
    }

    #[test]
    fn no_hosts_is_an_error() {
        let f = Fake {
            fail: vec![],
            calls: RefCell::default(),
        };
        assert!(sync_clock(&f, &[]).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn exec_reports_failure_and_timeout() {
        assert!(Exec.run("true", &[], Duration::from_secs(5)).is_ok());
        assert!(Exec.run("false", &[], Duration::from_secs(5)).is_err());
        let e = Exec
            .run("sleep", &["5"], Duration::from_millis(200))
            .unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::TimedOut);
    }
}
