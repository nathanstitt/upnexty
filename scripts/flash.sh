#!/bin/bash
# Flash the full firmware image to the board's SPI NAND.
#
# This erases everything on the board -- bootloader, kernel, and rootfs. The DSI
# panel timings live in the boot partition, so afterwards you need:
#   scripts/deploy.sh && adb shell /root/set-dsi-panel.sh && adb shell reboot

source "$(dirname "${BASH_SOURCE[0]}")/common.sh"

IMAGE="${1:-$IMAGE_DIR/update.img}"

[ -f "$IMAGE" ] || die "image not found: $IMAGE
set LUCKFOX_IMAGE_DIR or pass the path to update.img"

# RKFW is the Rockchip firmware container upgrade_tool expects. A raw disk image
# or a bare kernel would be silently rejected or half-written.
magic="$(xxd -l 4 -p "$IMAGE" 2>/dev/null || true)"
[ "$magic" = "524b4657" ] || die "$IMAGE is not an RKFW image (magic: ${magic:-none})"

mode="$(board_usb_mode || true)"
case "$mode" in
Maskrom | Loader) ;;
"")
	if adb_online; then
		die "board is running Linux. Reboot into flashing mode first:
hold BOOT while plugging in the USB-C OTG port.
(\`adb shell reboot loader\` came straight back to Linux on 2026-11-12.)"
	fi
	die "no Rockchip USB device found -- hold BOOT while connecting the OTG port"
	;;
*) die "unexpected USB mode: $mode" ;;
esac

# Without Rosetta, upgrade_tool's arm64 slice segfaults on UF before it opens
# the device (see common.sh), so write with rkdeveloptool instead. It cannot
# read the RKFW container, so it takes the loose partition images that every
# Luckfox zip ships next to update.img, at the offsets parameter.txt names.
#
# It writes uboot, boot and rootfs only. `ul` and `gpt` answer "The device does
# not support this operation!" from Loader mode on this board, so the loader in
# the IDB and the GPT stay as they were. Between the 250717 and 261020 images
# the layout is identical and the loader differs only in its build date, which
# is why this was judged acceptable on 2026-11-12. Writing rootfs.img, it
# detects UBI and erases the rest of the partition, so no stale volume survives.
use_rkdev=0
if [ "$HAVE_ROSETTA" = 0 ]; then
	need rkdeveloptool "brew install rkdeveloptool -- upgrade_tool's arm64 slice crashes on UF without Rosetta"
	use_rkdev=1
	PARTS_DIR="$(dirname "$IMAGE")"
	for f in MiniLoaderAll.bin parameter.txt uboot.img boot.img rootfs.img; do
		[ -f "$PARTS_DIR/$f" ] || die "rkdeveloptool needs the loose images next to update.img; missing $PARTS_DIR/$f"
	done
	# CMDLINE:mtdparts=:0x00002000@0x00002000(uboot),0x00006000@0x00004000(boot),-@0x00010000(rootfs:grow)
	part_offset() {
		tr -d '\r' <"$PARTS_DIR/parameter.txt" | grep '^CMDLINE:' |
			tr ',' '\n' | sed -n "s/.*@\(0x[0-9a-fA-F]*\)($1[:)].*/\1/p"
	}
	off_uboot="$(part_offset uboot)"
	off_boot="$(part_offset boot)"
	off_rootfs="$(part_offset rootfs)"
	[ -n "$off_uboot" ] && [ -n "$off_boot" ] && [ -n "$off_rootfs" ] ||
		die "could not read partition offsets from $PARTS_DIR/parameter.txt"
fi

info "flashing $IMAGE ($(du -h "$IMAGE" | cut -f1)) -- board is in $mode mode"
[ "$use_rkdev" = 1 ] &&
	echo "    via rkdeveloptool: uboot@$off_uboot boot@$off_boot rootfs@$off_rootfs"
echo "    this erases the board. ctrl-c within 5s to abort."
sleep 5

# rkdeveloptool prints "command is invalid!" and similar on stdout, and its exit
# status is the only reliable signal, so every step is checked by hand.
rkdev_write() {
	if [ "$mode" = Maskrom ]; then
		# Untested on this board: from Maskrom the loader has to be made
		# resident before any LBA write can reach the NAND.
		rkdeveloptool db "$PARTS_DIR/MiniLoaderAll.bin" || return 1
		sleep 2
	fi
	rkdeveloptool wl "$off_uboot" "$PARTS_DIR/uboot.img" || return 1
	rkdeveloptool wl "$off_boot" "$PARTS_DIR/boot.img" || return 1
	rkdeveloptool wl "$off_rootfs" "$PARTS_DIR/rootfs.img" || return 1
	rkdeveloptool rd
}

# Ignore SIGPIPE for the write, and never let the caller's pipe reach it.
#
# On 2026-09-15 a flash was run as `upgrade_tool UF ... | head`. head exited at
# 3%, the kernel sent SIGPIPE, and the write died having erased the bootloader
# but written almost none of the image. The board dropped to Maskrom and never
# came back. A partial write is the one outcome worth engineering against here:
# it is the difference between "retry it" and "the board no longer boots".
#
# Progress goes to the terminal on stderr regardless; stdout is teed to a log so
# a transcript survives without a pipe being able to kill the writer.
flash_log="${TMPDIR:-/tmp}/luckfox-flash-$(date +%Y%m%d-%H%M%S).log"
info "progress log: $flash_log"

set +e
(
	trap '' PIPE
	if [ "$use_rkdev" = 1 ]; then
		rkdev_write
	else
		run_upgrade_tool uf "$IMAGE"
	fi
) > >(tee "$flash_log") 2>&1
rc=$?
set -e

if [ "$rc" -ne 0 ]; then
	die "flash FAILED (exit $rc) -- see $flash_log

The board is probably in Maskrom now with a partial image. That is recoverable:
hold BOOT while reconnecting the OTG port, then run this script again. Do not
pipe this script's output into a command that exits early (head, grep -q, less
that you quit) -- that is what interrupts the write."
fi

info "flashed. the board reboots on its own; give it ~15s."
echo "next: scripts/deploy.sh, then set the panel timings (see CLAUDE.md)"
