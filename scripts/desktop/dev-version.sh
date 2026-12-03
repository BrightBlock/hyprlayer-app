#!/usr/bin/env bash
# Stamps a dev install's build metadata onto the desktop's and the server's versions, in their Cargo.toml
# and in Cargo.lock (compile.sh builds --locked), and prints the desktop's new version:
#   scripts/desktop/dev-version.sh <suffix>     e.g. +dev.4321.abcdef12
# The server takes the same suffix as the Tauri dev install's at that commit, so both dev clients ship
# one server version and its remote slot never collides with the release's.
set -euo pipefail

cd "$(dirname "$0")/../.."
SUFFIX=${1:?usage: dev-version.sh <+suffix>}
[[ $SUFFIX == +* ]] || { echo "dev-version.sh: '$SUFFIX' is not build metadata (+...)" >&2; exit 2; }

stamp() {  # stamp <package> <Cargo.toml>
  local base new
  base="$(sed -nE 's/^version = "([^"+]*).*"$/\1/p' "$2" | head -n1)"
  [[ -n $base ]] || { echo "dev-version.sh: $2 has no version line" >&2; exit 1; }
  new="$base$SUFFIX"
  # awk, not sed -i: this runs on macOS too. The first version line is the [package] one.
  awk -v v="$new" '!done && /^version = / { print "version = \"" v "\""; done = 1; next } { print }' \
    "$2" >"$2.new" && mv "$2.new" "$2"
  awk -v n="name = \"$1\"" -v v="$new" 'prev == n && /^version = / { $0 = "version = \"" v "\"" } { print; prev = $0 }' \
    Cargo.lock >Cargo.lock.new && mv Cargo.lock.new Cargo.lock
  grep -A1 -xF "name = \"$1\"" Cargo.lock | grep -qxF "version = \"$new\"" \
    || { echo "dev-version.sh: Cargo.lock did not take $1 $new" >&2; exit 1; }
  echo "$new"
}

stamp hyprlayer-server crates/hyprlayer-server/Cargo.toml >/dev/null
stamp hyprlayer-desktop crates/hyprlayer-desktop/Cargo.toml
