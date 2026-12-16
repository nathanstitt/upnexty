//! A short sound when a meeting starts.
//!
//! Three parts, separate so that each can be tested without a speaker:
//! [`wav`] makes the sound, [`Notifier`] decides which event starts are due a
//! chime, and [`Player`] gives the file to `aplay`. Nothing here touches ALSA:
//! the image ships `aplay`, the USB speaker is an ordinary ALSA card once the
//! snd-usb-audio modules are installed, and a child process cannot corrupt
//! the renderer's memory.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use jiff::{SignedDuration, Timestamp};
use upnext_calendar::Event;

/// Samples per second of the chime: 22.05 kHz mono 16-bit keeps the file
/// near 60 KB, which is nothing on tmpfs.
pub const SAMPLE_RATE: u32 = 22_050;

// The sound: a soft major arpeggio, C5 E5 G5. Each note is a bell-like tone
// (fundamental and two quiet harmonics) with a fast attack and a long
// exponential decay; the notes overlap so the chord rings out together.
const DURATION_SECS: f64 = 1.4;
const NOTE_GAP_SECS: f64 = 0.18;
/// Time for the amplitude to fall to 1/e.
const DECAY_SECS: f64 = 0.45;
const ATTACK_SECS: f64 = 0.006;
/// Of full scale. The mixer sets the loudness, not this.
const PEAK: f64 = 0.55;
const NOTES_HZ: [f64; 3] = [523.25, 659.25, 783.99];

/// The chime as a complete RIFF/WAVE file.
pub fn wav() -> Vec<u8> {
    let rate = f64::from(SAMPLE_RATE);
    // 1.4 s × 22050 is an exact, small, positive count.
    let n = (DURATION_SECS * rate) as usize;
    let samples: Vec<f64> = (0..n)
        .map(|i| {
            let t = i as f64 / rate;
            NOTES_HZ
                .iter()
                .enumerate()
                .map(|(k, f)| {
                    let dt = t - k as f64 * NOTE_GAP_SECS;
                    if dt < 0.0 {
                        return 0.0;
                    }
                    let mut env = (-dt / DECAY_SECS).exp();
                    if dt < ATTACK_SECS {
                        env *= dt / ATTACK_SECS;
                    }
                    let w = 2.0 * std::f64::consts::PI * f * dt;
                    env * (w.sin() + 0.30 * (2.0 * w).sin() + 0.12 * (3.0 * w).sin())
                })
                .sum()
        })
        .collect();

    // Normalise to PEAK so the harmonics cannot clip, then fade the last
    // 50 ms so the file does not end on a click.
    let max = samples.iter().fold(0.0_f64, |m, v| m.max(v.abs()));
    let scale = PEAK * f64::from(i16::MAX) / max;
    let fade = (SAMPLE_RATE / 20) as usize;
    let data_len = 2 * n;
    let mut out = Vec::with_capacity(44 + data_len);
    let data_len = u32::try_from(data_len).expect("the chime is about 60 KB");

    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes()); // byte rate
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for (i, v) in samples.into_iter().enumerate() {
        let left = n - i;
        let v = if left < fade {
            v * left as f64 / fade as f64
        } else {
            v
        };
        // Within ±PEAK × i16::MAX after the scale; `as` saturates anyway.
        out.extend_from_slice(&((v * scale) as i16).to_le_bytes());
    }
    out
}

/// How far past its start an event can still be chimed.
///
/// The caller sleeps to each start, so it normally asks within milliseconds.
/// The window covers the cases where it could not (an event that a fetch
/// brought in after its start, a start during another chime, a stalled
/// process) without reaching back to events that started while nobody was
/// listening.
pub const GRACE: SignedDuration = SignedDuration::from_secs(90);

/// Decides which event starts are due a chime, once each.
#[derive(Debug, Clone)]
pub struct Notifier {
    since: Timestamp,
    /// Key of each event already chimed, with the time it was chimed.
    seen: HashMap<String, Timestamp>,
}

impl Notifier {
    /// Starts listening at `now`. Events already under way then are not
    /// chimed: a board that reboots during a meeting has nothing to announce.
    pub fn new(now: Timestamp) -> Self {
        Self {
            since: now,
            seen: HashMap::new(),
        }
    }

    /// The events whose start is in `(now - GRACE, now]` and that were not
    /// returned before. Records them.
    ///
    /// All-day events have no start to announce, and cancelled events
    /// ([`Event::is_active`] false) do not take place; both are skipped.
    /// Callers give events already filtered for muting: an event hidden from
    /// the panel must not ring either.
    pub fn due<'a>(&mut self, events: &'a [Event], now: Timestamp) -> Vec<&'a Event> {
        let mut due = Vec::new();
        for e in events {
            let start = e.start.timestamp();
            let age = now.duration_since(start);
            if e.all_day
                || !e.is_active()
                || age.is_negative()
                || age >= GRACE
                || start <= self.since
            {
                continue;
            }
            if self.seen.insert(e.key(), now).is_none() {
                due.push(e);
            }
        }
        // Only the last GRACE window matters. Drop older entries so a board
        // that runs for months does not keep every start it saw.
        self.seen
            .retain(|_, at| now.duration_since(*at) <= GRACE * 2);
        due
    }
}

/// Why a command did not run to a clean exit.
#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error("start {program}")]
    Spawn {
        program: String,
        #[source]
        source: io::Error,
    },
    #[error("wait for {program}")]
    Wait {
        program: String,
        #[source]
        source: io::Error,
    },
    #[error("{program} exited with {status}")]
    Failed { program: String, status: ExitStatus },
    #[error("{program} did not finish in {timeout:?}")]
    Timeout { program: String, timeout: Duration },
}

/// Runs an external command. Tests give a fake.
pub trait Runner: Send + Sync {
    /// Runs `program` with `args`, and kills it after `timeout`.
    ///
    /// # Errors
    ///
    /// [`RunError`] when the command does not start, exits with a failure,
    /// or does not finish in time.
    fn run(&self, program: &str, args: &[&OsStr], timeout: Duration) -> Result<(), RunError>;
}

/// Runs commands with [`std::process::Command`].
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemRunner;

impl Runner for SystemRunner {
    fn run(&self, program: &str, args: &[&OsStr], timeout: Duration) -> Result<(), RunError> {
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|source| RunError::Spawn {
                program: program.to_owned(),
                source,
            })?;
        let deadline = Instant::now() + timeout;
        loop {
            let waited = child.try_wait().map_err(|source| RunError::Wait {
                program: program.to_owned(),
                source,
            })?;
            if let Some(status) = waited {
                return if status.success() {
                    Ok(())
                } else {
                    Err(RunError::Failed {
                        program: program.to_owned(),
                        status,
                    })
                };
            }
            if Instant::now() >= deadline {
                // The child is stuck; it can already be gone, so the results
                // of kill and wait do not matter.
                let _ = child.kill();
                let _ = child.wait();
                return Err(RunError::Timeout {
                    program: program.to_owned(),
                    timeout,
                });
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
}

/// Why [`Player::play`] did not play.
#[derive(Debug, thiserror::Error)]
pub enum PlayError {
    /// No sound card. A board without a speaker skips the chime silently
    /// instead of logging a failed `aplay` at each meeting.
    #[error("no sound card")]
    NoCard,
    #[error("write {}", path.display())]
    Write {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("aplay")]
    Aplay(#[source] RunError),
}

/// How long `aplay` can take for a 1.4 s file.
const PLAY_TIMEOUT: Duration = Duration::from_secs(10);

/// Plays the chime through `aplay`.
#[derive(Debug)]
pub struct Player<R = SystemRunner> {
    path: PathBuf,
    device: String,
    card_probe: PathBuf,
    runner: R,
    /// The WAV is at `path`. The lock also serialises plays, so two starts in
    /// one minute ring twice instead of over each other.
    written: Mutex<bool>,
}

impl Default for Player {
    fn default() -> Self {
        Self::new(SystemRunner)
    }
}

impl<R: Runner> Player<R> {
    /// A player with the board's defaults: the WAV at
    /// `/tmp/upnext-chime.wav` (tmpfs, so nothing goes to NAND), ALSA device
    /// `default`, and `/proc/asound/card0` as the sign of a sound card.
    pub fn new(runner: R) -> Self {
        Self {
            path: PathBuf::from("/tmp/upnext-chime.wav"),
            device: "default".to_owned(),
            card_probe: PathBuf::from("/proc/asound/card0"),
            runner,
            written: Mutex::new(false),
        }
    }

    /// Where the WAV is written on first use.
    #[must_use]
    pub fn with_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.path = path.into();
        self
    }

    /// The ALSA device name.
    #[must_use]
    pub fn with_device(mut self, device: impl Into<String>) -> Self {
        self.device = device.into();
        self
    }

    /// A path that exists when a sound card is present.
    #[must_use]
    pub fn with_card_probe(mut self, path: impl Into<PathBuf>) -> Self {
        self.card_probe = path.into();
        self
    }

    /// Where the WAV is written.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Writes the chime file if necessary and plays it. Blocks until `aplay`
    /// is done.
    ///
    /// # Errors
    ///
    /// [`PlayError::NoCard`] when there is no sound card (nothing is written
    /// or run), [`PlayError::Write`] when the WAV cannot be written, and
    /// [`PlayError::Aplay`] when `aplay` fails.
    pub fn play(&self) -> Result<(), PlayError> {
        // A plain bool cannot be left inconsistent by a panic.
        let mut written = self.written.lock().unwrap_or_else(|e| e.into_inner());
        if !self.card_probe.exists() {
            return Err(PlayError::NoCard);
        }
        if !*written {
            std::fs::write(&self.path, wav()).map_err(|source| PlayError::Write {
                path: self.path.clone(),
                source,
            })?;
            *written = true;
        }
        let args = [
            OsStr::new("-q"),
            OsStr::new("-D"),
            OsStr::new(&self.device),
            self.path.as_os_str(),
        ];
        self.runner
            .run("aplay", &args, PLAY_TIMEOUT)
            .map_err(PlayError::Aplay)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::Zoned;
    use upnext_calendar::Rsvp;

    fn u16_at(b: &[u8], i: usize) -> u16 {
        u16::from_le_bytes([b[i], b[i + 1]])
    }

    fn u32_at(b: &[u8], i: usize) -> u32 {
        u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
    }

    #[test]
    fn wav_is_a_well_formed_mono_file() {
        let b = wav();
        assert_eq!(&b[0..4], b"RIFF");
        assert_eq!(&b[8..12], b"WAVE");
        assert_eq!(&b[36..40], b"data");
        let data = u32_at(&b, 40) as usize;
        assert_eq!(data, b.len() - 44, "data chunk size");
        assert_eq!(u32_at(&b, 4) as usize, b.len() - 8, "RIFF size");
        assert_eq!(u16_at(&b, 22), 1, "channels");
        assert_eq!(u32_at(&b, 24), SAMPLE_RATE, "rate");
        let secs = data as f64 / 2.0 / f64::from(SAMPLE_RATE);
        assert!((1.3..=1.5).contains(&secs), "chime lasts {secs:.2}s");

        // Never clips, never ends on a click, and is not silent.
        let samples: Vec<i16> = b[44..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| i16::from_le_bytes(*c))
            .collect();
        let peak = samples.iter().map(|v| v.unsigned_abs()).max().unwrap();
        let ceiling = (PEAK * f64::from(i16::MAX)).floor() as u16 + 1;
        assert!(peak <= ceiling, "peak sample {peak} exceeds {ceiling}");
        assert!(peak >= 1000, "peak sample {peak}: nearly silent");
        let last = *samples.last().unwrap();
        assert!(last.abs() <= 50, "last sample {last}: no fade-out");
    }

    fn at(s: &str) -> Zoned {
        s.parse().unwrap()
    }

    fn ev(title: &str, start: &Zoned, all_day: bool) -> Event {
        Event {
            calendar: String::new(),
            color: String::new(),
            title: title.to_owned(),
            uid: title.to_owned(),
            location: String::new(),
            description: String::new(),
            start: start.clone(),
            end: start + SignedDuration::from_mins(30),
            all_day,
            status: Rsvp::None,
            cancelled: false,
        }
    }

    fn titles(evs: &[&Event]) -> Vec<String> {
        evs.iter().map(|e| e.title.clone()).collect()
    }

    fn secs(s: i64) -> SignedDuration {
        SignedDuration::from_secs(s)
    }

    #[test]
    fn due_rings_each_start_once() {
        let boot = at("2026-09-25T10:00:00[UTC]");
        let mut n = Notifier::new(boot.timestamp());
        let standup = ev("standup", &(&boot + SignedDuration::from_mins(15)), false);
        let events = [standup.clone()];
        let start = standup.start.timestamp();

        // The tick at the top of the minute, a few seconds late behind a frame.
        let got = n.due(&events, start + secs(4));
        assert_eq!(titles(&got), ["standup"]);
        // A wake later in the same minute, and the next tick: nothing new.
        for later in [30, 64] {
            assert!(
                n.due(&events, start + secs(later)).is_empty(),
                "{later}s after start: already rung"
            );
        }
    }

    #[test]
    fn due_skips_what_should_not_ring() {
        let boot = at("2026-09-25T10:00:00[UTC]");
        let mut n = Notifier::new(boot.timestamp());
        let now = &boot + SignedDuration::from_mins(20);
        let mut cancelled = ev("cancelled", &(&now - secs(10)), false);
        cancelled.cancelled = true;
        let events = [
            ev("all-day", &(&now - secs(10)), true), // no start to announce
            ev("future", &(&now + secs(60)), false), // not yet
            ev("stale", &(&now - GRACE - secs(1)), false), // missed long ago
            ev("pre-boot", &(&boot - secs(60)), false), // under way at start
            cancelled,                               // does not take place
            ev("just-now", &(&now - secs(20)), false), // due
            ev("late-tick", &(&now - GRACE + secs(1)), false), // inside the grace
        ];
        assert_eq!(
            titles(&n.due(&events, now.timestamp())),
            ["just-now", "late-tick"]
        );
    }

    #[test]
    fn due_forgets_old_starts() {
        let boot = at("2026-09-25T10:00:00[UTC]");
        let mut n = Notifier::new(boot.timestamp());
        let e = ev("one", &(&boot + secs(60)), false);
        let start = e.start.timestamp();
        n.due(std::slice::from_ref(&e), start + secs(1));
        assert_eq!(n.seen.len(), 1);
        n.due(&[], start + GRACE * 3);
        assert!(n.seen.is_empty(), "the set must not grow forever");
    }

    #[derive(Default)]
    struct FakeRunner {
        calls: Mutex<Vec<Vec<String>>>,
    }

    impl Runner for FakeRunner {
        fn run(&self, program: &str, args: &[&OsStr], _: Duration) -> Result<(), RunError> {
            let mut call = vec![program.to_owned()];
            call.extend(args.iter().map(|a| a.to_string_lossy().into_owned()));
            self.calls.lock().unwrap().push(call);
            Ok(())
        }
    }

    #[test]
    fn player_runs_aplay_once_the_file_exists() {
        let dir = tempfile::tempdir().unwrap();
        let probe = dir.path().join("card0");
        std::fs::write(&probe, b"").unwrap();
        let p = Player::new(FakeRunner::default())
            .with_path(dir.path().join("chime.wav"))
            .with_card_probe(&probe);
        for _ in 0..2 {
            p.play().unwrap();
        }
        let calls = p.runner.calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        let path = p.path().to_string_lossy().into_owned();
        assert_eq!(calls[0], ["aplay", "-q", "-D", "default", path.as_str()]);
        let b = std::fs::read(p.path()).unwrap();
        assert_eq!(&b[..4], b"RIFF", "the file given to aplay is the WAV");
    }

    #[test]
    fn player_is_silent_without_a_card() {
        let dir = tempfile::tempdir().unwrap();
        let p = Player::new(FakeRunner::default())
            .with_path(dir.path().join("chime.wav"))
            .with_card_probe(dir.path().join("no-such-card"));
        assert!(matches!(p.play(), Err(PlayError::NoCard)));
        assert!(p.runner.calls.lock().unwrap().is_empty(), "aplay ran");
        assert!(!p.path().exists(), "the WAV was written with no card");
    }

    #[cfg(unix)]
    #[test]
    fn system_runner_reports_exit_and_timeout() {
        let r = SystemRunner;
        let t = Duration::from_secs(5);
        assert!(r.run("true", &[], t).is_ok());
        assert!(matches!(
            r.run("false", &[], t),
            Err(RunError::Failed { .. })
        ));
        assert!(matches!(
            r.run("/nonexistent/aplay", &[], t),
            Err(RunError::Spawn { .. })
        ));
        assert!(matches!(
            r.run("sleep", &[OsStr::new("5")], Duration::from_millis(100)),
            Err(RunError::Timeout { .. })
        ));
    }
}
