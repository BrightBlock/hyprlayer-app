#!/usr/bin/env bash
# Runs a command inside a private headless sway, so perf windows never reach the logged-in screen.
# Env: PERF_MODE (default 2560x1440@60Hz), PERF_ACTIVE=1 to give the window focus (needs wtype).
#   Home with its hub pulsing: PERF_ACTIVE=1 PERF_DOCS=200 PERF_SCENARIO=$PWD/scripts/perf/scenarios/home.json ...
#   scripts/perf/headless.sh env PERF_CLIENT=gpui scripts/perf/run-linux.sh
set -euo pipefail
export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
MODE="${PERF_MODE:-2560x1440@60Hz}"
DIR="$(mktemp -d)"
cat >"$DIR/config" <<EOF
output HEADLESS-1 mode --custom $MODE
for_window [app_id=".*"] floating enable, move position 0 0
exec printenv WAYLAND_DISPLAY > $DIR/display
EOF
env -u HYPRLAND_INSTANCE_SIGNATURE -u DISPLAY -u WAYLAND_DISPLAY \
  WLR_BACKENDS=headless WLR_LIBINPUT_NO_DEVICES=1 SWAYSOCK="$DIR/sway.sock" \
  sway --unsupported-gpu -c "$DIR/config" >"$DIR/sway.log" 2>&1 &
SWAY=$!
trap 'kill "$SWAY" 2>/dev/null || true; wait "$SWAY" 2>/dev/null || true; rm -rf "$DIR"' EXIT
for _ in $(seq 1 100); do
  [ -s "$DIR/display" ] && break
  kill -0 "$SWAY" 2>/dev/null || { cat "$DIR/sway.log" >&2; exit 1; }
  sleep 0.1
done
export WAYLAND_DISPLAY="$(cat "$DIR/display")" PERF_NO_HYPR=1
unset HYPRLAND_INSTANCE_SIGNATURE DISPLAY
echo "[headless] $WAYLAND_DISPLAY at $MODE" >&2
# Headless sway activates no window without a keyboard, and Home's animations pause while inactive.
if [ "${PERF_ACTIVE:-}" = 1 ]; then
  wtype -s 3600000 -k Shift_L &
  KEYBOARD=$!
  trap 'kill "$KEYBOARD" "$SWAY" 2>/dev/null || true; wait "$SWAY" 2>/dev/null || true; rm -rf "$DIR"' EXIT
fi
"$@"
