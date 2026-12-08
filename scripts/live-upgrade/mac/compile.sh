#!/usr/bin/env bash
# On the Mac: compile.sh <tauri|gpui> <variant> <version> <gpui features>. Builds ../src into ../unsigned/<variant>.
set -euo pipefail

kind=$1 variant=$2 version=$3 features=$4
work="$(cd "$(dirname "$0")/.." && pwd)"
out="$work/unsigned/$variant"
export CARGO_TARGET_DIR="$work/target" CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-8}"
cd "$work/src"
rm -rf "$out"
mkdir -p "$out"

if [[ $kind == tauri ]]; then
  . scripts/zig.sh
  hl_zig "$PWD"
  pnpm install --frozen-lockfile
  pnpm tauri build --target aarch64-apple-darwin --bundles app
  ditto "$CARGO_TARGET_DIR/aarch64-apple-darwin/release/bundle/macos/Hyprlayer.app" "$out/Hyprlayer.app"
else
  scripts/desktop/build-macos.sh --features "$features" --adhoc --out "$out/build"
  ditto "$out/build/Hyprlayer.app" "$out/Hyprlayer.app"
  rm -rf "$out/build"
fi
# Under the system bash 3.2, render.sh quotes every plist value, and codesign then leaves the binary ad hoc.
if grep -q '<string>"' "$out/Hyprlayer.app/Contents/Info.plist"; then echo "Info.plist has quoted values; build with bash 5" >&2; exit 1; fi
built="$(defaults read "$out/Hyprlayer.app/Contents/Info.plist" CFBundleShortVersionString)"
[[ $built == "$version" ]] || { echo "built $built, wanted $version" >&2; exit 1; }
echo "$variant $version: $out/Hyprlayer.app"
