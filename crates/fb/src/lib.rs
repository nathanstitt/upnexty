//! Rasterizes HTML with omnidoc and writes it to the Linux framebuffer.
//!
//! The panel is 480x1920 portrait and the UI is a 1920x480 landscape page, so
//! a frame is laid out landscape, rasterized, rotated by [`pack`] into the
//! panel's XR24 layout, and written with [`write`].

use std::fmt;
use std::fs;
use std::io::{self, Write as _};
use std::num::NonZeroU32;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use omnidoc::{AlphaKind, Document, OpenOptions, Pixmap, RasterOptions, Rgba8};
use omnidoc_resource::ResourceLoader;

/// The sysfs directory that holds one entry for each framebuffer device.
pub const SYSFS_GRAPHICS: &str = "/sys/class/graphics";

/// An error of this crate.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("read {}", path.display())]
    Geometry {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("unexpected virtual_size {0:?}")]
    VirtualSize(String),
    #[error("framebuffer device path {} has no file name", .0.display())]
    DeviceName(PathBuf),
    #[error("layout")]
    Layout(#[source] omnidoc::Error),
    #[error("rasterize")]
    Rasterize(#[source] omnidoc::Error),
    #[error("start render thread")]
    Spawn(#[source] io::Error),
    #[error("render did not finish in {0:?}")]
    Timeout(Duration),
    #[error("render panicked: {0}")]
    Panic(String),
    #[error("render thread ended without a result")]
    Disconnected,
    #[error("unsupported rotation {0} (use 0, 90, 180 or 270)")]
    Rotation(String),
    #[error("pixmap {width}x{height} has {len} bytes, want {want}")]
    PixmapData {
        width: u32,
        height: u32,
        len: usize,
        want: usize,
    },
    #[error("rotation {rotation} needs a {want} framebuffer for a {page} page, got {fb}")]
    SizeMismatch {
        rotation: Rotation,
        page: Size,
        fb: Size,
        want: Size,
    },
    #[error("short framebuffer dump: {len} bytes, need {want}")]
    ShortDump { len: usize, want: usize },
    #[error("write {}", path.display())]
    Write {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// A size in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Size {
    pub width: u32,
    pub height: u32,
}

impl Size {
    pub const fn new(width: u32, height: u32) -> Self {
        Self { width, height }
    }

    /// The size with width and height swapped.
    pub const fn transposed(self) -> Self {
        Self::new(self.height, self.width)
    }

    fn pixels(self) -> usize {
        self.width as usize * self.height as usize
    }
}

impl fmt::Display for Size {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}x{}", self.width, self.height)
    }
}

/// A clockwise rotation from the page to the framebuffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Rotation {
    #[default]
    R0,
    R90,
    R180,
    R270,
}

impl Rotation {
    pub const fn degrees(self) -> u32 {
        match self {
            Self::R0 => 0,
            Self::R90 => 90,
            Self::R180 => 180,
            Self::R270 => 270,
        }
    }

    /// The rotation that undoes this one.
    pub const fn inverse(self) -> Self {
        match self {
            Self::R0 => Self::R0,
            Self::R90 => Self::R270,
            Self::R180 => Self::R180,
            Self::R270 => Self::R90,
        }
    }

    /// True for 90 and 270, which swap width and height.
    pub const fn swaps_axes(self) -> bool {
        matches!(self, Self::R90 | Self::R270)
    }

    /// The size of an image of `size` after this rotation.
    pub const fn apply(self, size: Size) -> Size {
        if self.swaps_axes() {
            size.transposed()
        } else {
            size
        }
    }
}

impl fmt::Display for Rotation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.degrees())
    }
}

impl TryFrom<u32> for Rotation {
    type Error = Error;

    fn try_from(degrees: u32) -> Result<Self, Error> {
        match degrees {
            0 => Ok(Self::R0),
            90 => Ok(Self::R90),
            180 => Ok(Self::R180),
            270 => Ok(Self::R270),
            other => Err(Error::Rotation(other.to_string())),
        }
    }
}

impl FromStr for Rotation {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Error> {
        s.trim()
            .parse::<u32>()
            .map_err(|_| Error::Rotation(s.to_owned()))
            .and_then(Rotation::try_from)
    }
}

/// The resolution of framebuffer `dev` (for example `/dev/fb0`), from
/// `/sys/class/graphics/<name>/virtual_size`.
pub fn geometry(dev: &Path) -> Result<Size, Error> {
    geometry_in(Path::new(SYSFS_GRAPHICS), dev)
}

/// [`geometry`] with the sysfs graphics directory as a parameter, for tests.
pub fn geometry_in(sysfs_graphics: &Path, dev: &Path) -> Result<Size, Error> {
    let name = dev
        .file_name()
        .ok_or_else(|| Error::DeviceName(dev.to_owned()))?;
    let path = sysfs_graphics.join(name).join("virtual_size");
    let raw = fs::read_to_string(&path).map_err(|source| Error::Geometry { path, source })?;
    parse_virtual_size(&raw).ok_or(Error::VirtualSize(raw))
}

fn parse_virtual_size(raw: &str) -> Option<Size> {
    let (w, h) = raw.trim().split_once(',')?;
    Some(Size::new(w.trim().parse().ok()?, h.trim().parse().ok()?))
}

/// Where one render spent its time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Timing {
    /// Parse, cascade and layout.
    pub layout: Duration,
    /// Paint.
    pub raster: Duration,
}

/// The result of a render.
#[derive(Debug, Clone)]
pub struct Rendered {
    pub pixmap: Pixmap,
    pub timing: Timing,
}

/// Lays out and rasterizes an HTML document at exactly `page` pixels.
///
/// The page size is required: without it the layout viewport defaults to
/// 1280px and the fit-to-raster scale keeps the aspect ratio, so a 1920x480
/// render comes back 1280x480 with white bars at the sides.
pub fn render_html(
    html: &[u8],
    page: Size,
    loader: Option<Arc<dyn ResourceLoader>>,
) -> Result<Rendered, Error> {
    let mut opts = OpenOptions::new().page_size(f64::from(page.width), f64::from(page.height));
    if let Some(loader) = loader {
        opts = opts.resource_loader(loader);
    }
    let t0 = Instant::now();
    let doc = Document::open_html_bytes(html, opts).map_err(Error::Layout);
    let layout = t0.elapsed();
    let doc = doc?;

    let raster_opts = RasterOptions {
        max_width_px: NonZeroU32::new(page.width),
        max_height_px: NonZeroU32::new(page.height),
        background: Some(Rgba8::new(255, 255, 255, 255)),
        ..RasterOptions::default()
    };
    let t0 = Instant::now();
    let pixmap = doc
        .rasterize_page(0, &raster_opts)
        .map_err(Error::Rasterize)?;
    let raster = t0.elapsed();
    Ok(Rendered {
        pixmap,
        timing: Timing { layout, raster },
    })
}

/// [`render_html`] on a worker thread, with a time limit.
///
/// omnidoc has no cancellation, so a render that runs past `timeout` is not
/// stopped: it keeps one core busy until it ends, and its result is dropped.
/// The caller gets [`Error::Timeout`] at once and can skip the frame. A panic
/// in the render comes back as [`Error::Panic`], so one bad frame does not
/// end the render loop.
pub fn render_html_with_timeout(
    html: Vec<u8>,
    page: Size,
    loader: Option<Arc<dyn ResourceLoader>>,
    timeout: Duration,
) -> Result<Rendered, Error> {
    run_with_timeout(timeout, move || render_html(&html, page, loader))
}

/// Runs `job` on a new thread and waits at most `timeout` for it.
fn run_with_timeout<T, F>(timeout: Duration, job: F) -> Result<T, Error>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, Error> + Send + 'static,
{
    let (tx, rx) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("fb-render".into())
        .spawn(move || {
            let result = panic::catch_unwind(AssertUnwindSafe(job))
                .unwrap_or_else(|payload| Err(Error::Panic(panic_message(payload.as_ref()))));
            // The receiver is gone after a timeout; nobody wants the result.
            let _ = tx.send(result);
        })
        .map_err(Error::Spawn)?;
    match rx.recv_timeout(timeout) {
        Ok(result) => result,
        Err(RecvTimeoutError::Timeout) => Err(Error::Timeout(timeout)),
        Err(RecvTimeoutError::Disconnected) => Err(Error::Disconnected),
    }
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".to_owned()
    }
}

/// Rows of destination pixels that one pass of a quarter turn writes. The
/// source is read 16 pixels (one 64-byte cache line) at a time instead of one
/// pixel for each cache line.
const BAND: usize = 16;

/// Converts `pixmap` to XR24 bytes (B,G,R,X) for an `fb`-sized framebuffer,
/// rotated clockwise by `rotation` and composited over white.
///
/// A size that does not match is an error, not a crop: a crop would put a
/// wrong image on the panel with nothing to say why.
pub fn pack(pixmap: &Pixmap, fb: Size, rotation: Rotation) -> Result<Vec<u8>, Error> {
    let page = Size::new(pixmap.width, pixmap.height);
    let want_len = page.pixels() * 4;
    if pixmap.data.len() != want_len {
        return Err(Error::PixmapData {
            width: page.width,
            height: page.height,
            len: pixmap.data.len(),
            want: want_len,
        });
    }
    let want = rotation.apply(page);
    if fb != want {
        return Err(Error::SizeMismatch {
            rotation,
            page,
            fb,
            want,
        });
    }
    let mut out = vec![0u8; want_len];
    let (src, _) = pixmap.data.as_chunks::<4>();
    let (dst, _) = out.as_chunks_mut::<4>();
    match pixmap.alpha {
        AlphaKind::Premultiplied => rotate(src, page, rotation, dst, premultiplied_to_xr24),
        AlphaKind::Straight => rotate(src, page, rotation, dst, straight_to_xr24),
    }
    Ok(out)
}

/// RGBA (premultiplied) over white to B,G,R,X. For valid premultiplied data
/// each channel is at most alpha, so the sum cannot pass 255.
#[inline(always)]
fn premultiplied_to_xr24(p: &[u8; 4]) -> [u8; 4] {
    let inv = 255 - p[3];
    [
        p[2].saturating_add(inv),
        p[1].saturating_add(inv),
        p[0].saturating_add(inv),
        0,
    ]
}

/// RGBA (straight) over white to B,G,R,X.
#[inline(always)]
fn straight_to_xr24(p: &[u8; 4]) -> [u8; 4] {
    if p[3] == 255 {
        return [p[2], p[1], p[0], 0];
    }
    let a = u16::from(p[3]);
    let white = 255 * (255 - a) + 127;
    // At most 255*255 + 127 < u16::MAX; the quotient is at most 255.
    let mix = |c: u8| ((u16::from(c) * a + white) / 255) as u8;
    [mix(p[2]), mix(p[1]), mix(p[0]), 0]
}

/// XR24 to opaque RGBA.
#[inline(always)]
fn xr24_to_rgba(p: &[u8; 4]) -> [u8; 4] {
    [p[2], p[1], p[0], 255]
}

/// Converts the XR24 dump of an `fb`-sized framebuffer back to an RGBA page,
/// undoing `rotation` (the one that [`pack`] applied). Bytes after the frame
/// are ignored, as `/dev/fb0` can be larger than one frame.
pub fn unpack(raw: &[u8], fb: Size, rotation: Rotation) -> Result<Pixmap, Error> {
    let want = fb.pixels() * 4;
    let frame = raw.get(..want).ok_or(Error::ShortDump {
        len: raw.len(),
        want,
    })?;
    let page = rotation.apply(fb);
    let mut pixmap = Pixmap::new(page.width, page.height, AlphaKind::Straight);
    let (src, _) = frame.as_chunks::<4>();
    let (dst, _) = pixmap.data.as_chunks_mut::<4>();
    rotate(src, fb, rotation.inverse(), dst, xr24_to_rgba);
    Ok(pixmap)
}

/// Writes `rotation` of the `src_size` image `src` to `dst`, converting each
/// pixel with `conv`. Both slices hold `src_size.pixels()` pixels.
///
/// Every loop runs on iterators, so there is no bounds check per pixel.
fn rotate<F>(src: &[[u8; 4]], src_size: Size, rotation: Rotation, dst: &mut [[u8; 4]], conv: F)
where
    F: Fn(&[u8; 4]) -> [u8; 4] + Copy,
{
    let src_w = src_size.width as usize;
    debug_assert_eq!(src.len(), src_size.pixels());
    debug_assert_eq!(dst.len(), src.len());
    if src_w == 0 || src.is_empty() {
        return;
    }
    match rotation {
        // fb(x, y) = page(x, y)
        Rotation::R0 => dst.iter_mut().zip(src).for_each(|(d, s)| *d = conv(s)),
        // fb(x, y) = page(w-1-x, h-1-y): the source in reverse order.
        Rotation::R180 => dst
            .iter_mut()
            .zip(src.iter().rev())
            .for_each(|(d, s)| *d = conv(s)),
        // fb(x, y) = page(y, h-1-x): fb row y is page column y, bottom up.
        Rotation::R90 => quarter_turn(src, src_w, dst, false, conv),
        // fb(x, y) = page(w-1-y, x): fb row y is page column w-1-y, top down.
        Rotation::R270 => quarter_turn(src, src_w, dst, true, conv),
    }
}

/// A 90 (`r270 == false`) or 270 degree turn. Each pass fills [`BAND`]
/// destination rows: it walks the source rows once and copies the run of
/// [`BAND`] source pixels that belongs to those rows, so the source is read a
/// cache line at a time and each destination row is written in order.
fn quarter_turn<F>(src: &[[u8; 4]], src_w: usize, dst: &mut [[u8; 4]], r270: bool, conv: F)
where
    F: Fn(&[u8; 4]) -> [u8; 4] + Copy,
{
    // The destination is src_h wide and src_w tall.
    let dst_w = src.len() / src_w;
    for (band_index, band) in dst.chunks_mut(dst_w * BAND).enumerate() {
        let y0 = band_index * BAND;
        let n = band.len() / dst_w;
        let mut rows: Vec<_> = band
            .chunks_exact_mut(dst_w)
            .map(<[[u8; 4]]>::iter_mut)
            .collect();
        let src_rows = src.chunks_exact(src_w);
        if r270 {
            // Destination row y0+r is source column w-1-y0-r.
            let cols = src_w - y0 - n..src_w - y0;
            for row in src_rows {
                scatter(&mut rows, row[cols.clone()].iter().rev(), conv);
            }
        } else {
            // Destination row y0+r is source column y0+r; x runs bottom up.
            let cols = y0..y0 + n;
            for row in src_rows.rev() {
                scatter(&mut rows, row[cols.clone()].iter(), conv);
            }
        }
    }
}

/// Writes the next pixel of each destination row from `run`.
#[inline(always)]
fn scatter<'a, 'b, F>(
    rows: &mut [std::slice::IterMut<'a, [u8; 4]>],
    run: impl Iterator<Item = &'b [u8; 4]>,
    conv: F,
) where
    F: Fn(&[u8; 4]) -> [u8; 4],
{
    for (row, p) in rows.iter_mut().zip(run) {
        if let Some(d) = row.next() {
            *d = conv(p);
        }
    }
}

/// Writes a packed buffer to the framebuffer device, from offset 0.
pub fn write(dev: &Path, buf: &[u8]) -> Result<(), Error> {
    let err = |source| Error::Write {
        path: dev.to_owned(),
        source,
    };
    let mut file = fs::OpenOptions::new().write(true).open(dev).map_err(err)?;
    file.write_all(buf).map_err(err)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opaque(width: u32, height: u32, rgb: [u8; 3]) -> Pixmap {
        let mut p = Pixmap::new(width, height, AlphaKind::Straight);
        for px in p.data.as_chunks_mut::<4>().0 {
            px.copy_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
        }
        p
    }

    fn set(p: &mut Pixmap, x: u32, y: u32, rgba: [u8; 4]) {
        let i = (y * p.width + x) as usize * 4;
        p.data[i..i + 4].copy_from_slice(&rgba);
    }

    /// The B,G,R bytes of framebuffer pixel (x, y).
    fn fb_px(buf: &[u8], fb_w: u32, x: u32, y: u32) -> [u8; 3] {
        let i = (y * fb_w + x) as usize * 4;
        [buf[i], buf[i + 1], buf[i + 2]]
    }

    /// Every pixel different, so a misplaced pixel cannot hide.
    fn pattern(width: u32, height: u32) -> Pixmap {
        let mut p = Pixmap::new(width, height, AlphaKind::Straight);
        for y in 0..height {
            for x in 0..width {
                let i = y * width + x;
                set(&mut p, x, y, [i as u8, (i >> 8) as u8, (x ^ y) as u8, 255]);
            }
        }
        p
    }

    /// The per-pixel mapping, written out plainly, to check the fast loops.
    fn reference_pack(p: &Pixmap, rotation: Rotation) -> Vec<u8> {
        let (pw, ph) = (p.width as usize, p.height as usize);
        let fb = rotation.apply(Size::new(p.width, p.height));
        let (fw, fh) = (fb.width as usize, fb.height as usize);
        let mut out = vec![0; fw * fh * 4];
        for y in 0..fh {
            for x in 0..fw {
                let (sx, sy) = match rotation {
                    Rotation::R0 => (x, y),
                    Rotation::R90 => (y, ph - 1 - x),
                    Rotation::R180 => (pw - 1 - x, ph - 1 - y),
                    Rotation::R270 => (pw - 1 - y, x),
                };
                let s = (sy * pw + sx) * 4;
                let d = (y * fw + x) * 4;
                out[d] = p.data[s + 2];
                out[d + 1] = p.data[s + 1];
                out[d + 2] = p.data[s];
            }
        }
        out
    }

    const ALL: [Rotation; 4] = [Rotation::R0, Rotation::R90, Rotation::R180, Rotation::R270];

    #[test]
    fn geometry_reads_virtual_size() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("fb0")).unwrap();
        fs::write(dir.path().join("fb0/virtual_size"), "480,1920\n").unwrap();
        let size = geometry_in(dir.path(), Path::new("/dev/fb0")).unwrap();
        assert_eq!(size, Size::new(480, 1920));
    }

    #[test]
    fn geometry_rejects_bad_virtual_size() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("fb0")).unwrap();
        for bad in ["480", "480,x", "a,b,c", ""] {
            fs::write(dir.path().join("fb0/virtual_size"), bad).unwrap();
            let err = geometry_in(dir.path(), Path::new("/dev/fb0")).unwrap_err();
            assert!(matches!(err, Error::VirtualSize(_)), "{bad:?}: {err:?}");
        }
    }

    #[test]
    fn geometry_reports_missing_device() {
        let dir = tempfile::tempdir().unwrap();
        let err = geometry_in(dir.path(), Path::new("/dev/fb7")).unwrap_err();
        assert!(matches!(err, Error::Geometry { .. }), "{err:?}");
    }

    #[test]
    fn rotation_parses_degrees() {
        assert_eq!("270".parse::<Rotation>().unwrap(), Rotation::R270);
        assert_eq!(Rotation::try_from(90).unwrap(), Rotation::R90);
        assert!("45".parse::<Rotation>().is_err());
        assert!("x".parse::<Rotation>().is_err());
        for r in ALL {
            assert_eq!(r.degrees().to_string().parse::<Rotation>().unwrap(), r);
        }
    }

    #[test]
    fn render_html_renders_at_requested_size() {
        let html = br#"<html><body style="margin:0"><div>hi</div></body></html>"#;
        let r = render_html(html, Size::new(1920, 480), None).unwrap();
        assert_eq!((r.pixmap.width, r.pixmap.height), (1920, 480));
        assert_eq!(r.pixmap.data.len(), 1920 * 480 * 4);
    }

    #[test]
    fn render_html_with_timeout_returns_the_render() {
        let html = br#"<html><body style="margin:0;background:#f00"></body></html>"#.to_vec();
        let r = render_html_with_timeout(html, Size::new(40, 20), None, Duration::from_secs(60))
            .unwrap();
        let buf = pack(&r.pixmap, Size::new(40, 20), Rotation::R0).unwrap();
        assert_eq!(fb_px(&buf, 40, 10, 10), [0, 0, 255]);
    }

    /// A loader that stands in for a render that does not end.
    struct Loader(fn());

    impl ResourceLoader for Loader {
        fn load(
            &self,
            _reference: &str,
        ) -> Result<omnidoc_resource::Resource, omnidoc_resource::LoadError> {
            (self.0)();
            Err(omnidoc_resource::LoadError::NotFound(String::new()))
        }
    }

    const IMG_HTML: &[u8] = br#"<html><body><img src="a.png"></body></html>"#;

    #[test]
    fn render_html_with_timeout_times_out() {
        let loader = Arc::new(Loader(|| thread::sleep(Duration::from_secs(5))));
        let t0 = Instant::now();
        let err = render_html_with_timeout(
            IMG_HTML.to_vec(),
            Size::new(40, 20),
            Some(loader),
            Duration::from_millis(100),
        )
        .unwrap_err();
        assert!(matches!(err, Error::Timeout(_)), "{err:?}");
        assert!(
            t0.elapsed() < Duration::from_secs(4),
            "waited for the render"
        );
    }

    /// omnidoc catches a panic in a resource loader itself, so the panic is
    /// raised by the job here rather than through a loader.
    #[test]
    fn run_with_timeout_turns_a_panic_into_an_error() {
        let n = 7;
        let jobs: [Box<dyn FnOnce() -> Result<(), Error> + Send>; 2] = [
            Box::new(|| panic!("render exploded")),
            Box::new(move || panic!("render exploded at {n}")),
        ];
        for job in jobs {
            match run_with_timeout(Duration::from_secs(60), job) {
                Err(Error::Panic(msg)) => assert!(msg.starts_with("render exploded"), "{msg}"),
                other => panic!("want Error::Panic, got {other:?}"),
            }
        }
    }

    #[test]
    fn pack_produces_correct_size() {
        let p = Pixmap::new(1920, 480, AlphaKind::Premultiplied);
        let buf = pack(&p, Size::new(480, 1920), Rotation::R270).unwrap();
        assert_eq!(buf.len(), 480 * 1920 * 4);
    }

    #[test]
    fn pack_writes_bgrx() {
        let p = opaque(4, 2, [255, 0, 0]);
        let buf = pack(&p, Size::new(2, 4), Rotation::R270).unwrap();
        assert_eq!(&buf[..4], &[0, 0, 255, 0]);
    }

    /// With fb(x, y) = page(w-1-y, x), page(0, 0) lands at fb(0, w-1).
    #[test]
    fn pack_rotates_270() {
        let mut p = opaque(4, 2, [0, 0, 0]);
        set(&mut p, 0, 0, [0, 255, 0, 255]);
        let buf = pack(&p, Size::new(2, 4), Rotation::R270).unwrap();
        assert_eq!(fb_px(&buf, 2, 0, 3), [0, 255, 0]);
    }

    /// With fb(x, y) = page(y, h-1-x), page(0, 0) lands at fb(h-1, 0).
    #[test]
    fn pack_rotates_90() {
        let mut p = opaque(4, 2, [0, 0, 0]);
        set(&mut p, 0, 0, [0, 0, 255, 255]);
        let buf = pack(&p, Size::new(2, 4), Rotation::R90).unwrap();
        assert_eq!(fb_px(&buf, 2, 1, 0), [255, 0, 0]);
    }

    #[test]
    fn pack_rotates_180() {
        let mut p = opaque(2, 2, [0, 0, 0]);
        set(&mut p, 0, 0, [255, 0, 0, 255]);
        let buf = pack(&p, Size::new(2, 2), Rotation::R180).unwrap();
        assert_eq!(fb_px(&buf, 2, 1, 1), [0, 0, 255]);
    }

    #[test]
    fn pack_rotate_0_is_identity() {
        let mut p = opaque(2, 2, [0, 0, 0]);
        set(&mut p, 0, 0, [0, 0, 255, 255]);
        let buf = pack(&p, Size::new(2, 2), Rotation::R0).unwrap();
        assert_eq!(fb_px(&buf, 2, 0, 0), [255, 0, 0]);
    }

    /// Sizes that are not a multiple of the band, so the last band is short.
    #[test]
    fn pack_matches_the_plain_mapping() {
        for (w, h) in [(37, 23), (1, 5), (5, 1), (16, 16), (33, 17)] {
            let p = pattern(w, h);
            for r in ALL {
                let fb = r.apply(Size::new(w, h));
                let got = pack(&p, fb, r).unwrap();
                assert!(got == reference_pack(&p, r), "{w}x{h} rotate {r}");
            }
        }
    }

    #[test]
    fn unpack_undoes_pack() {
        let p = pattern(37, 23);
        for r in ALL {
            let fb = r.apply(Size::new(37, 23));
            let mut raw = pack(&p, fb, r).unwrap();
            raw.extend_from_slice(&[9; 64]); // a device larger than the frame
            let back = unpack(&raw, fb, r).unwrap();
            assert_eq!((back.width, back.height), (37, 23), "rotate {r}");
            assert!(back.data == p.data, "rotate {r}");
        }
    }

    #[test]
    fn unpack_rejects_a_short_dump() {
        let err = unpack(&[0; 15], Size::new(2, 2), Rotation::R0).unwrap_err();
        assert!(
            matches!(err, Error::ShortDump { len: 15, want: 16 }),
            "{err:?}"
        );
    }

    #[test]
    fn pack_rejects_a_size_mismatch_at_270() {
        let p = Pixmap::new(1920, 480, AlphaKind::Premultiplied);
        let err = pack(&p, Size::new(480, 480), Rotation::R270).unwrap_err();
        assert!(matches!(err, Error::SizeMismatch { .. }), "{err:?}");
    }

    #[test]
    fn pack_rejects_a_size_mismatch_at_0() {
        let p = Pixmap::new(2, 2, AlphaKind::Premultiplied);
        let err = pack(&p, Size::new(4, 4), Rotation::R0).unwrap_err();
        assert!(matches!(err, Error::SizeMismatch { .. }), "{err:?}");
    }

    #[test]
    fn pack_rejects_short_pixmap_data() {
        let mut p = Pixmap::new(2, 2, AlphaKind::Premultiplied);
        p.data.pop();
        let err = pack(&p, Size::new(2, 2), Rotation::R0).unwrap_err();
        assert!(matches!(err, Error::PixmapData { .. }), "{err:?}");
    }

    #[test]
    fn pack_composites_over_white() {
        // Transparent, half-covered red, opaque blue.
        let mut pre = Pixmap::new(3, 1, AlphaKind::Premultiplied);
        set(&mut pre, 1, 0, [128, 0, 0, 128]);
        set(&mut pre, 2, 0, [0, 0, 255, 255]);
        let mut straight = Pixmap::new(3, 1, AlphaKind::Straight);
        set(&mut straight, 1, 0, [255, 0, 0, 128]);
        set(&mut straight, 2, 0, [0, 0, 255, 255]);
        for p in [pre, straight] {
            let buf = pack(&p, Size::new(3, 1), Rotation::R0).unwrap();
            assert_eq!(fb_px(&buf, 3, 0, 0), [255, 255, 255], "{:?}", p.alpha);
            assert_eq!(fb_px(&buf, 3, 1, 0), [127, 127, 255], "{:?}", p.alpha);
            assert_eq!(fb_px(&buf, 3, 2, 0), [255, 0, 0], "{:?}", p.alpha);
            assert!(buf.as_chunks::<4>().0.iter().all(|px| px[3] == 0), "X byte");
        }
    }

    #[test]
    fn write_writes_from_the_start() {
        let dir = tempfile::tempdir().unwrap();
        let dev = dir.path().join("fb0");
        fs::write(&dev, [7u8; 8]).unwrap();
        write(&dev, &[1, 2, 3, 4]).unwrap();
        assert_eq!(fs::read(&dev).unwrap(), [1, 2, 3, 4, 7, 7, 7, 7]);
    }

    #[test]
    fn write_does_not_create_the_device() {
        let dir = tempfile::tempdir().unwrap();
        let err = write(&dir.path().join("fb9"), &[0; 4]).unwrap_err();
        assert!(matches!(err, Error::Write { .. }), "{err:?}");
    }

    /// `cargo test -p upnext-fb --release -- --ignored --nocapture pack_speed`
    #[test]
    #[ignore = "timing only"]
    fn pack_speed() {
        let p = pattern(1920, 480);
        for r in ALL {
            let fb = r.apply(Size::new(1920, 480));
            let t0 = Instant::now();
            for _ in 0..20 {
                std::hint::black_box(pack(std::hint::black_box(&p), fb, r).unwrap());
            }
            eprintln!("rotate {r}: {:?} per frame", t0.elapsed() / 20);
        }
    }
}
