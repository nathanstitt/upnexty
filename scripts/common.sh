#!/bin/bash
# Shared settings and helpers for the host-side scripts. Source, don't run.
# shellcheck disable=SC2034  # GO_LDFLAGS, IMAGE_DIR etc. are read by the sourcing scripts

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

# The board is 32-bit ARM (Cortex-A7). CGO stays off so binaries are static and
# don't care that the rootfs is Buildroot with its own libc.
export GOOS=linux
export GOARCH=arm
export GOARM=7
export CGO_ENABLED=0
# No Green Tea collector. It is the default from Go 1.26 and it corrupts the
# Go heap on this board: the dashboard dies with runtime faults such as
# "sweep increased allocation count" or "index out of range" in mheap
# (docs/lockups.md section 16; seen again 2026-11-12 on a Go 1.27.1 build made
# without this line). If a future Go removes the opt-out, the build fails
# here, which is the wanted result: use an older toolchain, do not delete this.
export GOEXPERIMENT=nogreenteagc
# Strip debug info by default: it is ~6MB of a ~24MB binary and the rootfs has
# ~45MB free (not the ~90MB this comment used to claim).
#
# Stripping costs nothing at runtime -- .text is byte-identical and the debug
# sections load at addr=0, so they are never mapped. Measured on the board,
# interleaved: 6.48/6.61/6.53s stripped vs 6.52/6.48/6.37s unstripped, which is
# one distribution. It is purely a disk-space tradeoff.
#
# What it does cost is the ability to read a crash. -s -w drops .symtab and
# DWARF, and without them the runtime unwinder gives up mid-stack: the
# 2026-09-01 fault printed "traceback stuck" and named no application frame.
# (.gopclntab survives -w, so ordinary panics still symbolize; it is the hard
# faults that do not.)
#
# LUCKFOX_UNSTRIPPED=1 keeps them, for when something needs to be diagnosed.
if [ -n "${LUCKFOX_UNSTRIPPED:-}" ]; then
	GO_LDFLAGS=''
else
	GO_LDFLAGS='-s -w'
fi

# upgrade_tool ships as a universal binary. The x86_64 slice under Rosetta is
# the one Rockchip tests, so prefer it -- but only when Rosetta is actually
# installed. macOS 27 ships without it, and `arch -x86_64` then fails outright
# with "Bad CPU type in executable", which made every script that touches the
# board fatal on 2026-09-16.
#
# The arm64 slice still segfaults in pthread_mutex_init on macOS 27 for `UF`
# (crash report 2026-11-12). It only appeared fixed because `LD` was the one
# command tried, and even `LD` came back empty on two of four calls that day.
# So without Rosetta the read-only queries still use it, but board_usb_mode
# asks rkdeveloptool and flash.sh writes with rkdeveloptool instead.
UPGRADE_TOOL="$REPO_ROOT/tools/upgrade_tool_v2.44_for_mac/upgrade_tool"
if arch -x86_64 /usr/bin/true 2>/dev/null; then
	UPGRADE_TOOL_ARCH=(arch -x86_64)
	HAVE_ROSETTA=1
else
	UPGRADE_TOOL_ARCH=()
	HAVE_ROSETTA=0
fi

# Firmware images live outside the repo -- they're ~130MB and vendor-supplied.
IMAGE_DIR="${LUCKFOX_IMAGE_DIR:-$HOME/Downloads/Luckfox_Lyra_Flash_250717}"

BOARD_BIN_DIR=/root

die() {
	echo "error: $*" >&2
	exit 1
}

info() { echo "==> $*"; }

need() {
	command -v "$1" >/dev/null 2>&1 || die "missing required tool: $1${2:+ ($2)}"
}

# Run upgrade_tool unprivileged.
#
# This used to run writes under sudo, on the theory that raw USB needs root. It
# does not: macOS hands USB device access to the logged-in user, and every
# operation (LD, DB, UF) works unprivileged.
#
# A 2026-09-15 note here claimed sudo itself caused a segfault. That was wrong.
# The crash (EXC_BAD_ACCESS at 0x8, four frames from start) is the arm64 slice
# dying in pthread_mutex_init -- confirmed 2026-09-22 by a crash report showing
# libsystem_pthread on an arm64 stack. sudo only appeared to cause it because
# running under sudo bypassed the arch preference below, so the arm64 slice ran.
# Dropping sudo is still right, just not for the stated reason.
#
# It writes logs to ~/upgrade_tool/log, which is another reason not to sudo:
# under root they land in /var/root and the user's copies go stale.
run_upgrade_tool() {
	[ -x "$UPGRADE_TOOL" ] || die "upgrade_tool not found at $UPGRADE_TOOL"
	"${UPGRADE_TOOL_ARCH[@]}" "$UPGRADE_TOOL" "$@"
}

# Alias kept so read-only call sites read as read-only; no behavioural
# difference now that writes are unprivileged too.
query_upgrade_tool() { run_upgrade_tool "$@"; }

# Rockchip USB mode as upgrade_tool labels it: Maskrom (boot ROM, because the
# NAND does not boot), Loader (U-Boot's download gadget, BOOT held at power-on),
# or empty when Linux is running.
#
# The label is bcdUSB's low bit, nothing more. After DB the resident usbplug
# still reports 0x0200, so a board with a working loader prints Maskrom. Do not
# read Maskrom-after-DB as "the loader never came up"; TD or RCI is the check.
# UF handles the DB step itself, so flash.sh accepts either label.
board_usb_mode() {
	# rkdeveloptool prints the mode as the last field: "...LocationID=1	Loader".
	if [ "$HAVE_ROSETTA" = 0 ] && command -v rkdeveloptool >/dev/null 2>&1; then
		rkdeveloptool ld 2>/dev/null | awk '/^DevNo=/ { print $NF; exit }'
		return
	fi
	query_upgrade_tool LD 2>/dev/null | sed -n 's/.*Mode=\([A-Za-z]*\).*/\1/p' | head -1
}

adb_online() {
	adb devices 2>/dev/null | grep -q "device$"
}

require_adb() {
	need adb "install Android platform-tools"
	adb_online && return 0
	local mode
	mode="$(board_usb_mode || true)"
	if [ -n "$mode" ]; then
		die "board is in $mode mode, not running Linux -- power-cycle without holding BOOT"
	fi
	die "board not reachable over adb -- check the USB-C OTG port"
}
