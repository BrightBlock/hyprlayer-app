#!/usr/bin/env bash
# The Tauri release gate's Rust half (scripts/release.sh): gate-tests.sh, then the Tauri crate's bindings export alone,
# so release.sh can check src/lib/bindings.ts for drift. One locked run: no other gate starts between the two.
# --dry-run stops after gate-tests.sh's dry run.
set -euo pipefail

[[ ${HL_GATE_LOCKED:-} == 1 ]] || HL_GATE_LOCKED=1 exec perl "$(dirname "$0")/gate-lock.pl" run bash "$0" "$@"
cd "$(dirname "$0")/.."
step() { local start=$SECONDS; "$@"; echo "  ⏱ $*: $((SECONDS - start))s"; }
step bash scripts/gate-tests.sh "$@"
[[ ${1:-} != --dry-run ]] || exit 0
. scripts/zig.sh
hl_zig "$PWD"
# tauri-build refuses to compile the app without the externalBin sidecar, and
# src-tauri/binaries/ is gitignored, so a clean checkout has none.
step node scripts/build-server-sidecar.mjs --debug
step cargo test -p hyprlayer-app --lib -- --exact tests::typescript_bindings_export
