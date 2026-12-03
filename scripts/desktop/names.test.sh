#!/usr/bin/env bash
# Checks that the app and the packaging agree on names, and that every template renders:
# - each `pub const KEY: &str = "...";` in hyprlayer_client::update::names equals names.env's KEY,
#   and the keys the app needs are there;
# - each template under packaging/desktop renders with only its build-time values added.
set -uo pipefail
cd "$(dirname "$0")/../.."
NAMES=packaging/desktop/names.env
RUST=crates/hyprlayer-client/src/update/names.rs
NEEDED=(AUR_STABLE AUR_RC WINDOWS_MARKER_DIR)
. "$NAMES"
pass=0 fail=0
ok() { pass=$((pass + 1)); }
bad() { echo "FAIL $*"; fail=$((fail + 1)); }

if [[ -f $RUST ]]; then
  consts=$(sed -nE 's/^ *pub const ([A-Z][A-Z0-9_]*): &str = "([^"]*)";.*/\1=\2/p' "$RUST")
  while IFS= read -r line; do
    [[ -n $line ]] || continue
    key=${line%%=*} value=${line#*=}
    if ! grep -qE "^$key=" "$NAMES"; then
      bad "$RUST's $key has no key in $NAMES"
    elif [[ ${!key} != "$value" ]]; then
      bad "$RUST's $key is '$value', $NAMES says '${!key}'"
    else
      ok
    fi
  done <<<"$consts"
  for key in "${NEEDED[@]}"; do
    grep -qE "^$key=" <<<"$consts" && ok || bad "$RUST has no pub const $key"
  done
else
  bad "$RUST is missing (hyprlayer_client::update::names)"
fi

renders() {
  local template=$1
  shift
  if scripts/desktop/render.sh "$template" "$@" >/dev/null; then ok; else bad "$template does not render"; fi
}
renders packaging/desktop/linux/nfpm.yaml VERSION=0.10.0-rc.1
renders packaging/desktop/linux/hyprlayer-desktop.desktop
renders packaging/desktop/aur/PKGBUILD.in PKGNAME=p PROVIDES=p CONFLICTS=p INSTALL_SOURCE=aur PKGDESC=d \
  PKGVER=0.10.0rc1 VERSION=0.10.0-rc.1 DEB=d.deb SHA256=0
renders packaging/desktop/windows/installer.nsi VERSION=0.10.0-rc.1 VIVERSION=0.10.0.0 SRCDIR=/s OUTFILE=/o.exe
renders packaging/desktop/macos/Info.plist VERSION=0.10.0-rc.1 MIN_MACOS=11.0
renders packaging/desktop/homebrew/hyprlayer-desktop.rb VERSION=0.10.0 SHA256=0
for template in $(git ls-files packaging/desktop | grep -v names.env); do
  grep -qF "$template" "$0" || bad "$template is new: add it to the render checks"
done

echo "names.test.sh: $pass passed, $fail failed"
[[ $fail == 0 ]]
