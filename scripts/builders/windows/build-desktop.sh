#!/usr/bin/env bash
# The windows builder image's GPUI desktop entrypoint: /in holds the source tarball, /out receives the
# setup exe and the bare server, /target is the warm cargo target dir.
set -euo pipefail

TRIPLE="x86_64-pc-windows-msvc"
SRC_TARBALL="/in/hyprlayer-src.tgz"
OUT="/out"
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
. packaging/desktop/names.env
# Points cargo, and the cc crate under it, at clang-cl, lld-link and the baked SDK.
eval "$(cargo xwin env --target "$TRIPLE")"

VERSION="$(scripts/desktop/version.sh current)"
step "Compiling the desktop $VERSION (features: ${FEATURES:-none}) and hyprlayer-server for $TRIPLE"
scripts/desktop/compile.sh "$TRIPLE" "$FEATURES"
BIN="$CARGO_TARGET_DIR/$TRIPLE/release"

step "makensis"
STAGE="$(mktemp -d)"
cp "$BIN/hyprlayer-native.exe" "$STAGE/$WINDOWS_EXE"
cp "$BIN/hyprlayer-server.exe" "$STAGE/"
cp src-tauri/icons/icon.ico "$STAGE/$PRODUCT_NAME.ico"
SETUP="$(scripts/desktop/version.sh asset setup "$VERSION")"
rm -f "$OUT/$ASSET_PREFIX"_*-setup.exe
scripts/desktop/render.sh packaging/desktop/windows/installer.nsi VERSION="$VERSION" \
  VIVERSION="$(scripts/desktop/version.sh numeric "$VERSION").0" SRCDIR="$STAGE" OUTFILE="$OUT/$SETUP" \
  >"$STAGE/installer.nsi"
makensis -V2 -WX "$STAGE/installer.nsi"

cp "$BIN/hyprlayer-server.exe" "$OUT/hyprlayer-server-$TRIPLE.exe"
# Owned by whoever owns /out, so a Linux Docker host's caller can replace it.
chown "$(stat -c '%u:%g' "$OUT")" "$OUT/$SETUP" "$OUT/hyprlayer-server-$TRIPLE.exe"
echo ""
echo "VERSION=$VERSION"
echo "SETUP_EXE=$OUT/$SETUP"
echo "SERVER_EXE=$OUT/hyprlayer-server-$TRIPLE.exe"
