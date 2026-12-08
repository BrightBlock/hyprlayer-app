#!/usr/bin/env bash
# Checks that the app and the packaging agree on names, and that every template renders:
# - each `pub const KEY: &str = "...";` in hyprlayer_client::update::names equals names.env's KEY,
#   and the keys the app needs are there;
# - each template under packaging/desktop renders with only its build-time values added;
# - names.dev.env only overrides names.env's keys, and keeps the dev install off the release's names.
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
  local dev=() template
  [[ $1 != --dev ]] || { dev=(--dev); shift; }
  template=$1
  shift
  if "$BASH" scripts/desktop/render.sh ${dev[@]+"${dev[@]}"} "$template" "$@" >/dev/null; then ok; else bad "$template does not render ${dev[*]-}"; fi
}
renders packaging/desktop/linux/nfpm.yaml VERSION=0.10.0-rc.1
renders packaging/desktop/linux/hyprlayer-desktop.desktop
renders packaging/desktop/aur/PKGBUILD.in PKGNAME=p PROVIDES=p CONFLICTS=p INSTALL_SOURCE=aur PKGDESC=d \
  PKGVER=0.10.0rc1 VERSION=0.10.0-rc.1 DEB=d.deb SHA256=0
renders packaging/desktop/windows/installer.nsi VERSION=0.10.0-rc.1 VIVERSION=0.10.0.0 SRCDIR=/s OUTFILE=/o.exe
renders packaging/desktop/macos/Info.plist VERSION=0.10.0-rc.1 MIN_MACOS=11.0
renders packaging/desktop/homebrew/hyprlayer-desktop.rb VERSION=0.10.0 SHA256=0
renders --dev packaging/desktop/linux/hyprlayer-desktop.desktop
renders --dev packaging/desktop/macos/Info.plist VERSION=0.10.0-rc.1+dev.1.abcdef12 MIN_MACOS=11.0

# A value lands as written, under this bash: `/bin/bash scripts/desktop/names.test.sh` on a Mac is 3.2.
literal='a & "b" '\''c'\'' \d $e'
probe=$(mktemp)
echo '<@PROBE@> <@DISPLAY_NAME@>' >"$probe"
got=$("$BASH" scripts/desktop/render.sh "$probe" "PROBE=$literal")
[[ $got == "<$literal> <$DISPLAY_NAME>" ]] && ok || bad "render.sh changed a value: $got"
rm -f "$probe"
plist=$("$BASH" scripts/desktop/render.sh packaging/desktop/macos/Info.plist VERSION=1.0.0 MIN_MACOS=11.0)
[[ $(grep -A1 '<key>CFBundleExecutable</key>' <<<"$plist") == *"<string>$MAC_EXECUTABLE</string>"* ]] && ok \
  || bad "Info.plist's CFBundleExecutable is not $MAC_EXECUTABLE"
# publish.sh fills the server formula itself, where bash 3.2 would keep the same quotes.
quoted=$(grep -rnE '\$\{[A-Za-z_]+//?[^}]*/"\$' scripts | grep '\.sh:' || true)
[[ -z $quoted ]] && ok || bad "a quoted replacement keeps its quotes under bash 3.2: $quoted"

DEV=packaging/desktop/names.dev.env
for key in $(sed -nE 's/^([A-Z][A-Z0-9_]*)=.*/\1/p' "$DEV"); do
  grep -qE "^$key=" "$NAMES" && ok || bad "$DEV's $key is not a key of $NAMES"
done
dev() { (. "$NAMES" && . "$DEV" && echo "${!1}"); }
for key in IDENTIFIER MAC_BUNDLE_ID PRODUCT_NAME MAC_APP MAC_EXECUTABLE WINDOWS_EXE LINUX_BIN LINUX_WM_CLASS; do
  [[ $(dev "$key") != "${!key}" ]] && ok || bad "$DEV keeps the release's $key"
done
dev_id=$(dev IDENTIFIER)
[[ $dev_id == "$IDENTIFIER".* && $dev_id != "$IDENTIFIER.dev" \
  && $(dev LINUX_WM_CLASS) == "Hyprlayer-Debug-${dev_id#"$IDENTIFIER."}" ]] && ok \
  || bad "$DEV's LINUX_WM_CLASS is not shell.rs's app_id for $dev_id"

for template in $(git ls-files packaging/desktop | grep -v 'names\(\.dev\)\?\.env'); do
  grep -qF "$template" "$0" || bad "$template is new: add it to the render checks"
done

echo "names.test.sh: $pass passed, $fail failed"
[[ $fail == 0 ]]
