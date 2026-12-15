#!/usr/bin/env bash
# The windows builder image's GPUI desktop packaging entrypoint: signs what `cargo xtask build windows` compiled
# into /stage and packs the installer into /out. It runs in its own container, the only one given the signing credentials, so
# no dependency's build script can read them.
set -euo pipefail

TRIPLE="x86_64-pc-windows-msvc"
OUT="/out"

step() { printf '==> %s\n' "$*"; }

mkdir /build
tar -xzf /in/hyprlayer-src.tgz -C /build
cd /build
. packaging/desktop/names.env

VERSION="$(scripts/desktop/version.sh current)"
SIGNING="$(scripts/desktop/windows-signing.sh)"
STAGE="$(mktemp -d)"
cp /stage/hyprlayer-native.exe "$STAGE/$WINDOWS_EXE"
cp /stage/hyprlayer-server.exe "$STAGE/"
cp packaging/desktop/icons/icon.ico "$STAGE/$PRODUCT_NAME.ico"
NSIS_FLAGS=(-V2 -WX)
if [[ $SIGNING == signed ]]; then
  step "Authenticode-signing the binaries"
  scripts/desktop/sign-windows.sh "$STAGE/$WINDOWS_EXE" "$STAGE/hyprlayer-server.exe"
  NSIS_FLAGS+=("-DSIGN_SCRIPT=$PWD/scripts/desktop/sign-windows.sh")
else
  step "WARNING: no Windows signing credentials, so this build is not Authenticode-signed (docs/RELEASING.md)"
fi
step "makensis"
SETUP="$(scripts/desktop/version.sh asset setup "$VERSION")"
rm -f "$OUT/$ASSET_PREFIX"_*-setup.exe
scripts/desktop/render.sh packaging/desktop/windows/installer.nsi VERSION="$VERSION" \
  VIVERSION="$(scripts/desktop/version.sh numeric "$VERSION").0" SRCDIR="$STAGE" OUTFILE="$OUT/$SETUP" \
  >"$STAGE/installer.nsi"
makensis "${NSIS_FLAGS[@]}" "$STAGE/installer.nsi"
if [[ $SIGNING == signed ]]; then
  step "Authenticode-signing the installer"
  scripts/desktop/sign-windows.sh "$OUT/$SETUP"
fi

# The release's server asset is the signed file the installer carries.
cp "$STAGE/hyprlayer-server.exe" "$OUT/hyprlayer-server-$TRIPLE.exe"
# Owned by whoever owns /out, so a Linux Docker host's caller can replace it.
chown "$(stat -c '%u:%g' "$OUT")" "$OUT/$SETUP" "$OUT/hyprlayer-server-$TRIPLE.exe"
echo ""
echo "VERSION=$VERSION"
echo "SETUP_EXE=$OUT/$SETUP"
echo "SERVER_EXE=$OUT/hyprlayer-server-$TRIPLE.exe"
