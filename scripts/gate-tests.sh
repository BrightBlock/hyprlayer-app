#!/usr/bin/env bash
# The release gate's Rust half: one cargo nextest run with local and container E2E, and the library targets, for the
# server's crates. Tauri (hyprlayer-app) and the GPUI crates stay out: Tauri is retired, and scripts/desktop/gate.sh
# tests GPUI after this (ADR-0013). release.sh runs it on the Linux test host from macOS (GATE_HOST=local runs it here).
# --dry-run takes the host's gate lock, prints the package set and stops.
set -euo pipefail

[[ ${HL_GATE_LOCKED:-} == 1 ]] || HL_GATE_LOCKED=1 exec perl "$(dirname "$0")/gate-lock.pl" run bash "$0" "$@"
cd "$(dirname "$0")/.."
EXCLUDED=(hyprlayer-app hyprlayer-ui hyprlayer-desktop xtask)
WORKSPACE=(--workspace "${EXCLUDED[@]/#/--exclude=}")
if [[ ${1:-} == --dry-run ]]; then
  echo "gate packages (cargo nextest run ${WORKSPACE[*]}):"
  cargo metadata --no-deps --format-version 1 | node -e '
    const skip = new Set(process.argv.slice(1));
    const { packages } = JSON.parse(require("fs").readFileSync(0, "utf8"));
    for (const { name } of packages) if (!skip.has(name)) console.log("  " + name);' "${EXCLUDED[@]}"
  exit 0
fi
. scripts/zig.sh
hl_zig "$PWD"
# The container E2E tier reaches a Linux host over real SSH, the path remote
# users take; check for Docker before the long steps rather than after.
if ! docker info >/dev/null 2>&1; then
  echo "✗ Docker is not running — the E2E container tier needs it. Start Docker and re-run."
  exit 1
fi
# Checked here because nextest's own floor (.config/nextest.toml) only bites after the server build.
NEXTEST_MIN="$(sed -n 's/^nextest-version = { required = "\(.*\)" }$/\1/p' .config/nextest.toml)"
[[ -n "$NEXTEST_MIN" ]] || { echo "✗ .config/nextest.toml has no nextest-version"; exit 1; }
NEXTEST_HAVE="$(cargo nextest --version 2>/dev/null | sed -n '1s/^cargo-nextest \([0-9.]*\).*/\1/p' || true)"
if [[ -z "$NEXTEST_HAVE" ]] || ! printf '%s\n%s\n' "$NEXTEST_MIN" "$NEXTEST_HAVE" | sort -V -C; then
  echo "✗ the gate runs tests with cargo-nextest ${NEXTEST_MIN}+ (found: ${NEXTEST_HAVE:-none})."
  echo "  brew install cargo-nextest   (or: cargo install --locked cargo-nextest)"
  exit 1
fi
step() { local start=$SECONDS; "$@"; echo "  ⏱ $*: $((SECONDS - start))s"; }
# shared_terminal_screen renders with @xterm/headless, and the test host's synced tree has no node_modules.
step pnpm install --frozen-lockfile --silent
# Copied out of target/debug: the test build relinks that one with the workspace's features.
# scripts/desktop/gate.sh runs the GPUI E2E tier against this copy too.
step cargo build -p hyprlayer-server
# Absolute: a relative CARGO_TARGET_DIR would break once the E2E tests run the server from their sandboxes.
TARGET="$(cd "${CARGO_TARGET_DIR:-target}" && pwd)"
mkdir -p "$TARGET/gate"
cp "$TARGET/debug/hyprlayer-server" "$TARGET/gate/hyprlayer-server.tmp"
mv -f "$TARGET/gate/hyprlayer-server.tmp" "$TARGET/gate/hyprlayer-server"
export HYPRLAYER_E2E_SERVER_BIN="$TARGET/gate/hyprlayer-server"
# Core's ignored smoke, migration and watcher tests and Linux's screen baseline stay out; nextest can't filter on #[ignore].
GATE_FILTER='not (binary_id(hyprlayer-core::claude_driver_smoke) | binary_id(hyprlayer-core::codex_driver_smoke) | binary_id(hyprlayer-core::opencode_driver_smoke) | binary_id(hyprlayer-core::orphan_reap_real_server) | binary_id(hyprlayer-core::real_machine_smoke) | (binary_id(hyprlayer-e2e::shared_terminal_screen) & test(=baseline::shared_terminal_screen_baseline)) | (binary_id(hyprlayer-core) & test(/(backfills_a_copied_profile|reaches_latest_on_a_copied_profile|watches_external_git_dir_and_fires_on_index_write|reading_the_git_index_does_not_fire|reading_a_watched_file_does_not_fire_the_callback|an_append_under_a_new_run_directory_fires_the_callback)$/)))'
step cargo nextest run "${WORKSPACE[@]}" --profile gate --run-ignored all -E "$GATE_FILTER" --no-run   # build, timed on its own
# `<binary-id> <test>` for each test a `cargo nextest list -T json` run matched.
matching() {
  node -e '
    const j = JSON.parse(require("fs").readFileSync(0, "utf8"));
    for (const [id, s] of Object.entries(j["rust-suites"]))
      for (const [n, t] of Object.entries(s.testcases))
        if (t["filter-match"].status === "matches") console.log(id + " " + n);' | LC_ALL=C sort
}
IGNORED="$(cargo nextest list "${WORKSPACE[@]}" --run-ignored only -E "$GATE_FILTER" -T json | matching)"
EXPECTED=$'hyprlayer-client::remote_login_shell a_fish_login_shell_runs_every_remote_script\nhyprlayer-client::ssh_sign_in ssh_sign_in\nhyprlayer-e2e::pr_lifecycle pr_lifecycle\nhyprlayer-e2e::remote_host remote_host\nhyprlayer-e2e::remote_provider_auth remote_provider_auth\nhyprlayer-e2e::remote_slow_start remote_slow_start\nhyprlayer-e2e::server_memory remote_server_memory'
if [[ "$IGNORED" != "$EXPECTED" ]]; then
  echo "✗ the gate filter admits a different set of ignored tests:"; echo "$IGNORED"
  echo "  update GATE_FILTER or EXPECTED in scripts/release.sh"
  exit 1
fi
# It excludes whole binaries, so a test added to one without #[ignore] would silently skip the gate.
DROPPED="$(cargo nextest list "${WORKSPACE[@]}" -E "not ($GATE_FILTER)" -T json | matching)"
if [[ -n "$DROPPED" ]]; then
  echo "✗ the gate filter drops tests that aren't ignored:"; echo "$DROPPED"
  echo "  narrow GATE_FILTER in scripts/release.sh"
  exit 1
fi
step cargo nextest run "${WORKSPACE[@]}" --profile gate --run-ignored all -E "$GATE_FILTER"
step cargo check -p hyprlayer-models -p hyprlayer-core -p hyprlayer-proto   # specta-less: the app enables it, embedders don't
