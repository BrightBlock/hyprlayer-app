#!/usr/bin/env bash
# Builds what a perf run needs: the release server, the fixture, and the GPUI desktop with the probe.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT"
. scripts/zig.sh
hl_zig "$ROOT"
TARGET="${CARGO_TARGET_DIR:-$ROOT/target}"

cargo build --release -p hyprlayer-server --bin hyprlayer-server
cargo build --release -p hyprlayer-e2e --bin perf_fixture
cargo build --release -p hyprlayer-desktop --features perf-probe
ls -la "$TARGET/release/hyprlayer-native" "$TARGET/release/perf_fixture" "$TARGET/release/hyprlayer-server"
