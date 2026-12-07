#!/usr/bin/env bash
# Does the GPUI client draw at the monitor's refresh rate? One 20 s scroll pass on a dedicated
# workspace. The window is kept off the user's workspaces by a class rule and gets frame callbacks
# only while someone views that workspace, so the run waits until DP-2 shows it.
# Env: PERF_WS (default 9), PERF_MONITOR (default DP-2). Prints the workspace to switch to.
set -uo pipefail
DIR="$(cd "$(dirname "$0")" && pwd)"
WS="${PERF_WS:-9}"
MON="${PERF_MONITOR:-DP-2}"
export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
export HYPRLAND_INSTANCE_SIGNATURE="${HYPRLAND_INSTANCE_SIGNATURE:-$(ls -t "$XDG_RUNTIME_DIR/hypr" | head -1)}"
RULE=perf-refresh
cleanup() {
  hyprctl eval "hl.window_rule({ name = \"$RULE\", enabled = false })" >/dev/null 2>&1 || true
  [ -n "${WATCH:-}" ] && kill "$WATCH" 2>/dev/null || true
}
trap cleanup EXIT

hyprctl eval "hl.window_rule({ name = \"$RULE\", match = { class = \"^Hyprlayer-Debug-perf\$\" }, workspace = \"$WS silent\", no_initial_focus = true, render_unfocused = true })" >/dev/null
OUT="${PERF_OUT:-$DIR/../../target/perf}"
GO="$OUT/refresh/gpui/1"
mkdir -p "$GO"
rm -f "$GO/go"
(
  until hyprctl monitors -j | node -e 'const m=JSON.parse(require("fs").readFileSync(0,"utf8")).find(m=>m.name===process.argv[1]);process.exit(m&&m.activeWorkspace.id===Number(process.argv[2])?0:1)' "$MON" "$WS"; do sleep 1; done
  sleep 2
  touch "$GO/go"
) &
WATCH=$!
echo "[refresh] ready: switch $MON to workspace $WS; the pass starts when it is shown and takes about 30 s" >&2
PERF_KEEP_ANIMATIONS=1 PERF_CLIENT=gpui PERF_RUNS=1 PERF_OUT="$OUT/refresh" PERF_SCENARIO="$DIR/scenarios/refresh.json" "$DIR/run-linux.sh"
