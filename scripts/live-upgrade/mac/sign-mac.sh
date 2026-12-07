#!/usr/bin/env bash
# codesign needs the login keychain unlocked in the same session: run it in a Terminal on the Mac, or over ssh
# after `security unlock-keychain`.
#   bash ~/.cache/hl-run/live-upgrade/harness/sign-mac.sh
# For each app under ../unsigned it Developer ID signs, notarizes and staples a copy, then makes the dmg a
# first install uses and the updater tarball, signed with the release's updater key, under ../signed/<variant>.
# Nothing is published. Pass variant names to do only those.
set -euo pipefail

work="$(cd "$(dirname "$0")/.." && pwd)"
identity="${APPLE_SIGNING_IDENTITY:-}"
[[ -n $identity ]] || identity="$(security find-identity -v -p codesigning | sed -n 's/.*"\(Developer ID Application: .*\)"/\1/p' | head -n1)"
api_key_path="${APPLE_API_KEY_PATH:-$(ls "$HOME"/.tauri/AuthKey_*.p8 | head -n1)}"
api_key="${APPLE_API_KEY:-$(basename "$api_key_path" .p8 | sed 's/^AuthKey_//')}"
APPLE_API_ISSUER="${APPLE_API_ISSUER:-$(sed -n 's/^APPLE_API_ISSUER="\${APPLE_API_ISSUER:-\(.*\)}"$/\1/p' "$work/src/scripts/release-local.sh")}"
[[ -n $identity ]] || { echo "no Developer ID Application identity in the keychain" >&2; exit 1; }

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
  codesign --force --sign "$identity" --options runtime --timestamp "$app/Contents/MacOS/hyprlayer-server"
  codesign --force --sign "$identity" --options runtime --timestamp "$app"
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
  codesign --force --sign "$identity" --timestamp "$dmg"
  bash "$work/harness/minisign.sh" "$out/hyprlayer-desktop_${version}_aarch64.app.tar.gz"
done
echo "==> done: $work/signed"
