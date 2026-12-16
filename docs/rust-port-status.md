# omnidoc in Rust: status, and a plan to port the dashboard

Date: 2026-12-05.

## Summary

- omnidoc is now a Rust workspace. The Go library and the Go CLI are deleted on the omnidoc
  branch `rust-device-trait`. That branch is not merged or pushed yet; a cut-over PR comes
  next.
- On this board, the dashboard page renders 3.4 times faster in Rust than in Go, and uses less
  memory (see "Measurement on the board").
- **Action now:** `go.mod` has `replace github.com/nathanstitt/omnidoc => ../omnidoc`. That
  checkout is on the cut-over branch, which has no Go code, so `scripts/build.sh` fails from
  it. Until the dashboard is in Rust, point the `replace` at a Go checkout, for example a
  worktree of omnidoc `main`:

  ```sh
  git -C ../omnidoc worktree add ../omnidoc-go main
  # go.mod: replace github.com/nathanstitt/omnidoc => ../omnidoc-go
  ```

## What was done in omnidoc

- Every part of the Go pipeline was ported to Rust: the PDF, HTML/CSS, SVG, DOCX, XLSX, XLS,
  PPTX, EPUB, RTF, Markdown, CSV/TSV and image frontends; layout; the raster backend; the
  writers; the CLI; the HTTP loader.
- During the port, the Rust output was compared with recordings of the Go output (the
  "differential" tests). The record of each part, its rules and the Go defects that were not
  copied is in omnidoc `docs/port/PORTING.md`.
- Changes from the Go engine:
  - The raster backend is `vello_cpu` (it replaces `x/image/vector` and `rasterx`). Pixels can
    differ a little from Go; the dashboard page differs on 0.47 % of the pixels.
  - The HTTP loader uses `ureq` with `rustls`. `ring` compiles a small amount of C code, so the
    project is no longer free of C.
  - Fixed on 2026-12-05: a document opened by a relative name in the working directory loaded
    no fonts or images (the base `.` of `DirLoader`). Go has the same defect.
- Not ported, by owner decision:
  - **Region rendering** (`RasterizePageRegion`). `fb.Bands` uses it, but the default is 1,
    and the strips never ran in service. For more than one core, use the threads of
    `vello_cpu` or strips in Rust, after a measurement.
  - **Cancellation** (`context.Context`, `WithContext`). The Rust API takes no context.
    `RenderHTMLTimed` uses a 30 s timeout. See "Timeouts" below.
- At cut-over: the differential tests and the Go recordings were deleted. CI runs
  `cargo fmt`, `clippy`, `cargo test` on Linux, macOS and Windows, a `cargo check` for
  `armv7-unknown-linux-gnueabihf`, and `cargo audit`. The CLI 2.0.0 release archives are made
  by cargo-dist.
- The CSS gaps in `docs/omnidoc-gaps.md` are still open. The port copied the Go layout
  behaviour, so each workaround in this repo is still necessary. Run the probes again after
  the move.

## Measurement on the board

Board `10.10.50.112` (RK3506B, 3 × Cortex-A7, 466 MB), Go dashboard stopped. Page:
`internal/view/testdata/dashboard.html` with its Roboto fonts, 1920 × 480, median of 15
frames.

| | parse + layout | paint + raster | frame | peak RSS |
| --- | --- | --- | --- | --- |
| Go (`TestBenchHTMLFile`) | 361 ms | 4010 ms | 4367 ms | 218 MB (test binary) |
| Rust (`html-bench`) | 186 ms | 1079 ms | 1268 ms | 147 MB |

- Rust used 161 % CPU (large gradients are sampled on each core); Go used 111 %.
- 90 % of the Rust raster time is the 10 gradient backgrounds. A faster gradient evaluation is
  the next speed item in omnidoc.
- The Rust render on the board is equal to the Rust render on the Mac (0 pixels differ).

How to build and run the bench for the board (from the omnidoc repo):

```sh
rustup target add armv7-unknown-linux-musleabihf
brew install zig
# zcc: a wrapper that runs `zig cc -target arm-linux-musleabihf -mcpu=cortex_a7 "$@"`
#      without the --target flag that rustc adds
CC_armv7_unknown_linux_musleabihf=zcc AR_armv7_unknown_linux_musleabihf="zig ar" \
CARGO_TARGET_ARMV7_UNKNOWN_LINUX_MUSLEABIHF_LINKER=zcc \
CARGO_TARGET_ARMV7_UNKNOWN_LINUX_MUSLEABIHF_RUSTFLAGS="-C link-self-contained=no -C target-cpu=cortex-a7" \
cargo build --release --target armv7-unknown-linux-musleabihf -p html-bench
```

Stop `/etc/init.d/S99zdashboard` before a run and start it after. `/tmp` is RAM: delete the
files after the run. Give the HTML file by an absolute path.

## Status of the dashboard port (2026-12-05)

- Steps 2 to 4 of "Order of work" are done on branch `rust-port`: a workspace
  of 13 library crates and the `dashboard` binary under `crates/`. 475 tests
  pass; `cargo clippy --workspace --all-targets` gives no warnings.
- The page renders with 0 different pixels from the Go golden
  (`crates/view`, raster test). A `--once` frame on the Mac fetched live weather
  and wrote a correct framebuffer image.
- `scripts/build.sh` makes `build/dashboard` (11 MB, static musl, stripped).
- Step 5 is done on board `upnext` (2026-12-05): the Rust binary is
  `/root/dashboard`. Frames take ~1.8–2.1 s. The Go binary is
  `/root/dashboard.go`; to roll back, put `DAEMON=/root/dashboard.go` in
  `/etc/default/dashboard` and restart. The old init script is
  `/root/S99zdashboard.go-backup`.
- The Go code is deleted from the repo; it is in git history.
- Not done: step 6.
- Not verified on hardware: touch, chime, portal over WiFi, AP mode, Google
  device flow.
- omnidoc is taken by path from `../omnidoc` (PR #185 is not merged).

## Plan: port the dashboard to Rust

The dashboard is about 10 000 lines of Go in 15 packages. Apart from omnidoc it uses only the
Go standard library, so each package maps to a small set of crates. There are 399 Go tests;
port each package's tests with it.

### Shape

- One binary crate (`dashboard`) with one module for each Go package. Plain threads, no async
  runtime: the work is one render loop, a few fetches each minute, and a small HTTP server.
- Build a static `armv7-unknown-linux-musleabihf` binary with the steps above. Keep the binary
  small: the rootfs has about 90 MB free (`opt-level = "s"` or `"z"`, `lto`, `strip`,
  `panic = "unwind"` so that a bad frame can be caught).
- Depend on omnidoc by git, pinned to a commit or tag:

  ```toml
  omnidoc = { git = "https://github.com/nathanstitt/omnidoc", tag = "v2.0.0" }
  ```

  For local work: `omnidoc = { path = "../omnidoc/crates/omnidoc" }`.

### Package map

| Go package | Lines | Rust |
| --- | --- | --- |
| `internal/fb` | 215 | `omnidoc::Document::open_html_bytes(html, OpenOptions::new().page_size(w, h).resource_loader(loader))`, then `rasterize_page(0, &RasterOptions { max_width_px, max_height_px, background, .. })`. The result is an `omnidoc::Pixmap` (`data` is RGBA, see its `alpha` kind). `Pack` (rotate, XR24) and the write to `/dev/fb0` are `std` code. Drop `rasterizeBands`. |
| `internal/view` | 207 + templates | `askama` (templates checked at compile time) or `minijinja`. `html/template` escapes by context: check that each value in `dashboard.html` is escaped the same way. The font loader is an `omnidoc_resource::ResourceLoader` with the fonts in `include_bytes!`. |
| `internal/chart` | 448 | `std` string building; icons with `include_str!`. |
| `internal/model` | ~1700 | Pure code: a direct port. Keep time as a parameter (`chrono` or `jiff`). |
| `internal/calendar` | 1261 | iCal parse and RRULE expansion: port by hand, as the Go code is, with its tests. The Google API client: `ureq` + `serde_json`. |
| `internal/googleauth` | 1033 | OAuth device flow and token refresh: `ureq` + `serde`. Keep one token file for each account. |
| `internal/weather`, `internal/quote` | 318 | `ureq` + `serde`. |
| `internal/config` | 390 | `serde_json` with the same validation. |
| `internal/portal` | ~1580 + templates | A small sync HTTP server (`tiny_http`); `hmac` + `sha2` + `subtle` for the auth; `getrandom` for keys; the same templates engine as `view`. |
| `internal/touch` | 231 | Read `/dev/input/event0` with `std::fs::File`. Decode the 16-byte record by hand, as Go does. Do not use a `libc` `input_event`: with musl's 64-bit `time_t` it is 24 bytes, but the kernel sends 16 bytes on this board. |
| `internal/chime` | 203 | WAV synthesis in `std`; `std::process::Command` for `aplay`. |
| `internal/wifi` | 373 | `std::process::Command` for `wpa_cli`, `hostapd`, `dnsmasq`, behind the same runner trait so tests do not touch the hardware. |
| `cmd/dashboard` | ~1830 | The render loop, minute timing, `rdate` clock sync, signals. |
| `tools/fb2png` | 79 | `png` crate. |

### Timeouts

The Rust omnidoc API has no cancellation. The dashboard used a 30 s context on a render.
Options, in order:

1. Run the render on a worker thread and wait with a timeout. If the timeout ends, skip the
   frame and log it. A stuck render still uses a core until it ends.
2. If a stuck render is seen in service, add a cancel token to omnidoc (the check points are
   between layout blocks, between pages, and in the resource loader). This was recorded as
   possible future work in omnidoc `docs/port/PORTING.md` ("Cancellation").

The supervisor in `S99zdashboard` already restarts the process when it ends.

### Order of work

1. Point `go.mod` at a Go checkout (see "Action now") so that the Go build continues to work.
2. Port `fb` + `view` + `chart` + `model` first, with a test that renders
   `internal/view/testdata/dashboard.html` to a PNG. Compare it with the Go render on the
   board (the agreement on the host was 0.47 % of pixels).
3. Port the data sources (`calendar`, `googleauth`, `weather`, `quote`, `config`), with their
   tests.
4. Port `touch`, `chime`, `wifi`, `portal`, then `cmd/dashboard`.
5. Deploy beside the Go binary (`/root/dashboard-rs`), switch `S99zdashboard`, and keep the Go
   binary for a fast rollback until the Rust one has run for some days.
6. Then measure the threads of `vello_cpu` on the 3 cores before any other speed work.

### Risks

- The Rust binary size on a 256 MB NAND with about 90 MB free: measure it early.
- `fearless_simd` has no NEON path for armv7. The figures above already include this.
- The board has no RTC and no NTP; keep the `rdate` sync.
- The open CSS gaps in `docs/omnidoc-gaps.md` are the same in Rust.
