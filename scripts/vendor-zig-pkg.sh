#!/usr/bin/env bash
# Refreshes vendor/zig-pkg: the Zig packages a cold lib-vt build of vendor/libghostty-vt fetches.
# Rerun after updating vendor/libghostty-vt; scripts/zig.sh seeds Zig's cache from them.
set -euo pipefail

root=$(git -C "$(dirname "$0")" rev-parse --show-toplevel)
. "$root/scripts/zig.sh"
work=$(mktemp -d)
trap 'rm -rf "${work:?}"' EXIT
# A throwaway cache for hl_zig's seeding, so packages the vendored source no longer needs drop out.
ZIG_GLOBAL_CACHE_DIR=$work/seed hl_zig "$root"
export ZIG_GLOBAL_CACHE_DIR=$work/cache
rsync -a --exclude zig-pkg --exclude .zig-cache --exclude zig-out "$root/vendor/libghostty-vt/" "$work/src/"
# The fetch runs before compilation, so a target whose compile fails here (msvc has no SDK) still lists its packages.
for target in x86_64-linux-gnu aarch64-linux-gnu aarch64-macos x86_64-windows-msvc; do
  (cd "$work/src" && zig build --prefix "$work/out" --cache-dir "$work/local" -Demit-lib-vt \
    -Doptimize=ReleaseFast -Dtarget="$target" -Demit-xcframework=false >"$work/$target.log" 2>&1) || true
  if grep -q 'unable to \(connect\|fetch\)\|error: .*fetch' "$work/$target.log"; then cat "$work/$target.log" >&2; exit 1; fi
done
rm -rf "${root:?}/vendor/zig-pkg"
mkdir -p "$root/vendor/zig-pkg"
cp "$ZIG_GLOBAL_CACHE_DIR"/p/*.tar.gz "$root/vendor/zig-pkg/"
ls "$root/vendor/zig-pkg"
