#!/usr/bin/env bash
# A private headless sway per run, so the GPUI client draws off the user's screen at a real scale.
# usage: sway.sh start <run> | env <run> | scale <run> <factor> | shot <run> <file.png> | stop <run>
# start writes <run>/sway.env; launch the client with `eval "$(sway.sh env <run>)"` in front of
# container.sh attach's printed command. shot grabs the client's window (pid in <run>/client.pid)
# at the output's current scale.
set -euo pipefail
die() { echo "sway.sh: $*" >&2; exit 1; }
cmd=${1:-}
R=${2:-}
[ -d "$R" ] || die "not a run dir: $R"
S=$R/sway.env

load() {
  [ -f "$S" ] || die "no sway for $R: run start first"
  # shellcheck disable=SC1090
  . "$S"
}
msg() { swaymsg -s "$SWAYSOCK" "$@"; }

start() {
  [ ! -f "$S" ] || die "$R already has a sway ($S)"
  command -v sway > /dev/null && command -v grim > /dev/null || die "needs sway and grim"
  local rt=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}
  # Short: a Unix socket path past 108 bytes doesn't bind, and sway exits.
  local sock=$rt/hlv-${R##*-}.sock dir=$R/sway
  mkdir -p "$dir"
  cat > "$dir/config" << EOF
output HEADLESS-1 mode --custom ${SWAY_MODE:-2880x1800@60Hz} scale 1
for_window [app_id=".*"] floating enable, move position 0 0
exec printenv WAYLAND_DISPLAY > $dir/display
EOF
  env -u HYPRLAND_INSTANCE_SIGNATURE -u DISPLAY -u WAYLAND_DISPLAY \
    WLR_BACKENDS=headless WLR_LIBINPUT_NO_DEVICES=1 SWAYSOCK="$sock" \
    setsid sway --unsupported-gpu -c "$dir/config" > "$dir/sway.log" 2>&1 < /dev/null &
  local pid=$!
  for _ in $(seq 1 100); do
    [ -s "$dir/display" ] && break
    kill -0 "$pid" 2> /dev/null || { cat "$dir/sway.log" >&2; die "sway exited"; }
    sleep 0.1
  done
  [ -s "$dir/display" ] || die "sway never reported its display"
  printf 'SWAY_PID=%s\nSWAYSOCK=%s\nSWAY_DISPLAY=%s\n' "$pid" "$sock" "$(cat "$dir/display")" > "$S"
  echo "sway $pid on $(cat "$dir/display")"
}

case "$cmd" in
  start) start ;;
  env)
    load
    # No Hyprland: container.sh adds no window rule, and the client never reaches the user's compositor.
    echo "unset HYPRLAND_INSTANCE_SIGNATURE DISPLAY; export WAYLAND_DISPLAY=$SWAY_DISPLAY SWAYSOCK=$SWAYSOCK"
    ;;
  scale)
    load
    msg output HEADLESS-1 scale "${3:?scale needs a factor}" > /dev/null
    msg -t get_outputs | jq -r '.[] | "\(.name) scale \(.scale)"'
    ;;
  shot)
    load
    out=${3:?shot needs a file}
    pid=$(cat "$R/client.pid" 2> /dev/null) || die "no $R/client.pid"
    geo=$(msg -t get_tree | jq -r --argjson p "$pid" \
      '.. | objects | select(.pid? == $p and .rect?) | .rect | "\(.x),\(.y) \(.width)x\(.height)"' | head -1)
    [ -n "$geo" ] || die "no window for pid $pid"
    factor=$(msg -t get_outputs | jq -r '.[0].scale')
    # At 2x a 2880x1800 output is 1440x900 logical: a window past it would be captured cut off.
    fits=$(msg -t get_outputs | jq -r --arg g "$geo" '.[0].rect as $o | ($g | capture("(?<x>[0-9-]+),(?<y>[0-9-]+) (?<w>[0-9]+)x(?<h>[0-9]+)") | map_values(tonumber))
      | (.x >= $o.x and .y >= $o.y and .x + .w <= $o.x + $o.width and .y + .h <= $o.y + $o.height)')
    [ "$fits" = true ] || die "the window ($geo) doesn't fit the output at ${factor}x: drive {\"op\":\"resize\"} smaller or raise SWAY_MODE"
    WAYLAND_DISPLAY=$SWAY_DISPLAY grim -s "$factor" -g "$geo" "$out"
    echo "$out $geo at ${factor}x"
    ;;
  stop)
    [ -f "$S" ] || exit 0
    load
    if kill -0 "$SWAY_PID" 2> /dev/null && grep -q sway "/proc/$SWAY_PID/comm"; then
      kill "$SWAY_PID"
      for _ in $(seq 1 50); do kill -0 "$SWAY_PID" 2> /dev/null || break; sleep 0.1; done
    fi
    rm -f "$SWAYSOCK" "$S"
    echo "stopped sway $SWAY_PID"
    ;;
  *) die "usage: sway.sh start|env|scale|shot|stop <run> ..." ;;
esac
