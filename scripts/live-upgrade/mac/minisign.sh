#!/usr/bin/env bash
# On the Mac: minisign.sh <file> writes <file>.sig with the release's updater key, which never leaves the Mac.
# Needs no keychain, so it also runs over ssh.
set -euo pipefail

file="$(cd "$(dirname "$1")" && pwd)/$(basename "$1")"
work="$(cd "$(dirname "$0")/.." && pwd)"
key="${TAURI_SIGNING_PRIVATE_KEY_PATH:-$HOME/.tauri/hyprlayer_updater.key}"
# Its own copy of the signer, so signing never races a build that is replacing ../src.
tauri="$work/signer/node_modules/.bin/tauri"
[[ -x $tauri ]] || npm install --silent --prefix "$work/signer" @tauri-apps/cli@2 >&2
rm -f "$file.sig"
TAURI_SIGNING_PRIVATE_KEY="$(cat "$key")" TAURI_SIGNING_PRIVATE_KEY_PASSWORD="${TAURI_SIGNING_PRIVATE_KEY_PASSWORD:-}" \
  "$tauri" signer sign "$file" >/dev/null
[[ -s $file.sig ]] || { echo "signing made no $file.sig" >&2; exit 1; }
