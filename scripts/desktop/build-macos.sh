#!/usr/bin/env bash
# Builds the GPUI desktop's macOS arm64 release from this checkout, on a Mac: the signed Hyprlayer.app,
# its dmg, the updater tarball and the bundle's server, under <out>.
#   scripts/desktop/build-macos.sh [--features <list>] [--out <dir>] [--adhoc] [--no-notarize] [--dev]
# A Developer ID build takes APPLE_SIGNING_IDENTITY; notarizing takes APPLE_API_KEY, APPLE_API_ISSUER
# and APPLE_API_KEY_PATH. --adhoc signs ad hoc and never notarizes. --dev builds the dev install's app
# for this Mac's arch: names.dev.env's names and profile, ad hoc, no packaged feature, no dmg or tarball.
set -euo pipefail

cd "$(dirname "$0")/../.."
FEATURES=packaged
OUT=target/desktop-release/macos
ADHOC=0
NOTARIZE=1
DEV=0
while (($#)); do
  case $1 in
    --features) FEATURES=${2?}; shift 2 ;;
    --out) OUT=${2:?}; shift 2 ;;
    --adhoc) ADHOC=1; NOTARIZE=0; shift ;;
    --no-notarize) NOTARIZE=0; shift ;;
    --dev) DEV=1; ADHOC=1; NOTARIZE=0; FEATURES=; shift ;;
    *) sed -n '4p' "$0" >&2; exit 2 ;;
  esac
done

step() { printf '\033[1;36m→ %s\033[0m\n' "$*"; }
die() { printf '\033[1;31m✗ %s\033[0m\n' "$*" >&2; exit 1; }

[[ "$(uname -s)" == Darwin ]] || die "build-macos.sh runs on macOS"
[[ $DEV == 0 || ,$FEATURES, != *,packaged,* ]] || die "--dev never builds the packaged feature"
if [[ $ADHOC == 1 ]]; then
  SIGN=(--sign -)
else
  [[ -n ${APPLE_SIGNING_IDENTITY:-} ]] || die "set APPLE_SIGNING_IDENTITY, or pass --adhoc"
  SIGN=(--sign "$APPLE_SIGNING_IDENTITY" --options runtime --timestamp)
fi
if [[ $NOTARIZE == 1 ]]; then
  for var in APPLE_API_KEY APPLE_API_ISSUER APPLE_API_KEY_PATH; do
    [[ -n ${!var:-} ]] || die "set $var to notarize, or pass --no-notarize"
  done
fi

. scripts/zig.sh
hl_zig "$PWD"
. packaging/desktop/names.env
RENDER=(scripts/desktop/render.sh)
if [[ $DEV == 1 ]]; then
  . packaging/desktop/names.dev.env
  RENDER+=(--dev)
  export HYPRLAYER_DESKTOP_IDENTIFIER="$IDENTIFIER"
  TRIPLE="$(rustc -vV | sed -n 's/^host: //p')"
  # A dev version carries build metadata (dev-version.sh), which version.sh's release spellings refuse.
  VERSION="$(sed -nE 's/^version = "(.*)"$/\1/p' crates/hyprlayer-desktop/Cargo.toml | head -n1)"
else
  TRIPLE=aarch64-apple-darwin
  VERSION="$(scripts/desktop/version.sh current)"
fi
rustup target list --installed | grep -qx "$TRIPLE" || rustup target add "$TRIPLE"
step "Compiling the desktop $VERSION (features: ${FEATURES:-none}) and hyprlayer-server for $TRIPLE"
scripts/desktop/compile.sh "$TRIPLE" "$FEATURES"
BIN="${CARGO_TARGET_DIR:-target}/$TRIPLE/release"

step "Assembling $MAC_APP"
mkdir -p "$OUT"
OUT="$(cd "$OUT" && pwd)"
APP="$OUT/$MAC_APP"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN/hyprlayer-native" "$APP/Contents/MacOS/$MAC_EXECUTABLE"
cp "$BIN/hyprlayer-server" "$APP/Contents/MacOS/hyprlayer-server"
cp src-tauri/icons/icon.icns "$APP/Contents/Resources/icon.icns"
# The deployment target the compiler wrote into the binary, so Finder refuses an OS it cannot run on.
MIN_MACOS="$(otool -l "$APP/Contents/MacOS/$MAC_EXECUTABLE" | awk '/LC_BUILD_VERSION/ { found = 1 } found && $1 == "minos" { print $2; exit }')"
[[ -n $MIN_MACOS ]] || die "no LC_BUILD_VERSION minos in the binary"
"${RENDER[@]}" packaging/desktop/macos/Info.plist VERSION="$VERSION" MIN_MACOS="$MIN_MACOS" \
  >"$APP/Contents/Info.plist"
plutil -lint "$APP/Contents/Info.plist" >/dev/null

step "Signing ($([[ $ADHOC == 1 ]] && echo ad hoc || echo "$APPLE_SIGNING_IDENTITY"))"
# Inside out: the server, then the bundle that seals it.
codesign --force "${SIGN[@]}" "$APP/Contents/MacOS/hyprlayer-server"
codesign --force "${SIGN[@]}" "$APP"
codesign --verify --deep --strict "$APP"

# With a wrong name in Info.plist, codesign seals the bundle without its executable and verify still passes;
# only Apple's notary then says so, minutes later.
EXECUTABLE="$(plutil -extract CFBundleExecutable raw "$APP/Contents/Info.plist")"
[[ $EXECUTABLE == "$MAC_EXECUTABLE" && -f $APP/Contents/MacOS/$EXECUTABLE ]] \
  || die "Info.plist names '$EXECUTABLE' as the executable, not the bundle's $MAC_EXECUTABLE"
if [[ $ADHOC == 0 ]]; then
  DETAILS="$(codesign -dvv "$APP/Contents/MacOS/$MAC_EXECUTABLE" 2>&1)"
  grep -q '^Authority=Developer ID Application' <<<"$DETAILS" || die "$MAC_EXECUTABLE is not signed with a Developer ID"
  grep -q '^Timestamp=' <<<"$DETAILS" || die "$MAC_EXECUTABLE's signature has no secure timestamp"
  grep -q '^CodeDirectory .*flags=.*runtime' <<<"$DETAILS" || die "$MAC_EXECUTABLE lacks the hardened runtime"
fi

notarize() {
  xcrun notarytool submit "$1" --key "$APPLE_API_KEY_PATH" --key-id "$APPLE_API_KEY" \
    --issuer "$APPLE_API_ISSUER" --wait
}

if [[ $NOTARIZE == 1 ]]; then
  step "Notarizing (several minutes)"
  ZIP="$(mktemp -d)/app.zip"
  ditto -c -k --keepParent "$APP" "$ZIP"
  notarize "$ZIP"
  xcrun stapler staple "$APP"
  rm -rf "$(dirname "$ZIP")"
fi

if [[ $DEV == 1 ]]; then
  echo ""
  echo "VERSION=$VERSION"
  echo "APP=$APP"
  exit 0
fi

# The bundle at the tarball's root, as Tauri's updater strips the first component and renames the rest
# onto the running bundle, and the GPUI updater unpacks it the same way.
TARBALL="$(scripts/desktop/version.sh asset app-tarball "$VERSION")"
step "Updater tarball $TARBALL"
rm -f "$OUT/$ASSET_PREFIX"_*_aarch64.app.tar.gz "$OUT/$ASSET_PREFIX"_*_aarch64.dmg
COPYFILE_DISABLE=1 tar -czf "$OUT/$TARBALL" -C "$OUT" "$MAC_APP"

DMG="$(scripts/desktop/version.sh asset dmg "$VERSION")"
step "Disk image $DMG"
STAGE="$(mktemp -d)"
ditto "$APP" "$STAGE/$MAC_APP"
ln -s /Applications "$STAGE/Applications"
hdiutil create -quiet -volname "$PRODUCT_NAME" -srcfolder "$STAGE" -ov -format UDZO "$OUT/$DMG"
rm -rf "$STAGE"
[[ $ADHOC == 1 ]] || codesign --force --sign "$APPLE_SIGNING_IDENTITY" --timestamp "$OUT/$DMG"
# The dmg needs a ticket of its own: the app's does not cover the file a user downloads.
if [[ $NOTARIZE == 1 ]]; then
  step "Notarizing the disk image (several minutes)"
  notarize "$OUT/$DMG"
  xcrun stapler staple "$OUT/$DMG"
  xcrun stapler validate "$OUT/$DMG"
  spctl -a -vv -t open --context context:primary-signature "$OUT/$DMG"
fi

# The bundle's own signed copy is the published server asset: byte-identical to what the app runs.
cp "$APP/Contents/MacOS/hyprlayer-server" "$OUT/hyprlayer-server-$TRIPLE"

echo ""
echo "VERSION=$VERSION"
echo "APP=$APP"
echo "TARBALL=$OUT/$TARBALL"
echo "DMG=$OUT/$DMG"
echo "SERVER_BIN=$OUT/hyprlayer-server-$TRIPLE"
