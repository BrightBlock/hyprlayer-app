#!/usr/bin/env bash
# The linux builder image's GPUI desktop entrypoint: /in holds the source tarball, /out receives the
# deb, the rpm, the bare server and one AUR dir per package, /target is the warm cargo target dir.
# run.sh renders each .SRCINFO afterwards, on Arch.
set -euo pipefail

TRIPLE="x86_64-unknown-linux-gnu"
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
# Other trees build into /target too, and cargo trusts source mtimes.
tar -xzf "$SRC_TARBALL" -C /build --touch
cd /build
# vendor/zig-pkg into Zig's cache: ghostty-vt's build then never fetches from deps.files.ghostty.org.
. scripts/zig.sh
hl_zig "$PWD"
. packaging/desktop/names.env

VERSION="$(scripts/desktop/version.sh current)"
step "Compiling the desktop $VERSION (features: ${FEATURES:-none}) and hyprlayer-server for $TRIPLE"
scripts/desktop/compile.sh "$TRIPLE" "$FEATURES"
BIN="$CARGO_TARGET_DIR/$TRIPLE/release"

step "Staging the package tree"
STAGE="$(mktemp -d)"
cp "$BIN/hyprlayer-native" "$STAGE/hyprlayer-desktop"
cp "$BIN/hyprlayer-server" "$STAGE/"
scripts/desktop/render.sh packaging/desktop/linux/hyprlayer-desktop.desktop >"$STAGE/$LINUX_BIN.desktop"
scripts/desktop/render.sh packaging/desktop/linux/nfpm.yaml VERSION="$VERSION" >"$STAGE/nfpm.yaml"
echo deb > "$STAGE/install-source.deb"
echo rpm > "$STAGE/install-source.rpm"
mkdir "$STAGE/icons"
cp packaging/desktop/icons/32x32.png packaging/desktop/icons/128x128.png "$STAGE/icons/"
cp packaging/desktop/icons/128x128@2x.png "$STAGE/icons/256x256.png"

DEB="$(scripts/desktop/version.sh asset deb "$VERSION")"
RPM="$(scripts/desktop/version.sh asset rpm "$VERSION")"
rm -rf "$OUT/aur"
rm -f "$OUT/$ASSET_PREFIX"*.deb "$OUT/$ASSET_PREFIX"*.rpm
(cd "$STAGE" && nfpm pkg --config nfpm.yaml --packager deb --target "$OUT/$DEB" \
  && nfpm pkg --config nfpm.yaml --packager rpm --target "$OUT/$RPM")

step "Reading the versions back"
# A prerelease must carry ~ in the package version: a raw -rc.N sorts above the final it precedes.
WANT="${VERSION/-rc./~rc.}"
DEB_FIELDS="$(dpkg-deb -f "$OUT/$DEB" Package Version Provides)"
RPM_FIELDS="$(rpm -qp --qf '%{NAME} %{VERSION}-%{RELEASE}' "$OUT/$RPM" 2>/dev/null)"
echo "$DEB_FIELDS"
echo "rpm: $RPM_FIELDS"
grep -qx "Package: $LINUX_PACKAGE" <<<"$DEB_FIELDS" || die "$DEB is not package $LINUX_PACKAGE"
grep -qx "Version: $WANT" <<<"$DEB_FIELDS" || die "$DEB's Version is not $WANT"
[[ "$RPM_FIELDS" == "$LINUX_PACKAGE $WANT-1" ]] || die "$RPM is not $LINUX_PACKAGE $WANT-1"

step "Verifying the deb keeps the server beside the real binary"
DEB_PATHS="$(dpkg-deb -c "$OUT/$DEB")"
for path in "$LINUX_LIB_DIR/$LINUX_BIN" "$LINUX_LIB_DIR/hyprlayer-server" "$LINUX_LIB_DIR/install-source" \
  "/usr/bin/$LINUX_BIN -> $LINUX_LIB_DIR/$LINUX_BIN" "/usr/bin/$LINUX_COMPAT_BIN -> $LINUX_LIB_DIR/$LINUX_BIN"; do
  grep -qF ".$path" <<<"$DEB_PATHS" || { echo "$DEB_PATHS" >&2; die "the deb has no $path"; }
done

step "Rendering the AUR PKGBUILDs"
# The rc package follows every release, as a stable release reaches both channels; the stable one takes finals only.
DEB_SHA="$(sha256sum "$OUT/$DEB" | awk '{print $1}')"
render() {  # render <pkgname> <provides> <conflicts> <install-source> <pkgdesc>
  mkdir -p "$OUT/aur/$1"
  scripts/desktop/render.sh packaging/desktop/aur/PKGBUILD.in PKGNAME="$1" PROVIDES="$2" CONFLICTS="$3" \
    INSTALL_SOURCE="$4" PKGDESC="$5" PKGVER="$(scripts/desktop/version.sh pkgver "$VERSION")" \
    VERSION="$VERSION" DEB="$DEB" SHA256="$DEB_SHA" >"$OUT/aur/$1/PKGBUILD"
}
render "$AUR_RC" "'$LINUX_PROVIDES' '$AUR_STABLE'" "'$LINUX_PROVIDES' '$AUR_STABLE'" aur-rc \
  "$PRODUCT_NAME desktop app, release candidates and stable releases"
scripts/desktop/version.sh is-rc "$VERSION" \
  || render "$AUR_STABLE" "'$LINUX_PROVIDES'" "'$LINUX_PROVIDES'" aur "$PRODUCT_NAME desktop app for spec-driven development with coding agents"

# The published server asset: remote hosts provision this exact binary.
cp "$BIN/hyprlayer-server" "$OUT/hyprlayer-server-$TRIPLE"
# Owned by whoever owns /out: on a Linux Docker host, root-owned output would stop the
# unprivileged makepkg that writes .SRCINFO, and the caller from deleting it.
chown -R "$(stat -c '%u:%g' "$OUT")" "$OUT/aur" "$OUT/$DEB" "$OUT/$RPM" "$OUT/hyprlayer-server-$TRIPLE"

echo ""
echo "VERSION=$VERSION"
echo "DEB=$OUT/$DEB"
echo "RPM=$OUT/$RPM"
echo "DEB_SHA=$DEB_SHA"
echo "SERVER_BIN=$OUT/hyprlayer-server-$TRIPLE"
