#!/bin/bash
# Cross-compile the dashboard for the board.
#
#   scripts/build.sh                # build/dashboard and build/fb2png
#   scripts/build.sh dashboard      # the same
#
# The board is armv7 (Cortex-A7) with a Buildroot rootfs, so the binary is a
# static musl executable: it does not depend on the libc of the image.
# Requires: rustup target armv7-unknown-linux-musleabihf, zig (brew install zig).

source "$(dirname "${BASH_SOURCE[0]}")/common.sh"

need cargo
need zig "brew install zig"
rustup target list --installed | grep -qx "$RUST_TARGET" ||
	die "missing Rust target -- rustup target add $RUST_TARGET"

[ "${1:-}" = "dashboard" ] && shift
[ $# -eq 0 ] || die "unknown arguments: $*"

# zcc drops the --target flag that rustc adds, which zig does not accept.
target_var="$(echo "$RUST_TARGET" | tr 'a-z-' 'A-Z_')"
export "CC_${RUST_TARGET//-/_}=$REPO_ROOT/scripts/zcc"
export "AR_${RUST_TARGET//-/_}=$REPO_ROOT/scripts/zar"
export "CARGO_TARGET_${target_var}_LINKER=$REPO_ROOT/scripts/zcc"
export "CARGO_TARGET_${target_var}_RUSTFLAGS=-C link-self-contained=no -C target-cpu=cortex-a7"

if [ -n "${LUCKFOX_UNSTRIPPED:-}" ]; then
	# Symbols and line tables, to read a crash.
	export CARGO_PROFILE_RELEASE_STRIP=false
	export CARGO_PROFILE_RELEASE_DEBUG=line-tables-only
fi

info "building dashboard for $RUST_TARGET"
(cd "$REPO_ROOT" && cargo build --locked --release --target "$RUST_TARGET" \
	-p dashboard -p upnext-fb --bins)

OUT="$REPO_ROOT/build"
mkdir -p "$OUT"
cp "$REPO_ROOT/target/$RUST_TARGET/release/dashboard" "$OUT/dashboard"
cp "$REPO_ROOT/target/$RUST_TARGET/release/fb2png" "$OUT/fb2png"

# A host-arch binary would fail on the board with a confusing exec error.
for name in dashboard fb2png; do
	file "$OUT/$name" | grep -q "ELF 32-bit LSB.*ARM.*statically linked" ||
		die "$name is not a static 32-bit ARM binary: $(file "$OUT/$name")"
	printf '    %s  %s\n' "$(du -h "$OUT/$name" | cut -f1)" "$OUT/$name"
done
