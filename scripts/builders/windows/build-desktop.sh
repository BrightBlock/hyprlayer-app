#!/usr/bin/env bash
# The windows builder image's GPUI desktop compile entrypoint: /in holds the source tarball, /stage receives the
# app and server exes for package-desktop.sh, /target is the warm cargo target dir.
set -euo pipefail

TRIPLE="x86_64-pc-windows-msvc"
SRC_TARBALL="/in/hyprlayer-src.tgz"
FEATURES="${HYPRLAYER_DESKTOP_FEATURES-packaged}"
export CARGO_TARGET_DIR="/target"

step() { printf '==> %s\n' "$*"; }
die()  { printf 'error: %s\n' "$*" >&2; exit 1; }

[[ -f "$SRC_TARBALL" ]] || die "source tarball not found: $SRC_TARBALL"

# One build at a time in /target: --touch below only orders runs that don't overlap.
exec 9>"$CARGO_TARGET_DIR/.hyprlayer-build.lock"
flock -n 9 || { step "Waiting for another build in /target"; flock 9; }

step "Extracting source tarball"
rm -rf /build
mkdir -p /build
tar -xzf "$SRC_TARBALL" -C /build --touch
cd /build
# vendor/zig-pkg into Zig's cache: ghostty-vt's build then never fetches from deps.files.ghostty.org.
. scripts/zig.sh
hl_zig "$PWD"
# Points cargo, and the cc crate under it, at clang-cl, lld-link and the baked SDK.
eval "$(cargo xwin env --target "$TRIPLE")"

VERSION="$(scripts/desktop/version.sh current)"
step "Compiling the desktop $VERSION (features: ${FEATURES:-none}) and hyprlayer-server for $TRIPLE"
scripts/desktop/compile.sh "$TRIPLE" "$FEATURES"
BIN="$CARGO_TARGET_DIR/$TRIPLE/release"
# Copied out under the lock, for package-desktop.sh to sign and pack.
cp "$BIN/hyprlayer-native.exe" "$BIN/hyprlayer-server.exe" /stage/
