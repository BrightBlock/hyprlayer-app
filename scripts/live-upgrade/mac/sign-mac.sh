#!/usr/bin/env bash
# Signs with the release keychain and config that `cargo xtask setup-mac-signing` made, so it works from ssh;
# without that keychain, codesign needs the login keychain unlocked in the same session.
#   bash ~/.cache/hl-run/live-upgrade/harness/sign-mac.sh
# For each app under ../unsigned it Developer ID signs, notarizes and staples a copy, then makes the dmg a
# first install uses and the updater tarball, signed with the release's updater key, under ../signed/<variant>.
# Nothing is published. Pass variant names to do only those.
set -euo pipefail

work="$(cd "$(dirname "$0")/.." && pwd)"
config="${HYPRLAYER_RELEASE_CONFIG:-${XDG_CONFIG_HOME:-$HOME/.config}/hyprlayer-release}"
keychain="${HYPRLAYER_RELEASE_KEYCHAIN:-$HOME/Library/Keychains/hyprlayer-release.keychain-db}"
# release.env's values, unless the environment already sets them.
if [[ -f $config/release.env ]]; then
  while IFS='=' read -r key value || [[ -n $key ]]; do
    [[ $key =~ ^[A-Z_][A-Z0-9_]*$ && -z ${!key:-} ]] || continue
    value="${value#\"}"
    export "$key=${value%\"}"
  done <"$config/release.env"
fi
keychain_args=()
if [[ -f $keychain && -f $config/keychain-password ]]; then
  # On stdin, so the password never shows in ps.
  printf 'unlock-keychain -p "%s" "%s"\n' "$(<"$config/keychain-password")" "$keychain" | security -i >/dev/null
  keychain_args=(--keychain "$keychain")
  # Locked again however this ends; bash runs the EXIT trap on INT, TERM and HUP too.
  trap 'security lock-keychain "$keychain" 2>/dev/null || true' EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM
  trap 'exit 129' HUP
fi
identity="${APPLE_SIGNING_IDENTITY:?set APPLE_SIGNING_IDENTITY (cargo xtask help)}"
api_key="${APPLE_API_KEY:?set APPLE_API_KEY (cargo xtask help)}"
APPLE_API_ISSUER="${APPLE_API_ISSUER:?set APPLE_API_ISSUER (cargo xtask help)}"
api_key_path="$config/AuthKey_$api_key.p8"
[[ -f $api_key_path ]] || api_key_path="$HOME/.tauri/AuthKey_$api_key.p8"

variants=("$@")
((${#variants[@]})) || variants=($(ls "$work/unsigned"))
for variant in "${variants[@]}"; do
  app="$work/unsigned/$variant/Hyprlayer.app"
  out="$work/signed/$variant"
  version="$(defaults read "$app/Contents/Info.plist" CFBundleShortVersionString)"
  echo "==> $variant $version: signing"
  rm -rf "$out"
  mkdir -p "$out"
  ditto "$app" "$out/Hyprlayer.app"
  app="$out/Hyprlayer.app"
  codesign --force --sign "$identity" ${keychain_args[@]+"${keychain_args[@]}"} --options runtime --timestamp "$app/Contents/MacOS/hyprlayer-server"
  codesign --force --sign "$identity" ${keychain_args[@]+"${keychain_args[@]}"} --options runtime --timestamp "$app"
  codesign --verify --deep --strict "$app"

  echo "==> $variant: notarizing (several minutes)"
  zip="$out/app.zip"
  ditto -c -k --keepParent "$app" "$zip"
  xcrun notarytool submit "$zip" --key "$api_key_path" --key-id "$api_key" --issuer "$APPLE_API_ISSUER" --wait
  xcrun stapler staple "$app"
  rm "$zip"

  COPYFILE_DISABLE=1 tar -czf "$out/hyprlayer-desktop_${version}_aarch64.app.tar.gz" -C "$out" Hyprlayer.app
  stage="$(mktemp -d)"
  ditto "$app" "$stage/Hyprlayer.app"
  ln -s /Applications "$stage/Applications"
  dmg="$out/hyprlayer-desktop_${version}_aarch64.dmg"
  hdiutil create -quiet -volname Hyprlayer -srcfolder "$stage" -ov -format UDZO "$dmg"
  rm -rf "$stage"
  codesign --force --sign "$identity" ${keychain_args[@]+"${keychain_args[@]}"} --timestamp "$dmg"
  bash "$work/harness/minisign.sh" "$out/hyprlayer-desktop_${version}_aarch64.app.tar.gz"
done
echo "==> done: $work/signed"
