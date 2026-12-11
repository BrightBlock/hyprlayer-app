#!/usr/bin/env bash
# The desktop release gate's Rust half: format, clippy and tests for the GPUI client's crates, the packaged
# build, the GPUI E2E tier, and scripts/gate-tests.sh's server tests, since a desktop release also publishes the
# server. Tauri stays out. scripts/desktop/release.sh runs it on the Linux test host from macOS.
set -euo pipefail

[[ ${HL_GATE_LOCKED:-} == 1 ]] || HL_GATE_LOCKED=1 exec perl "$(dirname "$0")/../gate-lock.pl" run bash "$0" "$@"
cd "$(dirname "$0")/../.."
. scripts/zig.sh
hl_zig "$PWD"
step() { local start=$SECONDS; "$@"; echo "  ⏱ $*: $((SECONDS - start))s"; }

CRATES=(-p hyprlayer-client -p hyprlayer-ui -p hyprlayer-desktop)
step cargo fmt --all --check
step cargo clippy "${CRATES[@]}" --all-targets -- -D warnings
# The server's crates, container tier included; it builds the server the GPUI E2E tier below runs.
step bash scripts/gate-tests.sh
step cargo nextest run "${CRATES[@]}"
step cargo check -p hyprlayer-desktop --features packaged
# The server gate-tests.sh built. Not `e2e.sh server`, which needs git: the test host's synced tree has no .git.
HYPRLAYER_E2E_SERVER_BIN="$(cd "${CARGO_TARGET_DIR:-target}" && pwd)/gate/hyprlayer-server"
export HYPRLAYER_E2E_SERVER_BIN
step cargo nextest run -p hyprlayer-e2e --features gpui -E 'binary_id(hyprlayer-e2e::gpui_*)'
