#!/usr/bin/env bash
# On the Mac: compile.sh gpui <variant> <version> <gpui features>. Builds ../src into ../unsigned/<variant>.
set -euo pipefail

kind=$1 variant=$2 version=$3 features=$4
[[ $kind == gpui ]] || { echo "only GPUI variants build from source; fetch released Tauri binaries with stage.sh fetch-release" >&2; exit 2; }
work="$(cd "$(dirname "$0")/.." && pwd)"
out="$work/unsigned/$variant"
export CARGO_TARGET_DIR="$work/target" CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-8}"
cd "$work/src"
rm -rf "$out"
mkdir -p "$out"

cargo xtask build-macos --features "$features" --adhoc --out "$out/build"
ditto "$out/build/Hyprlayer.app" "$out/Hyprlayer.app"
rm -rf "$out/build"
# Under the system bash 3.2, render.sh quotes every plist value, and codesign then leaves the binary ad hoc.
if grep -q '<string>"' "$out/Hyprlayer.app/Contents/Info.plist"; then echo "Info.plist has quoted values; build with bash 5" >&2; exit 1; fi
built="$(defaults read "$out/Hyprlayer.app/Contents/Info.plist" CFBundleShortVersionString)"
[[ $built == "$version" ]] || { echo "built $built, wanted $version" >&2; exit 1; }
echo "$variant $version: $out/Hyprlayer.app"
