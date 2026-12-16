//! Taps from the panel's Linux input device.
//!
//! The panel is a Goodix digitizer on `/dev/input/event0`. It reports absolute
//! coordinates in the display's native PORTRAIT orientation (0..479 x,
//! 0..1919 y), whatever the framebuffer rotation is. The dashboard renders
//! landscape, so each tap is rotated into panel space here (see
//! [`Reader::to_panel`]).
//!
//! Only single taps are decoded. `ABS_X`/`ABS_Y` carry the first contact, which
//! is all a tap needs; multitouch slots would only be more state to get wrong.

use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::Path;
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

// Linux input_event codes (include/uapi/linux/input-event-codes.h).
const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_ABS: u16 = 0x03;
const SYN_REPORT: u16 = 0x00;
const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
const BTN_TOUCH: u16 = 0x14a;

/// `sizeof(struct input_event)` on the board's 32-bit kernel: two 32-bit
/// timeval words, then `u16` type, `u16` code, `i32` value.
///
/// This depends on the architecture. A 64-bit `time_t` (a 64-bit kernel, or
/// musl's `libc::input_event`) makes it 24 bytes, and decoding with the wrong
/// size gives plausible garbage, not an error. So the record is decoded by
/// hand and the size is pinned by a test.
pub const EVENT_SIZE: usize = 16;

/// The framebuffer rotation that the page is rendered at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Rotation {
    #[default]
    None,
    Deg90,
    Deg180,
    /// The panel's landscape layout.
    Deg270,
}

/// A completed touch: a press and then a release, in landscape panel
/// coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tap {
    pub x: f64,
    pub y: f64,
}

/// Maps digitizer coordinates to panel coordinates and decodes taps.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Reader {
    rotation: Rotation,
    /// The digitizer's own coordinate space (portrait).
    device_width: f64,
    device_height: f64,
}

impl Reader {
    /// A reader for a digitizer of `device_width` × `device_height`.
    ///
    /// `rotation` must be the angle that the framebuffer is rendered at
    /// ([`Rotation::Deg270`] for this panel). The mapping is the inverse of
    /// the display rotation, so a tap on a pixel gives that pixel's page
    /// coordinates.
    pub fn new(rotation: Rotation, device_width: f64, device_height: f64) -> Self {
        Self {
            rotation,
            device_width,
            device_height,
        }
    }

    /// Maps a digitizer coordinate to panel space.
    ///
    /// This is the exact inverse of `fb::pack`. For 270° pack reads page pixel
    /// `(page_w-1-fy, fx)` into framebuffer pixel `(fx, fy)`, and the
    /// digitizer reports framebuffer coordinates, so:
    ///
    /// ```text
    /// panel_x = (device_h - 1) - device_y
    /// panel_y = device_x
    /// ```
    ///
    /// Until 2026-09-01 this was the 90° mapping, so each tap landed
    /// diagonally opposite the finger, and the corner test agreed because it
    /// used the same wrong arithmetic. On the hardware a top-left tap reads
    /// device `(90, 1860)`, which maps to `(59, 90)`.
    pub fn to_panel(&self, dx: f64, dy: f64) -> (f64, f64) {
        match self.rotation {
            Rotation::Deg270 => ((self.device_height - 1.0) - dy, dx),
            Rotation::Deg90 => (dy, (self.device_width - 1.0) - dx),
            Rotation::Deg180 => (
                (self.device_width - 1.0) - dx,
                (self.device_height - 1.0) - dy,
            ),
            Rotation::None => (dx, dy),
        }
    }

    /// Decodes taps from a stream of `input_event` records.
    ///
    /// The iterator blocks in `read` until the device sends events, and ends
    /// at end of file. A trailing partial record is ignored.
    pub fn taps<R: Read>(&self, src: R) -> Taps<R> {
        Taps {
            reader: *self,
            src: BufReader::with_capacity(EVENT_SIZE * 32, src),
            decoder: Decoder::default(),
        }
    }

    /// Opens the device at `path` and decodes its taps on a background
    /// thread.
    ///
    /// The thread parks in a blocking read until a finger arrives, which
    /// costs nothing while idle. It stops at end of file, at a read error, or
    /// at the first tap after the [`TapReceiver`] is dropped.
    ///
    /// # Errors
    ///
    /// Returns the error of opening `path` or of starting the thread. A
    /// missing touch device should not be fatal for the caller: the dashboard
    /// is a display first.
    pub fn spawn(&self, path: impl AsRef<Path>) -> io::Result<TapReceiver> {
        let file = File::open(path.as_ref())?;
        let (tx, rx) = latest();
        let reader = *self;
        thread::Builder::new().name("touch".into()).spawn(move || {
            for tap in reader.taps(file) {
                match tap {
                    Ok(tap) => {
                        if !tx.send(tap) {
                            return;
                        }
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "touch: read failed, taps disabled");
                        return;
                    }
                }
            }
        })?;
        Ok(rx)
    }
}

/// Iterator of taps decoded from a byte stream. See [`Reader::taps`].
#[derive(Debug)]
pub struct Taps<R> {
    reader: Reader,
    src: BufReader<R>,
    decoder: Decoder,
}

impl<R: Read> Iterator for Taps<R> {
    type Item = io::Result<Tap>;

    fn next(&mut self) -> Option<Self::Item> {
        let mut rec = [0u8; EVENT_SIZE];
        loop {
            // read_exact retries on Interrupted itself.
            match self.src.read_exact(&mut rec) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return None,
                Err(e) => return Some(Err(e)),
            }
            if let Some((dx, dy)) = self.decoder.feed(&rec) {
                let (x, y) = self.reader.to_panel(dx, dy);
                return Some(Ok(Tap { x, y }));
            }
        }
    }
}

/// The state of one touch, fed one record at a time.
#[derive(Debug, Default)]
struct Decoder {
    x: Option<f64>,
    y: Option<f64>,
    pressed: bool,
    /// Set by `BTN_TOUCH` 0 within the current frame and acted on at
    /// `SYN_REPORT`, so the coordinates are the complete set of that frame.
    released: bool,
}

impl Decoder {
    /// Feeds one record. Returns the device coordinates of a tap when the
    /// record completes one.
    ///
    /// A tap is emitted on RELEASE, not on press: the release is when the
    /// user commits, and a press dragged off a control does not fire it. The
    /// coordinates are the last ones before the release.
    fn feed(&mut self, rec: &[u8; EVENT_SIZE]) -> Option<(f64, f64)> {
        // Bytes 0..8 are the timeval; the decoder does not use it.
        let kind = u16::from_le_bytes([rec[8], rec[9]]);
        let code = u16::from_le_bytes([rec[10], rec[11]]);
        let value = i32::from_le_bytes([rec[12], rec[13], rec[14], rec[15]]);

        match (kind, code) {
            (EV_ABS, ABS_X) => self.x = Some(f64::from(value)),
            (EV_ABS, ABS_Y) => self.y = Some(f64::from(value)),
            (EV_KEY, BTN_TOUCH) => match value {
                1 => self.pressed = true,
                0 => self.released = true,
                // 2 is autorepeat: the finger is still down.
                _ => {}
            },
            (EV_SYN, SYN_REPORT) if self.released => {
                let tap = match (self.pressed, self.x, self.y) {
                    (true, Some(x), Some(y)) => Some((x, y)),
                    _ => None,
                };
                // Reset the whole touch, not only the button. The digitizer
                // sends an axis only when it CHANGES, so coordinates kept
                // across taps would decode a frame with no coordinates at
                // the previous tap's position.
                *self = Self::default();
                return tap;
            }
            _ => {}
        }
        None
    }
}

/// A one-slot queue that keeps only the newest tap.
///
/// The consumer spends over a second in a render. With a blocking queue the
/// decode thread stops reading the device for that time, taps wait in the
/// kernel's evdev queue, and the next one delivered is from a screen that is
/// gone: that is why "close" looked broken (the close tap was queued behind
/// the tap that opened the dialog). A wall panel wants the LATEST intent, so
/// a new tap replaces an unread one.
#[derive(Debug, Default)]
struct Slot {
    tap: Option<Tap>,
    /// The decode thread has stopped.
    closed: bool,
    /// The receiver is dropped.
    abandoned: bool,
}

#[derive(Debug, Default)]
struct Shared {
    slot: Mutex<Slot>,
    ready: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Slot> {
        // The slot holds plain data, so a poisoned lock is still consistent.
        self.slot.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn latest() -> (TapSender, TapReceiver) {
    let shared = Arc::new(Shared::default());
    (
        TapSender {
            shared: Arc::clone(&shared),
        },
        TapReceiver { shared },
    )
}

struct TapSender {
    shared: Arc<Shared>,
}

impl TapSender {
    /// Replaces any unread tap. Returns false when the receiver is gone.
    fn send(&self, tap: Tap) -> bool {
        let mut slot = self.shared.lock();
        if slot.abandoned {
            return false;
        }
        slot.tap = Some(tap);
        self.shared.ready.notify_one();
        true
    }
}

impl Drop for TapSender {
    fn drop(&mut self) {
        self.shared.lock().closed = true;
        self.shared.ready.notify_all();
    }
}

/// The receiving end of [`Reader::spawn`]. Holds at most one tap, the newest.
#[derive(Debug)]
pub struct TapReceiver {
    shared: Arc<Shared>,
}

impl TapReceiver {
    /// Waits for a tap. Returns `None` when the decode thread has stopped
    /// and no tap is left.
    pub fn recv(&self) -> Option<Tap> {
        let mut slot = self.shared.lock();
        loop {
            if let Some(tap) = slot.tap.take() {
                return Some(tap);
            }
            if slot.closed {
                return None;
            }
            slot = self
                .shared
                .ready
                .wait(slot)
                .unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Waits for a tap for at most `timeout`.
    ///
    /// # Errors
    ///
    /// [`RecvTimeoutError::Timeout`] when no tap came in time, and
    /// [`RecvTimeoutError::Disconnected`] when the decode thread has stopped
    /// and no tap is left.
    pub fn recv_timeout(&self, timeout: Duration) -> Result<Tap, RecvTimeoutError> {
        let deadline = Instant::now() + timeout;
        let mut slot = self.shared.lock();
        loop {
            if let Some(tap) = slot.tap.take() {
                return Ok(tap);
            }
            if slot.closed {
                return Err(RecvTimeoutError::Disconnected);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(RecvTimeoutError::Timeout);
            }
            slot = self
                .shared
                .ready
                .wait_timeout(slot, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

impl Drop for TapReceiver {
    fn drop(&mut self) {
        self.shared.lock().abandoned = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};

    /// The board's panel: portrait digitizer, landscape UI.
    fn board() -> Reader {
        Reader::new(Rotation::Deg270, 480.0, 1920.0)
    }

    /// One `input_event` record in the board's 32-bit layout. The timeval
    /// stays zero: the decoder does not read it.
    fn event(b: &mut Vec<u8>, kind: u16, code: u16, value: i32) {
        let mut rec = [0u8; EVENT_SIZE];
        rec[8..10].copy_from_slice(&kind.to_le_bytes());
        rec[10..12].copy_from_slice(&code.to_le_bytes());
        rec[12..16].copy_from_slice(&value.to_le_bytes());
        b.extend_from_slice(&rec);
    }

    fn press(b: &mut Vec<u8>, x: i32, y: i32) {
        event(b, EV_KEY, BTN_TOUCH, 1);
        event(b, EV_ABS, ABS_X, x);
        event(b, EV_ABS, ABS_Y, y);
        event(b, EV_SYN, SYN_REPORT, 0);
    }

    fn release(b: &mut Vec<u8>) {
        event(b, EV_KEY, BTN_TOUCH, 0);
        event(b, EV_SYN, SYN_REPORT, 0);
    }

    fn decode(src: impl Read) -> Vec<Tap> {
        board().taps(src).collect::<io::Result<_>>().unwrap()
    }

    /// A wrong rotation still hit-tests plausibly near the centre, so the
    /// corners are what tell a correct mapping from a mirrored one. The
    /// expectation comes from `fb::pack` (page pixel `(page_w-1-fy, fx)` into
    /// framebuffer pixel `(fx, fy)`), not from the implementation's
    /// arithmetic: the old test copied the wrong arithmetic and stayed green.
    #[test]
    fn rotate_270_maps_corners_as_pack_does() {
        let pack_inverse = |dx: f64, dy: f64| (1920.0 - 1.0 - dy, dx);
        for (name, dx, dy) in [
            ("device top-left", 0.0, 0.0),
            ("device top-right", 479.0, 0.0),
            ("device bottom-left", 0.0, 1919.0),
            ("device bottom-right", 479.0, 1919.0),
            // Measured on the hardware: a finger on the panel's top-left.
            ("hardware top-left tap", 90.0, 1860.0),
        ] {
            assert_eq!(board().to_panel(dx, dy), pack_inverse(dx, dy), "{name}");
        }
    }

    /// The user-visible contract: tapping the clock (top-left) raises the
    /// device sheet. The device reading is from the hardware, so this fails
    /// even if someone "fixes" the corner table to match a broken mapping.
    #[test]
    fn top_left_tap_lands_in_the_corner_region() {
        let (x, y) = board().to_panel(90.0, 1860.0);
        assert!(
            x < 100.0 && y < 100.0,
            "a top-left tap maps to ({x},{y}), outside the 100px corner region"
        );
    }

    /// A sign error puts coordinates negative or past the edge.
    #[test]
    fn rotate_270_stays_in_bounds() {
        for dx in (0..480).step_by(17) {
            for dy in (0..1920).step_by(43) {
                let (x, y) = board().to_panel(f64::from(dx), f64::from(dy));
                assert!(
                    (0.0..1920.0).contains(&x) && (0.0..480.0).contains(&y),
                    "to_panel({dx},{dy}) = ({x},{y}), outside 1920x480"
                );
            }
        }
    }

    /// The board is 32-bit ARM: 2 × u32 timeval + u16 + u16 + i32.
    #[test]
    fn event_size_matches_the_board() {
        assert_eq!(EVENT_SIZE, 4 + 4 + 2 + 2 + 4);
    }

    #[test]
    fn emits_on_release_in_panel_space() {
        let mut b = Vec::new();
        press(&mut b, 100, 800);
        release(&mut b);
        // device (100,800) -> panel (1919-800, 100)
        assert_eq!(
            decode(Cursor::new(b)),
            [Tap {
                x: 1119.0,
                y: 100.0
            }]
        );
    }

    /// A press with no release is a finger still down. Emitting on press would
    /// fire when a user brushes the panel and make a drag off a control
    /// impossible.
    #[test]
    fn ignores_a_press_without_release() {
        let mut b = Vec::new();
        press(&mut b, 100, 800);
        assert_eq!(decode(Cursor::new(b)), []);
    }

    /// The digitizer sends an axis only when it changes, so a press/release
    /// with no coordinates must not reuse the previous tap's position.
    #[test]
    fn resets_coordinates_between_taps() {
        let mut b = Vec::new();
        press(&mut b, 100, 800);
        release(&mut b);
        event(&mut b, EV_KEY, BTN_TOUCH, 1);
        event(&mut b, EV_SYN, SYN_REPORT, 0);
        release(&mut b);
        assert_eq!(decode(Cursor::new(b)).len(), 1);
    }

    /// `BTN_TOUCH` value 2 is autorepeat (the finger is still down), not a
    /// release.
    #[test]
    fn autorepeat_is_not_a_release() {
        let mut b = Vec::new();
        press(&mut b, 100, 800);
        event(&mut b, EV_KEY, BTN_TOUCH, 2);
        event(&mut b, EV_SYN, SYN_REPORT, 0);
        assert_eq!(decode(Cursor::new(b)), []);
    }

    /// A record split across two reads still decodes.
    #[test]
    fn decodes_records_split_across_reads() {
        let mut b = Vec::new();
        press(&mut b, 100, 800);
        release(&mut b);
        let src = Cursor::new(b[..7].to_vec()).chain(Cursor::new(b[7..].to_vec()));
        assert_eq!(
            decode(src),
            [Tap {
                x: 1119.0,
                y: 100.0
            }]
        );
    }

    fn device_file(b: &[u8]) -> tempfile::NamedTempFile {
        let mut f = tempfile::NamedTempFile::new().unwrap();
        f.write_all(b).unwrap();
        f
    }

    #[test]
    fn spawn_delivers_a_tap_then_disconnects() {
        let mut b = Vec::new();
        press(&mut b, 100, 800);
        release(&mut b);
        let f = device_file(&b);
        let rx = board().spawn(f.path()).unwrap();
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)),
            Ok(Tap {
                x: 1119.0,
                y: 100.0
            })
        );
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)),
            Err(RecvTimeoutError::Disconnected)
        );
    }

    #[test]
    fn spawn_reports_a_missing_device() {
        assert!(board().spawn("/nonexistent/event0").is_err());
    }

    /// A slow consumer gets the newest tap, not a stale one. This is the bug
    /// that made "close" look broken on the panel (see [`Slot`]).
    #[test]
    fn slow_consumer_gets_the_latest_tap() {
        let mut b = Vec::new();
        for (x, y) in [(100, 200), (200, 600), (300, 1200)] {
            press(&mut b, x, y);
            release(&mut b);
        }
        let f = device_file(&b);
        let rx = board().spawn(f.path()).unwrap();
        // A slow render: let the reader run ahead.
        thread::sleep(Duration::from_millis(200));
        // device (300,1200) -> panel (719, 300)
        assert_eq!(rx.recv(), Some(Tap { x: 719.0, y: 300.0 }));
        assert_eq!(rx.recv(), None);
    }
}
