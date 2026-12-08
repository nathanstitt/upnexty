# Luckfox Lyra Zero W

Host-side tooling for a Luckfox Lyra Zero W (Rockchip RK3506B) driving a
Waveshare 8.8" DSI touch panel. Build Rust on the Mac, run it on the board.

## Hardware

| | |
|---|---|
| SoC | RK3506B — 3× Cortex-A7 @ 1.2GHz + Cortex-M0, **armv7l (32-bit)** |
| RAM | 512MB DDR3L (~430MB free) |
| Storage | **256MB SPI NAND** (W25N02KV), ~90MB free on rootfs |
| OS | Buildroot 2024.02, Linux 6.1.99 |
| Panel | Waveshare 8.8" `8.8-DSI-TOUCH-A`, **480×1920 portrait**, OTA7290B |
| Touch | Goodix, I²C `2-005d`, `/dev/input/event0`, reports 0–479 × 0–1919 |
| Backlight | `/sys/class/backlight/waveshare_bl/brightness` (0–255) |

The Zero W has **no eMMC** — Luckfox's comparison table claims 8GB, but the
flash ID reads ASCII `SNAND` and the vendor spec says 256MB SPI NAND. Trust the
hardware.

There is **no serial console on the USB-C ports** (both are OTG/host). The
board is reachable over **adb** once Linux boots; a USB-TTL adapter on the UART
pins is only needed to debug U-Boot before Linux starts.

## Layout

```
crates/      the Rust dashboard: one crate for each former Go package
             (config, calendar, weather, quote, googleauth, model, chart,
             view, fb, touch, chime, wifi, portal) and the `dashboard` binary
scripts/     host-side helpers (see below)
build/       cross-compiled binaries (gitignored)
tools/       vendored upgrade_tool (gitignored — see Setup)
```

**The dashboard is Rust** (since 2026-12-05). The renderer is the Rust
omnidoc, which is on omnidoc PR #185 and not merged: the workspace
`Cargo.toml` takes it by path from `../omnidoc`. Pin a git tag after the
merge. The Go code was deleted from the repo on 2026-12-05 (it is in git
history before that). The Go paths named in the sections below
(`internal/…`, `cmd/dashboard/…`) have a crate of the same name under
`crates/`.

Firmware images are **not** in the repo (~130MB, vendor-supplied). Default
location `~/Downloads/Luckfox_Lyra_Flash_250717/`; override with
`LUCKFOX_IMAGE_DIR`.

**`html2fb` and `fbtouch` no longer exist.** They used to be built out of the
renderer's repo, and the doctaculous→omnidoc rename did not carry them over —
omnidoc ships only `cmd/omnidoc` and `cmd/dumpfixtures`, and no copy is on disk.
The dashboard never needed them: it rasterizes in-process through `internal/fb`
and writes `/dev/fb0` itself. `scripts/build.sh` builds `./cmd/dashboard`.

The sections below that invoke `/root/html2fb` and `/root/fbtouch` describe how
the panel and touch rotation work and are kept for that; the commands themselves
would have to be recovered from git history or rewritten to run again.

The renderer is the **omnidoc** repo; to move it, edit the `omnidoc` lines
in the root `Cargo.toml`.

**omnidoc must build for 32-bit ARM.** omnidoc CI runs a `cargo check` for
`armv7-unknown-linux-gnueabihf`; `scripts/build.sh` builds for musl. On
2026-11-30 the Go omnidoc failed on `GOARCH=arm` with a constant above 2^31
used as an `int`; in Rust the same mistake is a `usize` overflow.

## Setup

Requires Rust (see Daily loop), `adb` (Android platform-tools), and `dtc` (`brew install dtc`)
for inspecting device trees.

`upgrade_tool` is not in the repo. Download `upgrade_tool_v2.44_for_mac.zip`
from the [Luckfox image-flashing wiki](https://wiki.luckfox.com/Luckfox-Lyra/Getting-Started/Image-flashing/)
and extract to `tools/`:

```bash
ditto -x -k ~/Downloads/upgrade_tool_v2.44_for_mac.zip tools/
chmod +x tools/upgrade_tool_v2.44_for_mac/upgrade_tool
```

Use `ditto`, not `unzip` — the archive contains a Chinese-named PDF that
macOS `unzip` fails on mid-extraction.

**v2.44's arm64 slice segfaults** in `pthread_mutex_init` at startup — *on
macOS 15 and earlier*. The scripts prefer `arch -x86_64` for that reason.

**On macOS 27 there is no Rosetta**, so `arch -x86_64` fails with `Bad CPU type
in executable`. The macOS 27.2 update (around 2026-11-05) removed it from this
Mac: `/Library/Apple/usr/libexec/oah/` holds only `RosettaLinux`. The Sep 22
flashes worked because Rosetta was still installed then.

**The arm64 slice cannot flash.** An earlier note here said it "runs correctly"
on macOS 27. That was tested with `LD` only. On 2026-11-12, `UF` segfaulted in
`pthread_mutex_init` before it opened the device, and `LD` returned nothing on
two of four calls. Without Rosetta, `common.sh` sets `HAVE_ROSETTA=0`,
`board_usb_mode` asks `rkdeveloptool ld`, and `flash.sh` writes with
`rkdeveloptool` (`brew install rkdeveloptool`). See Flashing. v2.44 is the
newest macOS build Rockchip ships.

**Never run `upgrade_tool` under `sudo`, and never pipe its output.** Two
separate ways to lose a board, both hit on 2026-09-15:

- It segfaults instantly — `EXC_BAD_ACCESS at 0x8`, four frames from `start`,
  before it opens a device. **This IS the arm64 crash above**, not a separate
  bug: the 2026-09-22 crash report shows `libsystem_pthread.dylib` on top of an
  `arm64` stack, which is the `pthread_mutex_init` startup crash. An earlier
  edit here blamed `sudo` for it; that was wrong, and the confusion was that
  running under `sudo` bypassed the arch wrapper so the arm64 slice ran. Root is
  not needed either way — macOS gives the logged-in user raw USB access — so
  `scripts/common.sh` no longer adds `sudo`, but that was never the cause.
- Piping it into anything that exits early (`head`, `grep -q`, a `less` you
  quit) sends SIGPIPE mid-write. A flash killed at 3% erases the bootloader
  without writing the image. `flash.sh` now traps SIGPIPE and tees its own log;
  keep that property if you touch it.

**Both USB modes flash on this Mac.** Verified 2026-09-22 on the control board
and a fresh board; this replaces an earlier claim here that Maskrom→Loader never
completes on this hardware.

- **Loader**: hold BOOT while connecting. If the NAND boots, U-Boot's rockusb
  enumerates as `USB download gadget`, `LD` prints `Mode=Loader`, and `UF`
  writes the image. This wrote the first and third boards.
- **Maskrom**: a board whose NAND does not boot enumerates as Maskrom with no
  button held. `DB MiniLoaderAll.bin` loads usbplug, which re-enumerates as
  `USB-MSC` (serial `rockchip`) **but keeps `bcdUSB 0x0200`, so `LD` still
  prints `Mode=Maskrom`.** That label was misread on 2026-09-15 and again on
  2026-09-22 as "the loader never came up". After `DB`, the check is `TD` or
  `RCI`: when they answer, the loader is resident and `UF` works. `RD 3` from
  Loader reboots a healthy board into Maskrom without touching NAND, which is
  how this was tested.

**How a defective board looks**: the second replacement (2026-09-22) accepted
the loader with `Download boot ok`, never re-enumerated as `USB-MSC`, and
answered nothing afterwards; its NAND did not boot either. usbplug dies in DRAM
on that board. Nothing on the host changes that — return it.

**Boards on the 250717 images report the same serial**, `b57290249a9b3206`,
over adb and rockusb. It is a Luckfox constant, not a chip ID. Two such boards
on one Mac collide on adb; keep the second on wall power and WiFi only. Board
`upnext-h` on the Zero W 261020 image reports `03cdc720db2aab3b` over adb.

**A sandboxed shell reports a healthy board as a missing one.** Every tool that
reaches the board fails *silently* without raw USB or network access — none of
them say "permission denied", they all say "nothing there", which reads exactly
like dead hardware. Caught three times in one session on 2026-09-16:

| Tool | What it printed | What was true |
|---|---|---|
| `upgrade_tool LD` | `connected(0)` | board sitting in Loader mode |
| `adb devices` | empty list | `b57290249a9b3206 device`, adbd fine |
| `ping <board>` | 100% packet loss | 4.6ms replies |

That last one cost an hour of chasing a "wedged USB gadget" that did not exist:
`idProduct 0x0013` is simply what this board's composite gadget (`ffs.adb` +
`rndis.0`) advertises, and `adbd` was running the whole time.

Before concluding the board is gone, cross-check with something that does not
need the same access:

```bash
ioreg -p IOUSB -l -w 0 | grep -A12 rk3xxx     # is it even on the bus?
```

and look at the panel — a rendering dashboard settles it instantly. If the
board is on WiFi, SSH is unaffected by USB permissions and is the better path.

## Daily loop

```bash
cargo test --workspace   # on the Mac
scripts/build.sh         # build/dashboard and build/fb2png for the board
scripts/deploy.sh build/dashboard
```

Setup, once: `rustup target add armv7-unknown-linux-musleabihf` and
`brew install zig`. No Docker, no SDK, no network on the board.

The board binary is a **static musl** executable for
`armv7-unknown-linux-musleabihf`, so it does not depend on what libc Buildroot
ships. `scripts/zcc` runs `zig cc` as the C compiler and linker (`ring`, under
rustls, compiles some C); it removes the `--target` flag that rustc adds,
which zig does not accept. The release profile (root `Cargo.toml`) is
`opt-level = "s"`, LTO, stripped, `panic = "unwind"` (a panic in one frame is
caught). The binary was 11 MB on 2026-12-05. `LUCKFOX_UNSTRIPPED=1` keeps
symbols and line tables.

The `--chime`, `--once`, `--html-out`, `--frame-log` and `--config` flags
are the same as in Go, and both `-flag` and `--flag` are accepted, so the init
script is unchanged. `--bands` was removed (omnidoc in Rust has no region
render).

## Scripts

| Script | What it does |
|---|---|
| `board-info.sh` | Board state: kernel, RAM, display mode, backlight, inputs. Read-only, works in Maskrom/Loader too. |
| `build.sh` | Cross-compile the Rust dashboard and `fb2png` for armv7 into `build/`. Verifies the ELF is really static 32-bit ARM. |
| `deploy.sh` | `adb push` + `chmod +x` to `/root`. |
| `flash.sh` | Write full firmware to SPI NAND. **Erases the board.** |
| `set-dsi-panel.sh` | Set DSI panel timings in the boot partition. **Runs on the board.** |

## Flashing

Full reflash wipes bootloader, kernel, and rootfs:

```bash
# hold BOOT while plugging in USB-C OTG
scripts/flash.sh <dir>/update.img     # ~2 min
```

`adb shell reboot loader` did not work on 2026-11-12: the board came straight
back to Linux. Use the BOOT button.

`flash.sh` refuses to run unless the board is in Maskrom or Loader mode, and
checks the image is a real `RKFW` container first.

**Without Rosetta, `flash.sh` uses `rkdeveloptool`.** That tool cannot read the
`RKFW` container, so it writes `uboot.img`, `boot.img` and `rootfs.img` from the
same directory, at the offsets in `parameter.txt`. It does not write the loader
or the GPT, because `ul` and `gpt` return "The device does not support this
operation!" in Loader mode. When it writes `rootfs.img`, it detects UBI and
erases the remainder of the partition. Verified on 2026-11-12 from Loader mode.
The Maskrom path (`db` first) is untested.

**Firmware images.** The current images are on the Luckfox Drive
(`firmware/Buildroot`, link on <https://wiki.luckfox.com/Luckfox-Lyra/Download>).
Older images are in `backup/<yyyy.mm>/`. `uvx gdown <file id>` downloads them.
Use the `Zero_W_Flash` zips, not the `Lyra_Flash` zips. Only the Zero W image
has the WiFi driver built for its own kernel.

**After a Zero W 261020 flash**, in addition to the panel steps below:

- Remove `S41dhcpcd` (rename it `off.S41dhcpcd`) and
  `/etc/network/interfaces.d/wlan0`. Both start `dhcpcd` on wlan0, where it
  competes with the `udhcpc` that `S99wlan0` runs. Neither is in the 250717
  image.
- Restore `/etc/wpa_supplicant.conf` and `/etc/default/lockupprobe`
  (`TOUCH_KEEP=1`). Without that file, `S97lockupprobe` unbinds touch.
- The CA bundle and the watchdog node are already in the image.
  `set-watchdog.sh` reports "already present".
- Do not install the USB audio modules from `build/modules`. They were built
  for the base-Lyra `#3` kernel, and the image runs `#1 Aug 18 2026`. Rebuild
  them first.

**After every reflash the panel reverts to 800×1280** and shows a garbled,
sheared image. Restore it:

```bash
scripts/deploy.sh
adb shell /root/set-dsi-panel.sh
adb shell reboot
```

### Recovery

A bad `boot` partition cannot brick the board — Maskrom lives in unwritable
mask ROM. Hold BOOT while connecting the OTG port and reflash. That gives
Loader if U-Boot still boots and Maskrom if it does not; `flash.sh` accepts
both (see Setup for how to read the Maskrom label after `DB`).

## The DSI panel fix

**The board ships configured for an 800×1280 panel.** Feeding that to a
480×1920 panel produces a recognizable-but-sheared image with diagonal lines —
the row stride is wrong, so each line wraps.

Luckfox's device tree already contains timings for ~18 Waveshare panels
including `ws-8inch8`, and `luckfox-config` is *supposed* to select one. It
doesn't work: in `luckfox_load_cfg`, `/usr/bin/luckfox-config` reads `DSI_SIZE`
into the variable `dsi_type` — a copy/paste of the `DSI_TYPE` line above it — so
`$dsi_size` is always empty, the `[ -n "$dsi_size" ]` guard fails, and
`luckfox_dsi_app` never runs. Setting `DSI_TYPE`/`DSI_SIZE` in
`/etc/luckfox.cfg` therefore has no effect. Worth reporting upstream.

`set-dsi-panel.sh` performs the writes that function would have made:

```bash
adb shell /root/set-dsi-panel.sh --show     # what's in flash now
adb shell /root/set-dsi-panel.sh            # apply 8.8" (480×1920)
adb shell /root/set-dsi-panel.sh default    # revert to stock 800×1280
adb shell reboot                            # required — DSI is set at boot
```

It's idempotent (no write when flash already matches), reads offsets from the
FIT header rather than hardcoding them, and re-reads flash afterwards to verify.

It **must recompute the SHA-1 and size** in the resource entry — U-Boot checks
them. Patching `boot.img` on the host without doing so produces an image that
won't boot. The `boot` FIT is also RSA-signed with a `dev` key; the in-place
`fdtput` path sidesteps that entirely, which is why it's the approach used.

To add a panel, copy values from the matching `dsi_size` branch of
`luckfox_dsi_app` in `/usr/bin/luckfox-config`. Only `8_8` and `default` are
verified on this hardware; the `7_0` entry is transcribed but untested.

## Display and touch

`/dev/fb0` is **480×1920, XR24** (`XRGB8888` little-endian → bytes `B,G,R,X`).
Stride is 1920 = width×4, no row padding. (An earlier note said 3200, which is
not width×4; the dashboard writes 1920-byte rows and the panel is correct.)

The panel is physically portrait. For a landscape UI, rotate:

```bash
/root/html2fb -rotate 270 page.html      # renders 1920×480 landscape
/root/fbtouch -rotate 270                # touch in matching coordinates
```

At 90/270 `html2fb` rasterizes the document to the *swapped* extent, so text is
rendered at landscape resolution rather than scaled up from portrait.

Touch reports in panel-native portrait, already aligned with the framebuffer —
no calibration needed. `-rotate` just undoes the display rotation. **Use the
same angle for both tools**; `fbtouch`'s mapping is the exact inverse of
`html2fb`'s blit, covered by round-trip tests in the omnidoc repo.

Writes to `/dev/fb0` are not vsynced. Fine for static pages; animation would
want double-buffering via `FBIOPAN_DISPLAY` or the DRM path (`card0` exists).

**The kernel console shares `/dev/fb0` and draws over us.** `fbcon` is bound to
the framebuffer, so its caret — a 2x8px grey block near the top-left, blinking
about once a second — paints on top of every frame. It is not in the rendered
HTML; rasterizing the same document on the host shows nothing there, which makes
it easy to hunt for a phantom CSS bug.

`echo 0 > /sys/class/graphics/fbcon/cursor_blink` only freezes the caret
visible. The console has to be unbound:

```bash
for vt in /sys/class/vtconsole/vtcon*; do
  grep -qi "frame buffer" "$vt/name" && echo 0 > "$vt/bind"
done
```

`S99zdashboard` does this on start and rebinds on stop — without the rebind a
stopped dashboard leaves a frozen frame and no way to see kernel messages on the
panel. Pick the vtcon whose `name` says "frame buffer"; the numbering is not
guaranteed.

`KEEP_FBCON=1` in `/etc/default/dashboard` keeps the console bound, so a kernel
oops shows on the panel. The cost is the caret: a small dark block at the left
edge, beside the weather icon. Board `upnext-h` had this set until 2026-11-12.
If the caret is on the panel, look for that file first.

**Boot shows console text, not an image.** The command line has `console=tty1`,
and the kernel logs `route-dsi: failed to get logo,offset`: U-Boot gives it no
logo. Two methods were examined on 2026-11-12 and neither was tried. An early
init script can unbind the console and write a raw 480×1920 image to
`/dev/fb0`; to remove the first ~2 s of kernel text also, remove `console=tty1`
from the boot arguments with the in-place `fdtput` method. The Rockchip
`logo.bmp` path needs U-Boot to start this DSI panel, which it does not do now.

Vendor display test, if you suspect the pipeline:

```bash
adb shell modetest -M rockchip -s 74@71:480x1920
```

## WiFi

**The stock `Luckfox_Lyra_Flash_*` image has no WiFi driver.** It is built for
the base Lyra, which has no radio. The Zero W's **AIC8800DC** (USB `a69c:88dc`)
is present and enumerated either way — its Bluetooth half binds `btusb` and
works — but USB interface 1.2, the WiFi function, is left unclaimed. The kernel
side is all there (`cfg80211`, `mac80211`, `S35wifibt-poweron.sh`,
`rfkill_wlan_init` at boot); only the chip driver is absent.

The fix is to take the driver from the **Zero W** image, which ships it. Both
images use the same kernel, so the modules load as-is:

```bash
scripts/setup-wifi.sh                  # extract from the Zero W image + install
adb shell '/usr/bin/wifi-connect.sh <SSID> <PASSWORD>'
# make it survive reboot -- wifi-connect.sh only writes /tmp, which is tmpfs:
adb shell 'sed "s/SSID/<SSID>/; s/PASSWORD/<PASSWORD>/" /etc/wpa_supplicant.conf > /tmp/w && cp /tmp/w /etc/wpa_supplicant.conf'
adb reboot
```

`setup-wifi.sh` needs `Luckfox_Lyra_Zero_W_Flash_<date>.zip` unzipped in
`~/Downloads` (override with `LUCKFOX_ZERO_W_DIR`). Get it from the wiki's
Google Drive under **Firmware → Buildroot** — note the `_W_` and `Flash`
(SPI NAND, not MicroSD; this board has no card slot). It installs:

| | |
|---|---|
| `aic8800_fdrv`, `aic_load_fw`, `aic_btusb` | into `/lib/modules/6.1.99/kernel/drivers/net/wireless/` |
| `modules.dep` entries | written by hand — **there is no `depmod`** on this image |
| `/lib/firmware/aic8800DC/` | 20 blobs; `/lib/firmware` does not otherwise exist |
| `wifi-connect.sh` + WPA2 template | ours ships an open-network stub |
| **CA certificates** | `/etc/ssl/certs/` is empty in *both* images |
| `board/etc/init.d/S99wlan0` | associate, DHCP, then set the clock |

`S03modules_init.sh` modprobes every `.ko` under `/lib/modules/$(uname -r)/kernel/`
at boot, so the driver auto-loads once it is installed there and listed in
`modules.dep`.

**The CA bundle is easy to miss.** Without it WiFi associates and pings fine,
but every HTTPS request fails with `x509: certificate signed by unknown
authority` — so the dashboard connects and still shows STALE.

**The clock** has no RTC and boots at 1970. There is no `ntpd`/`ntpdate`/
`chrony`, but `rdate` is present; `S99wlan0` uses it once an address exists.
The dashboard runs `rdate -s` again each hour (`cmd/dashboard/timesync.go`),
because the clock drifts: board 1 was 1m54s slow after 30 days of uptime
(2026-11-12), which showed as a late clock and a late chime. `rdate` is good
to about one second.
The system stays on UTC — the dashboard converts via its configured timezone.

Verified from a cold boot: modules auto-load, `wlan0` associates, DHCP lease,
clock set, dashboard fetches live weather. ~2.0–2.5s per frame with the fetch.

**No network means the board becomes one.** If `S99wlan0` cannot associate — no
credentials, wrong password, router down — it raises an open AP named
`upnext-<4 hex of the MAC>` at `192.168.4.1` and serves the portal there.
`dnsmasq` answers every DNS query with that address, which is what makes a phone
offer its "sign in to network" sheet; there is no `iptables` on this image, so
that wildcard is the entire redirect.

The portal is on `:80` in both modes — the port a phone's captive-portal probe
actually hits. It answers the probe endpoints (`/hotspot-detect.html`,
`/generate_204`, `/connecttest.txt`, …) with the settings page itself, which is
what raises the "sign in to network" sheet; the DNS wildcard only points the
name at the board, it cannot answer a request. Serving the page in place rather
than redirecting is deliberate: a redirect to another port made the iOS sheet
render the destination's response as a bare error, which reads as a blank page.
Auth is a **session cookie**, not Basic auth: a captive-portal sheet does not
render a `WWW-Authenticate` challenge — it displays the 401 body instead, which
reads as a blank page with nothing to type into. `POST /login` sets the cookie;
the session is an HMAC over the stored password hash, so changing the password
invalidates every existing session for free, and the secret is minted per
process so sessions do not survive a restart. A POST that carries
`device_password` inline authenticates and performs the action in one step,
which is what makes submitting the settings form from a fresh sheet work.
The admin password defaults to the last
6 hex of the WiFi MAC and is shown on the panel whenever the board is **not
associated** — which covers a fresh board, but also a wrong password, a router
that went away, and a move out of range. Gating on saved credentials instead
would hide the hint in exactly the case a user needs it.

Verified end to end on hardware (2026-08-27), including the AP path:

| | |
|---|---|
| AP raised | `upnext-1bfd` at `192.168.4.1`, hostapd + dnsmasq up |
| Panel showed | `SET ME UP / Join Wi-Fi upnext-1bfd / Password 4c1bfd` |
| Settings changes | apply live — **same PID**, no restart, no dropped frame |
| After reboot | brightness and clock format persisted and re-applied |

The SSID on the panel is the SSID hostapd actually broadcasts: `S99wlan0` and
`internal/wifi`'s `APName` derive it identically from the MAC. If you change one,
change the other — nothing fails a test when they drift.

**`S99wlan0 restart` while in AP mode is safe.** `stop()` tears down hostapd,
dnsmasq, and the `192.168.4.1/24` address before downing the link, so `start()`
does not try to associate against an interface AP mode still owns. Getting this
wrong is how the board gets stranded.

## Dashboard

The `dashboard` service renders the UpNext display: it fetches iCal calendars
and Open-Meteo weather, generates HTML+SVG, rasterizes with omnidoc, and
writes `/dev/fb0`. It also serves the configuration portal on `:80`
on threads in the same process — a settings save swaps the config pointer
under the `Store` mutex and the next tick picks it up, so there is no IPC, no
second binary, and nothing to restart.

```bash
scripts/build.sh
scripts/deploy.sh                                 # binaries + board/etc/init.d/
adb push config.sample.json /root/config.json     # then edit in the iCal URLs
adb shell /root/dashboard --once                  # single frame
adb shell /etc/init.d/S99zdashboard restart       # run it as a service
```

`scripts/deploy.sh` with no arguments also installs everything under
`board/etc/init.d/`; passing explicit files skips that, so an iteration loop
does not restart services. `S99zdashboard` sorts after `S99wlan0` (rcS runs
these sequentially, and wlan0 blocks up to ~45s on DHCP) so the first frame has
live data. It has `start|stop|restart|status` and truncates its log at boot —
`/root` is UBI with ~50MB free and this runs every minute forever.

**The bare `deploy.sh` reinstalls `S99wlan0` too.** That makes it a wlan0-touching
operation, subject to the stranding gotcha below — a bare deploy followed by a
service restart took out adb and WiFi together and needed a power cycle. When
only the dashboard changed, name the files (`deploy.sh build/dashboard`), and
deploy an init-script change on its own rather than alongside anything that
restarts networking.

**Deploying the binary does not update a running service.** `deploy.sh` replaces
the file; the already-running process keeps executing the old image. `--once`
picks up the new binary immediately, so a one-shot render can look correct while
the panel still shows the old frame. Restart the service, then verify against
`/dev/fb0` rather than a `--once` capture.

**A frame takes ~4.7s on the board** (measured 2026-11-12 on `upnext-h`,
omnidoc `9f5ca8f`, Go 1.27.1: layout ~0.57s, raster ~3.9s, pack ~0.22s, write
~7ms). The ~10.3s figure below is from 2026-08-31 and is no longer correct for
this board. Set `export DASHBOARD_FRAME_LOG=1` in `/etc/default/dashboard` to
log each frame's timing; without it, only a scheduled frame that is more than
1s late is logged.

**The minute's frame is drawn before the minute.** The loop starts each frame
a head start before the boundary (the last frame's duration + 1.5s), draws it
as that minute, and holds the buffer until the boundary (`nextFrame` in
`cmd/dashboard/loop.go`). Measured: the write returns 7–9ms after `:00`. Before
2026-11-12 the frame was started on the boundary, so the clock changed a full
render late, and a render that a fetch started near `:55` made the loop skip
the next boundary. A frame from a tap, a save or a fetch is drawn for the
present moment and written immediately.

**A Rust frame takes ~1.8–2.1 s on the board** (`upnext` board, 2026-12-05,
`--once --frame-log`: layout ~0.5 s, raster ~1.3–1.5 s, pack ~55 ms, write
~10 ms). The service had `VmHWM` 36 MB after its first frames. Go's band
rendering (`-bands`) is gone; for more than one core, measure the threads of
`vello_cpu` first.

**The board build uses mimalloc, not musl's allocator.** With musl's
allocator, RSS grew ~375 KB a frame (~22 MB an hour) until the OOM killer
ended the dashboard after ~17 h, on 2026-12-06 and again on 12-07. The second
kill also left `wlan0` with an address but no traffic (ARP incomplete on the
router) until a power cycle. The raster frees what it allocates (macOS
`leaks`: 0 bytes), but musl did not reuse the memory; the same render loop
with mimalloc stays flat at ~30 MB. Check `rss=` in `/root/health.log` after
a day of running: it must stay flat.

**Time zones come from the binary, not the board.** The Buildroot image has
`zoneinfo/America -> posix/America`; jiff skips `posix` and does not follow
the symlink, so the system database did not find `America/Chicago` and the
panel showed UTC. `upnext_config::time_zone` uses jiff's bundled database.
Use it, not `TimeZone::get`.

**Rollback to Go.** Board `upnext` keeps the last Go binary at
`/root/dashboard.go`. To run it, put `DAEMON=/root/dashboard.go` in
`/etc/default/dashboard` (`S99zdashboard` reads it before it chooses the
binary) and restart. A new Go build needs a commit before 2026-12-05 and a Go
omnidoc checkout.

**A Go binary must not use the Green Tea collector** (for a rollback
build). A Go 1.27.1 build with it died twice in 40 minutes on `upnext-h` with
heap faults in `mheap` (`docs/lockups.md` section 16). Build Go with
`GOEXPERIMENT=nogreenteagc`; `go version <file>` must say `X:nogreenteagc`.

**`S99zdashboard restart` was followed by a hang three times on 2026-11-12.**
Six restarts in 45 minutes on `upnext-h`; three were followed within seconds
to minutes by a hang and a watchdog reset. The third left a trace in
`/sys/fs/pstore/console-ramoops-0`: `Bad mode in interrupt handler detected`,
`Internal error: Oops - BUG`, in `swapper/0` at `__irq_invalid`, 17s after the
console lines that `stop` and `start` cause (`switching to colour frame buffer
device`, then `dummy device`). All three were with a Green Tea binary. Not
investigated further. To put a new binary in service without the console
rebind, swap the file and `kill` the dashboard; the supervisor starts the new
one in 5–10s and files the old log under `/root/crashes`.

An older measurement: **~10.3s** (2026-08-31, three consecutive
`--once` runs: 10.1 / 10.3 / 10.4s, including the calendar and weather fetches).
The same document rasterizes in 172ms on an M4 Pro, so this is the renderer on a
1.2GHz Cortex-A7, not the network.

An earlier note here claimed **~1.05–1.18s per frame**. That figure is stale —
it predates the portal, the font embedding, and the current design, and it was
never re-measured. Do not plan against it.

Once a minute this is invisible. It stops being invisible the moment anything is
interactive: a tap re-renders, so the detail sheet takes ~10s to appear and ~10s
to dismiss. That is the dominant open problem with touch (see docs/TODO.md).

Those figures predate the portal. With it running in the same process, idle RSS
measured 33–38MB across two observations on 2026-08-27 (354MB free), so the
portal costs nothing meaningful at rest.

**A frame peaks far higher than idle RSS suggests.** Measured 2026-09-14:
`VmHWM` reached **91MB** during the first render after boot, against a 38–53MB
`VmRSS` between frames. The memory is returned afterwards — RSS falls back and
HWM stays flat across later frames — so this is a per-render spike, not a leak.
It is ~2.5× the idle figure above, which is the number to plan against on a
477MB board. Read `VmHWM`, not `VmRSS`: RSS between ticks says nothing about
what a render costs.

## Watchdog

Two layers, built 2026-09-24. Applied to board 3 (stock Zero W image) on
2026-09-28 once the toolchain soak had its answer; board 1 still runs
without either.

**Hardware.** The RK3506 has two Synopsys watchdogs and the kernel has
`dw_wdt` compiled in, but the 250717 device trees carry no node for either,
so there is no `/dev/watchdog`. The Zero W 261020 image has the nodes already
(`/dev/watchdog0` and `/dev/watchdog1`). `set-watchdog.sh` (deployed to `/root`) adds
WDT0 at `0xff260000` to the boot partition's device tree by the same in-place
`fdtput` path as `set-dsi-panel.sh`, with the resource entry's SHA-1 and size
recomputed. The dtb sits directly in front of `logo.bmp` with only a few
hundred bytes of slack; the node costs 168 and the script refuses to overrun
the next file. `remove` takes it back out. Dry-run against a copy of
`boot.img` on the host with `WDT_MEDIA=copy.img`.

`S20watchdog` feeds it with BusyBox's `watchdog` applet: a ping every 5s, a
reset after 60s without one (hardware maximum ~89s). Stopping the service
disarms the timer via the magic close. On a board without the node it prints
a hint and exits 0, so it is safe to install first.

Verified on board 3, 2026-09-28: `kill -9` on the feeder (no magic close)
brought the board back with a fresh uptime 60s later and an `UNCLEAN
SHUTDOWN` marker in the health log. The reset path works end to end.

What this changes: a lockup now ends in a reset after a minute instead of a
power cycle, and the health log's `UNCLEAN SHUTDOWN` marker still records it.
A kernel panic is reset too, whatever `panic=` says, once the feeder stops. If
a lockup ever does **not** reset, that is evidence in itself: the watchdog is
its own counter, so a clock-tree or power-domain collapse is the remaining
explanation.

To apply, per board:

```bash
scripts/deploy.sh                      # installs set-watchdog.sh + S20watchdog
adb shell /root/set-watchdog.sh        # or over SSH
adb shell reboot
adb shell /etc/init.d/S20watchdog status
```

**Process.** `S99zdashboard` runs the dashboard under a supervisor loop. An
exit is restarted after 5s; while runs keep dying inside their first minute
the delay doubles to a 300s ceiling, so a binary that faults at startup does
not spin. Each exit's log is saved to `/root/crashes/dashboard-<time>.log`
(the newest 20 are kept) and one line goes to `/root/supervisor.log`. `stop`
sets a flag first so the supervisor does not treat it as a crash. Verified on
board 3 with a fake daemon in `/tmp` before the real service was touched.

## USB audio

The images ship no USB audio driver: a speaker on the host port enumerates
and sits with no driver bound, and `/proc/asound/cards` says "no soundcards".
ALSA core and PCM are built into the kernel; the missing pieces are four
modules, built 2026-09-25 from Rockchip's BSP 6.1.99 (branch `rk-6.1-rkr5` of
`armbian/linux-rockchip`, the kernel Luckfox's `#3 Nov 24 2025` build comes
from) with the RK3506 defconfig:

```bash
scripts/build-usb-audio.sh                    # Docker; ~1 min after the first run
scripts/setup-usb-audio.sh root@192.168.1.86  # install, load, play /root/bloop.wav
```

`build/modules/` gets `snd-hwdep`, `snd-rawmidi`, `snd-usbmidi-lib` and
`snd-usb-audio`. The kernel has no `CONFIG_MODVERSIONS`, so vermagic
(`6.1.99 SMP preempt mod_unload ARMv7 thumb2 p2v8`) is the whole compatibility
check; the build script verifies it before copying anything out. Two things
the defconfig gets wrong for this kernel, both handled in the script: it turns
on the stack protector (the board's kernel exports no `__stack_chk_guard`, so
the module fails on that one symbol) and `LOCALVERSION_AUTO`.

`modpost` warns about every symbol imported from the kernel because there is
no `vmlinux` in a modules-only build; those resolve at load. The installer
checks the list against `/proc/kallsyms` but only as a note: without
`CONFIG_KALLSYMS_ALL` the kernel hides data symbols, so `jiffies` and
`param_ops_int` look absent while being exported. `modprobe` is the check that
counts.

The kernel worktree lives at `~/code/vendor/linux-6.1.99-rkr5` (override with
`LUCKFOX_KERNEL_SRC`); the Docker image is `luckfox-kbuild:6.1` with the
object tree in a named volume, so a rebuild is incremental.

Verified on board 1 with a Jieli USB speaker (`4c4a:4155`): card 0
`USB-Audio`, `aplay -D default /root/bloop.wav` plays. `S03modules_init.sh`
loads the modules at boot once they are in `modules.dep`, as with WiFi.

The speaker defaults to 99% (-1.3dB), which is loud. `board/etc/init.d/
S30usbaudio` sets `PCM` to `-22dB` (chosen by ear)
once the card appears, waiting in the background for USB enumeration so the
boot is not held. `VOLUME` in `/etc/default/usbaudio` overrides it. Installed
on board 1 by hand on 2026-09-25 and verified by resetting the level to 99%
and running `start`; the reboot path is untested until the soak ends.

**Meeting chime.** `internal/chime` synthesizes a short C5-E5-G5 bell
arpeggio (1.4s, 22.05kHz mono, ~60KB, written to `/tmp` on first use) and
plays it through `aplay` when a timed, unmuted event's start minute arrives.
`chimeLoop` in `cmd/dashboard` sleeps until the next start and is independent
of the render loop, so a chime is not delayed by a frame. (Not yet heard on
hardware after this change of 2026-11-12.) `chime.Notifier` rings each start
once, has a 90s grace, and ignores events already under way at
boot. Without a sound card `Play` returns `ErrNoCard` before doing anything,
so a speakerless board is silent and logs nothing. `"sound": {"chime": false}`
in `config.json` turns it off. Hear it on a board without touching the
running service:

```bash
/root/dashboard.chime --chime      # any build with the feature; exits after playing
```

Built 2026-09-25 as `build/dashboard-chime` (1.26.3, `nogreenteagc`, so it
can replace board 1's soak binary without changing the collector under test)
and played on board 1, where it has been the running service since
2026-09-25T16:17Z. Board 3 stays on its chime-less 1.25 soak binary.

## Health logging

`/root/health.sh` (started by `board/etc/init.d/S98health`) samples uptime,
`MemAvailable`, the dashboard's RSS/HWM/threads/fds, its cumulative CPU, and
`wlan0` state every 30s to **`/root/health.log`**.

It also samples the kernel side, added 2026-09-16 because every captured lockup
until then ended on a "completely healthy" line — the sampler watched userspace
only, and the failure is below it:

| field | what it is | why |
|---|---|---|
| `wdrv=` | is `aic8800_fdrv` in `/proc/modules` | `wlan0=-` cannot distinguish a downed link from an unloaded driver, and that was exactly the question the 2026-09-15 soak turned on |
| `slab=` | `nr_slab_*` pages from `vmstat` | kernel memory leak; `/proc/slabinfo` does not exist on this kernel (`CONFIG_SLUB_DEBUG` off). The WiFi driver is worth ~5,000 pages, so this doubles as a module-presence check |
| `hi=` | largest free block in `buddyinfo` | fragmentation collapse fails high-order allocations while `MemAvailable` still looks fine — the shape of a healthy-looking board that cannot fork |
| `sk=`/`tcpm=` | sockets, TCP pages | socket-buffer leak |
| `irq=` | `dwc2,i2c` totals | the two suspect drivers |
| `ctxt=`/`forks=` | since boot | the signature is "userspace cannot fork while the kernel still services USB"; if that lasts one sample these freeze while `irq` climbs |

`/root` because it is UBI and persists; `/tmp`, `/var/log` and `/run` are tmpfs
and are erased by the reboot that follows a hang — which is exactly why the
2026-09-14 lockup (panel frozen at 12:17, no ping, no SSH, no adb, recovered
only by a power cycle) left nothing to examine.

Two signals it exists to capture:

- **`cpu=` stops climbing while `pid=` stays the same.** A render burns ~800
  jiffies (~8s) a frame, so a flat total across several minutes means the
  process is alive but no longer rendering. `/proc/pid/io` does not exist on
  this kernel, and `/dev/fb0`'s mtime is the device node's rather than the last
  write, so neither of those works as a render heartbeat — CPU time is what is
  left.
- **`!!! UNCLEAN SHUTDOWN`** at the top of a boot's samples. `S98health`
  writes `running` to `/root/health.state` on start and `stopped` on a clean
  stop, so finding `running` at boot means the previous run was cut off.
  `/root/health.lastseen` carries the last live timestamp. Verified with a
  sysrq hard reset (`echo b > /proc/sysrq-trigger`), which reproduces a lockup
  closely enough to test the detector, and confirmed silent on a clean stop.

Timestamps before `S99wlan0` runs `rdate` are tagged `(preclock)` — the board
has no RTC and boots at 1970. Order by `up=` instead.

### The lockups

**See `docs/lockups.md`.** Eight freezes across 2026-09-14/15, six hypotheses
proposed and all six refuted by testing. That document records the signature,
what the health log showed, each theory and how it died, and what to try next.

The short version: the board stops dead with every metric healthy — WiFi first,
the USB gadget still answering `adb get-state` while userspace cannot fork —
after anywhere from 5 minutes to 2 hours. It is not resource exhaustion, not
the calendar feed size, not the RAM (memtester: 16 tests, 0 failures), and not
large-allocation churn. What is left is the kernel or the out-of-tree vendor
drivers, which needs a UART console to see.

Do not re-derive this from scratch; several of the refuted theories are
individually convincing.


**A transfer can corrupt the binary silently.** On 2026-09-15 a dashboard
arrived at exactly the right size with a different checksum:

```
board:  03de1a99d0715f563df3da850ef76cb8
local:  09db2ace36f3de8daa0411353ec49fe2
```

The flipped bytes landed in the Go runtime's startup path, so it died in
`runtime.osinit` before `main` -- `fatal error: index out of range`, `panic
before malloc heap initialized`. Nothing wrote to `/dev/fb0`, the console was
never unbound, and the panel showed boot logs. It looked exactly like a board
that had failed to boot; adb, WiFi and the kernel were all fine.

`scripts/deploy.sh` now md5s every file after pushing it and refuses a
mismatch. **Check the checksum after any hand-rolled deploy too** -- a failed
transfer is loud, a corrupted one is not, and the symptom points at the kernel
rather than at the copy.

This also casts doubt on some of the "lockups" below: several happened
immediately after a deploy, and a binary crashing at startup presents much like
a hang from the outside.

**Deploy over SSH, not `adb push`.** A push that dies mid-transfer takes the
binary with it, and adb is implicated in both freezes. Stage and swap so an
interrupted copy cannot leave the board with no binary:

```bash
scp build/dashboard root@<board>:/root/dashboard.new
ssh root@<board> 'mv /root/dashboard.new /root/dashboard && chmod +x /root/dashboard'
```

The next step for this, if it recurs, is a USB-TTL adapter on the UART pins:
the kernel's dying words are the one thing no userspace sampler can capture.

## Touch

**The I²C bus runs a permanent ~300 interrupt/sec storm**, with nobody touching
the glass. Measured 2026-09-14: `ff060000.i2c` (IRQ 44) accumulated 316,701
interrupts in 1055s of uptime — 300/s average since boot, steady rather than
escalating. A `kworker` sits in D state in `goodix_process_events`, which is
what holds load average near 0.9 on a board that is otherwise 93% idle.

Read that load figure correctly: it is D-state I/O wait, not CPU work, so it
does not mean something is spinning on the processor.

**The I²C storm is not the biggest one.** The USB *host* controller
(`ff780000.usb`, IRQ 54) runs at **~8,000 interrupts/sec** — 27× the I²C rate,
permanently, on CPU1. That is the USB 2.0 microframe rate: `GINTMSK` has the SOF
bit set, so the controller wakes the CPU every 125µs with nothing to do. It is
not traffic (a `ping -f` flood adds ~9/s to it) and not the adb gadget (that is
IRQ 53, which is idle at ~59 interrupts total). See `docs/lockups.md`.

When reading `/proc/interrupts` here, note IRQ 54 is **shared** between
`ff780000.usb` and `dwc2_hsotg:usb1`, and only `ff740000.usb` on IRQ 53 is the
gadget. Attributing IRQ 54's count to adb is the easy mistake.

The device tree also declares two I²C devices this hardware does not have, and
both fail to probe at boot:

```
Goodix-TS 2-0014: Error reading 1 bytes from 0x8140: -6
Goodix-TS 2-0014: I2C communication failure: -6
edt_ft5x06 2-0038: touchscreen probe failed
```

`2-0014` and `2-0038` end up with no driver bound; the real digitizer is
`2-005d` (ID 9271) and the backlight is `2-0045`. The storm comes from the
*working* driver at `2-005d`, not from the failed probes.

Whether this is related to the lockups is **unresolved** — the rate is constant
from boot and does not climb toward a freeze, so it does not on its own explain
a hang at a variable 5–12 minutes. It is documented here because it is real,
costs power and wakeups continuously, and was found while chasing the hangs.

The panel's Goodix digitizer is on `/dev/input/event0`, reporting **portrait**
coordinates (0–479 x, 0–1919 y) whatever the framebuffer rotation is.
`internal/touch` decodes `ABS_X`/`ABS_Y` plus `BTN_TOUCH` and rotates into
landscape panel space; a tap is emitted on **release**, so a press-and-drag off
a control does not fire it.

`struct input_event` is **16 bytes** here — a 32-bit kernel. Decoding with the
64-bit layout yields plausible garbage rather than an error, so the size is
pinned by a test.

Tapping an event card opens a detail sheet with a **Hide from panel** action.
Hidden events are stored in `config.json` under `muted`, keyed by iCal UID +
occurrence start (a series shares one UID, so the start is what makes a single
occurrence targetable), and are dropped in `model.Build` before the timed and
all-day split — so a mute removes the event from the card row, the ribbon, and
the NOW/NEXT headline together. Unhide them from the settings page.

**A cancelled event shows with a red slash, but only if you accepted it.**
Google returns cancelled occurrences only with `showDeleted=true`, which the
fetch sends. A cancelled event with any other RSVP is dropped at fetch time,
as is a declined one; iCal applies the same rule to `STATUS:CANCELLED`
(`calendar.KeepCancelled`). A kept one is a card at its start time and
nothing else: it is left out of clusters, free-time chips, the NOW anchor,
the NOW/NEXT headline, the weather window and the chime (`Event.Active`).
A cancelled all-day event is not shown. Before 2026-11-30 cancelled Google
events were dropped completely, which made a cancelled 1:1 look like a missing
event.

Taps and the minute loop both render, serialized by `renderMu`. The dialog
pointer has its **own** mutex: sharing one deadlocked the process on the first
tap and froze the panel, which is now covered by a test.

**Taps cannot be injected on this board — test with a finger.** There is no
`/dev/uinput` in this kernel, and writing `input_event` records to
`/dev/input/event0` is not event injection: the write *succeeds* (rc=0) and the
kernel discards it, because writes to an evdev node are for force-feedback, not
input. A synthetic-tap tool was built, deployed, and confirmed useless this way
— its success return is a false signal, which is why this note exists.

What can be verified without touching the glass: the decoder, the rotation, the
hit-testing, the mute round-trip, and the dialog's rendering, all of which have
tests. What cannot: that a real finger produces the events the decoder expects.

Panel↔device coordinates, for reading a tap by hand:
`deviceX = 479 - panelY`, `deviceY = panelX`.

**Go owns every x position in the agenda row.** `model.BuildAgenda` gives each
entry `XPx` and `WidthPx`; the template prints them as inline `left` and
`width` through `CardRow.ScreenX`, and the entries are `position: absolute`.
The NOW bar, the elapsed shade (`Card.ElapsedPx`), the tap rects and the
weather window all come from those values. `#agenda-row` must have no flex,
gap, padding or transform, and no entry may take its width from its content.

The row was a flex row until 2026-11-12. A day heading took the width of its
text while the model assumed 45px, so with two headings in front of a meeting
the bar was 294px left of the moment it stood for, and the tap rects were off
by the same amount. The model tests could not fail on it: they rebuilt the row
from the model's own constants. `internal/view/nowbar_test.go` reads the
raster instead, and `TestStylesheetMatchesModelGeometry` fails if the
stylesheet takes horizontal layout back.

Day headings have stated widths (`DaySep*WidthPx`), and a dated heading is set
on two lines. In a meeting wider than the panel the row scrolls to keep the bar
in view; the bar is not clamped. `vm.Now` is in the panel's zone, which is what
makes the weather axis read local hours.

**`WithPageSize(1920, 480)` is required.** omnidoc defaults to a 1280px
layout viewport, and its fit-within sizing preserves aspect ratio — so without
it the page renders 1280×480 and is pillarboxed with white.

Verify what the panel actually shows:

```bash
adb shell cat /dev/fb0 > /tmp/fb.raw
cargo run --release -p upnext-fb --bin fb2png -- /tmp/fb.raw /tmp/panel.png 480 1920 unrotate
```

**The design renders in full as of omnidoc `15ea0c4`** (verified
2026-08-29). Two rounds of engine gaps hit this project and both are now closed
upstream, so `style.css` is ordinary CSS again — `line-height`, `color-mix()`,
`-webkit-line-clamp`, `text-overflow`, layered `background` lists, `z-index`,
`top`+`bottom` sizing, `transform`, and CSS cascading into inline `<svg>` all
work. Roughly 200 lines of workaround came back out, including a Go module that
measured glyph advances from the embedded TTFs to truncate titles.

**Engine gaps are listed in `docs/omnidoc-gaps.md`**, some with runnable cases
in `docs/engine-probes/`. Read it before you debug a layout. The ones that
catch new work most often:

- **`opacity` has no effect** (gap 22). The `opacity` on `.past` and `.ghost`
  cards has never shown on the panel. Dim with colour.
- **An absolute child of a flex box is offset from the content box** (23), not
  the padding box. Put an overlay outside the flex box. The cancelled slash
  is a separate `#agenda-row` entry for this reason.
- **Percentages inside an inline `<svg>` draw nothing** (24). Use pixel
  `width`/`height` and pixel coordinates.
- A shrink-to-fit box in a vertical `writing-mode` is sized on the horizontal
  axis (14b). State a `width`; `#now-bar-label` does, and says so.
- `sysfont` matches a registry rather than the disk (3). That is why fonts
  ship via `@font-face` and `view.FontLoader` instead of being installed on
  the board.

`writing-mode` itself works as of `8f7a2f9`/`4543fa3`, so the NOW label is the
string `NOW` with `writing-mode: vertical-rl; text-orientation: upright` rather
than one `<span>` per letter. The flex-margin and shrink-wrap gaps this file
used to list are closed; `padding`-for-margin and `inline-block`-for-sizing are
no longer needed anywhere.

Re-run the probes before trusting either file if the engine moves again. Several
entries were mis-stated on a first reading and only a runnable case with a
working control settled them.

**`docs/TODO.md` is the running list** of what is left before the display is
finished — unfinished verification and deferred findings, ranked. The
visual-fidelity port is closed out there (27 of 28 items); what remains is
mostly portal behaviour and latent issues. Start there rather than re-deriving
it.

A browser preview cannot find these (browsers implement them all); only
rasterizing through omnidoc can. And some bugs only appear on the panel —
the forecast row's clipped bottom line was invisible in both the golden HTML
and the host-side raster, because nothing clips at the document level.

## Gotchas

- **Anything that touches `wlan0` can strand the board.** adb rides the USB
  gadget stack and the board's other route is WiFi, so an experiment that
  disrupts the interface can take out both at once. Running `hostapd` directly
  against `wlan0` did exactly that and needed a physical power cycle. Make such
  experiments self-restoring — background them with an unconditional restore:

  ```bash
  adb shell 'nohup sh -c "hostapd /tmp/ap.conf & sleep 20; killall hostapd; /etc/init.d/S99wlan0 restart" >/tmp/probe.log 2>&1 &'
  ```

  Recovery, in order: `adb kill-server && adb start-server` (the gadget often
  re-enumerates as `rk3xxx` while the adb function is wedged — this clears it),
  then SSH to the WiFi address, then a power cycle.

- **`/tmp`, `/var/log`, `/run` are tmpfs** — they vanish on reboot. `/root` is
  persistent (UBI on NAND).
- **Rootfs has ~90MB free.** The dashboard is 11MB; put large data on a microSD
  card rather than NAND.
- **`upgrade_tool RSM`** (read secure mode) is not implemented on this loader —
  it reports "did not support this operation" regardless of mode.
- **Board clock resets to 1970** each boot; there's no RTC battery.
- Flash reads only work once a loader is resident: from **Loader** mode, or
  from Maskrom after `DB`. Bare Maskrom has nothing to talk to the NAND. `LD`
  says `Maskrom` in both of the latter cases; `RID` tells them apart.
