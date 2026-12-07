#!/usr/bin/env bash
# The desktop release gate's Rust half: format, clippy and tests for the GPUI client's crates, the packaged
# build, the GPUI E2E tier, and the Tauri release gate's Rust tests, since a desktop release also publishes the
# server. scripts/desktop/release.sh runs it on the Linux test host from macOS.
set -euo pipefail

cd "$(dirname "$0")/../.."
. scripts/zig.sh
hl_zig "$PWD"
step() { local start=$SECONDS; "$@"; echo "  ⏱ $*: $((SECONDS - start))s"; }

CRATES=(-p hyprlayer-client -p hyprlayer-ui -p hyprlayer-desktop)
step cargo fmt --all --check
step cargo clippy "${CRATES[@]}" --all-targets -- -D warnings
# Everything but the GPUI crates, container tier included.
step bash scripts/gate-tests.sh
step cargo nextest run "${CRATES[@]}"
step cargo check -p hyprlayer-desktop --features packaged
# The server gate-tests.sh staged. Not `e2e.sh server`, which needs git: the test host's synced tree has no .git.
HYPRLAYER_E2E_SERVER_BIN="$PWD/src-tauri/binaries/hyprlayer-server-$(rustc -vV | sed -n 's/^host: //p')"
export HYPRLAYER_E2E_SERVER_BIN
step cargo nextest run -p hyprlayer-e2e --features gpui -E 'binary_id(hyprlayer-e2e::gpui_*)'
