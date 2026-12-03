#!/usr/bin/env bash
# Launch, health-check and tear down a drivable Hyprlayer dev instance. Usage in SKILL.md.
set -euo pipefail

REPO="$(cd "$(dirname "$0")/../../.." && pwd)"
RUNS="${TMPDIR:-/tmp}/hl-verify"
# Tauri's app_config_dir / app_data_dir / app_log_dir for an identifier.
if [ "$(uname)" = Darwin ]; then
  config_dir() { echo "$HOME/Library/Application Support/$1"; }
  data_dir() { echo "$HOME/Library/Application Support/$1"; }
  log_dir() { echo "$HOME/Library/Logs/$1"; }
else
  config_dir() { echo "${XDG_CONFIG_HOME:-$HOME/.config}/$1"; }
  data_dir() { echo "${XDG_DATA_HOME:-$HOME/.local/share}/$1"; }
  log_dir() { echo "${XDG_DATA_HOME:-$HOME/.local/share}/$1/logs"; }
fi
CONTAINER="$REPO/.claude/skills/verify-hyprlayer/container.sh"
# The Mac's containers run on the Linux test host, as container.sh's do.
[ "$(uname)" != Darwin ] || [ -n "${DOCKER_HOST:-}" ] || eval "$("$REPO/scripts/remote-host.sh" env)"
# On Hyprland, a rule per identifier sends only this app's window (class Hyprlayer-Debug-<suffix>) to a silent workspace.
hypr_rule() {
  [ -n "${HYPRLAND_INSTANCE_SIGNATURE:-}" ] && command -v hyprctl >/dev/null || return 0
  if [ "$2" = on ]; then
    hyprctl eval "hl.window_rule({ name = \"$1\", match = { class = \"^Hyprlayer-Debug-$1\$\" }, workspace = \"name:$1 silent\", no_initial_focus = true, render_unfocused = true })" >/dev/null
  else
    hyprctl eval "hl.window_rule({ name = \"$1\", enabled = false })" >/dev/null
  fi
}

die() { echo "verify: $*" >&2; exit 1; }

# The shell exports the release profile's dirs, and a nested Claude session's vars leak into agents:
# CLAUDE_CODE_CHILD_SESSION turns transcript saving off. Named, so a user's provider and auth vars stay.
CLEAN_ENV=(env -u HYPRLAYER_APP_DATA_DIR -u HYPRLAYER_APP_CONFIG_DIR -u HYPRLAYER_APP_LOG_DIR
  -u HYPRLAYER_AGENT_TOKEN -u HYPRLAYER_SOCKET -u HYPRLAYER_WORKSTREAM_ID
  -u HYPRLAYER_TERMINAL_ID -u HYPRLAYER_SESSION_ID -u CLAUDECODE -u CLAUDE_CODE_ENTRYPOINT
  -u CLAUDE_CODE_CHILD_SESSION -u CLAUDE_CODE_SESSION_ID -u CLAUDE_CODE_SESSION_ATTENDED
  -u CLAUDE_CODE_MESSAGING_SOCKET -u CLAUDE_CODE_MESSAGING_TOKEN -u CLAUDE_CODE_EXECPATH
  -u CLAUDE_CODE_CHILD_NOTES_DIR -u CLAUDE_PID -u CLAUDE_EFFORT -u AI_AGENT)
clean_env() { "${CLEAN_ENV[@]}" "$@"; }

bridge_port() { echo "$(($1 + 7800))"; }

reserve_ports() {
  local run=$1 p
  mkdir -p "$RUNS/ports"
  for p in $(seq 1431 1449); do
    [ -z "$(listener_pid "$p")" ] && [ -z "$(listener_pid "$(bridge_port "$p")")" ] || continue
    if ln -sn "$run" "$RUNS/ports/$p" 2>/dev/null; then
      echo "$p"
      return
    fi
  done
  die "no free Vite and bridge port pair"
}

release_ports() {
  local run=$1 slot="$RUNS/ports/$2"
  if [ "$(readlink "$slot" 2>/dev/null)" = "$run" ]; then
    rm -- "$slot"
  fi
}

listener_pid() { lsof -nP -t -iTCP:"$1" -sTCP:LISTEN 2>/dev/null | head -1; }

descendants() {
  local kids
  kids=$(ps -axo pid=,ppid= | awk -v p="$1" '$2==p {print $1}')
  for k in $kids; do echo "$k"; descendants "$k"; done
}

# Linux puts the socket at $XDG_RUNTIME_DIR/hyprlayer/<hash>.sock (crates/hyprlayer-server/src/socket.rs),
# so match the profile through the data dir the app hands the server instead.
serves_profile() {
  if [ -r "/proc/$1/environ" ]; then
    tr '\0' '\n' < "/proc/$1/environ" | grep -qx "HYPRLAYER_APP_DATA_DIR=$2"
  else
    lsof -a -p "$1" -U 2>/dev/null | grep -q "$2/hyprlayer.sock"
  fi
}

run_var() { sed -n "s/^$2=//p" "$1/run.env"; }

cmd_launch() {
  local mode="${1:-}" box="${2:-}" owns=0
  case "$mode" in
    isolated|shared) ;;
    container) [ -f "$box/run.env" ] || die "launch container needs a container.sh run dir" ;;
    *) die "launch needs isolated|shared|container <run>" ;;
  esac
  local id run conf port bridge identifier ready="connected to " extra=() seed=''
  if [ "$mode" = shared ]; then
    # Never start .dev: its server would run on this machine. Attach to the user's running one.
    [ -n "$(listener_pid 1430)" ] || die "no .dev instance on :1430; shared only attaches to a running one"
    echo "shared .dev instance already running (vite pid $(listener_pid 1430)); attach on its bridge port, don't launch"
    exit 0
  fi
  if [ "$mode" = isolated ]; then
    # The server runs in a container (plan Decision 27): ssh mode on macOS, a bind-mounted socket on Linux.
    local how=socket; [ "$(uname)" = Darwin ] && how=ssh
    box=$("$CONTAINER" start "$how" | sed -n 's/^run: //p')
    [ -n "$box" ] || die "container.sh start failed"
    owns=1
    "$CONTAINER" sh "$box" 'mkdir -p verify-demo && echo "# demo" > verify-demo/README.md'
  fi
  seed="$(run_var "$box" HHOME)/verify-demo"
  mkdir -p "$RUNS"
  run=$(mktemp -d "$RUNS/verify-XXXXXXXX")
  id="${run##*/}"
  identifier="ai.brightblock.hyprlayer.$id"
  # The app stores resolved paths (/private/var/…), so every path a recipe passes must be canonical.
  run="$(cd "$run" && pwd -P)"
  port=$(reserve_ports "$run")
  bridge=$(bridge_port "$port")
  trap "$(printf 'release_ports %q %q' "$run" "$port")" EXIT
  mkdir -p "$(config_dir "$identifier")"
  if [ "$(run_var "$box" MODE)" = socket ]; then
    printf '{"hosts":[],"active":null,"localProfile":"%s"}\n' "$(run_var "$box" DATA)" > "$(config_dir "$identifier")/hosts.json"
  else
    local name; name=$(run_var "$box" NAME)
    printf '{"hosts":[{"destination":"%s","label":"%s"}],"active":"%s"}\n' "$name" "$name" "$name" > "$(config_dir "$identifier")/hosts.json"
    extra=(HYPRLAYER_SSH="$box/ssh/ssh")
  fi
  extra+=(HYPRLAYER_VERIFY_BRIDGE_PORT="$bridge" HYPRLAYER_EFFECTS=record)
  conf="$run/tauri.verify.conf.json"
  cat > "$conf" <<EOF
{
  "productName": "Hyprlayer Verify",
  "identifier": "$identifier",
  "build": {
    "beforeDevCommand": "pnpm exec vite --port $port --strictPort",
    "devUrl": "http://localhost:$port"
  },
  "app": { "withGlobalTauri": true },
  "bundle": { "externalBin": [] }
}
EOF
  hypr_rule "$id" on
  local evidence="$REPO/target/verify/$id"
  mkdir -p "$evidence"
  # --no-watch: an edit elsewhere in the tree would rebuild and restart the app mid-recipe.
  # exec, with every fd redirected outside the subshell, so a caller's `| tail` isn't held open.
  . "$REPO/scripts/zig.sh"
  hl_zig "$REPO"
  (cd "$REPO" && exec "${CLEAN_ENV[@]}" ${extra[@]+"${extra[@]}"} nohup pnpm exec tauri dev --no-watch --config "$conf") > "$run/dev.log" 2>&1 < /dev/null &
  echo $! > "$run/pid"
  printf 'MODE=%s\nIDENTIFIER=%s\nVITE_PORT=%s\nBRIDGE_PORT=%s\nPID=%s\nEVIDENCE=%s\nSEED=%s\nBOX=%s\nOWNS_BOX=%s\n' \
    "$mode" "$identifier" "$port" "$bridge" "$(cat "$run/pid")" "$evidence" "$seed" "$box" "$owns" > "$run/run.env"
  trap - EXIT
  echo "run dir: $run"
  echo "server: container $(run_var "$box" NAME), run $box; seed $seed (in the container)"
  echo "waiting for the server connection (cold builds take minutes)…"
  local i
  for i in $(seq 1 900); do
    grep -q "$ready" "$run/dev.log" 2>/dev/null && break
    grep -qE "error\[E|ELIFECYCLE|Port [0-9]+ is already in use" "$run/dev.log" 2>/dev/null && { tail -20 "$run/dev.log"; die "launch failed; run: $0 cleanup $run"; }
    kill -0 "$(cat "$run/pid")" 2>/dev/null || { tail -20 "$run/dev.log"; die "tauri dev exited; run: $0 cleanup $run"; }
    sleep 1
  done
  grep -q "$ready" "$run/dev.log" || die "not connected after 15 min; see $run/dev.log"
  cmd_doctor "$run"
}

cmd_doctor() {
  local run="${1:-}" ok=1
  [ -f "$run/run.env" ] || die "doctor needs a run dir from launch"
  local pid port bridge reported_bridge app identifier box name
  pid=$(run_var "$run" PID); port=$(run_var "$run" VITE_PORT); identifier=$(run_var "$run" IDENTIFIER)
  box=$(run_var "$run" BOX); name=$(run_var "$box" NAME)
  bridge=$(run_var "$run" BRIDGE_PORT)
  reported_bridge=$(sed -n "s/.*MCP Bridge plugin initialized.*on [0-9.]*:\([0-9]*\).*/\1/p" "$run/dev.log" | tail -1)
  app=$(descendants "$pid" | while read -r p; do ps -o pid=,args= -p "$p"; done | awk '$2 ~ /target\/debug\/Hyprlayer$/ {print $1}' | head -1 || true)
  check() { if eval "$2"; then echo "ok    $1"; else echo "FAIL  $1"; ok=0; fi; }
  check "tauri dev ($pid) alive" "kill -0 $pid 2>/dev/null"
  check "app binary is this repo's target/debug/Hyprlayer (pid ${app:-none})" "[ -n '$app' ]"
  check "vite owns :$port" "[ -n \"\$(listener_pid $port)\" ]"
  check "bridge :${bridge:-?} owned by the app" "[ -n '$bridge' ] && [ '$reported_bridge' = '$bridge' ] && [ \"\$(listener_pid $bridge)\" = '$app' ]"
  check "app connected to the container's server" "grep -q 'connected to ' '$run/dev.log'"
  check "container $name runs" "[ \"\$(docker inspect -f '{{.State.Running}}' $name 2>/dev/null)\" = true ]"
  own=$(pgrep -f "hyprlayer-server serve" | while read -r s; do serves_profile "$s" "$(data_dir "$identifier")" && echo "$s"; done | head -1 || true)
  check "app spawned no server of its own" "[ -z '$own' ]"
  echo "build: $(git -C "$REPO" rev-parse --short HEAD)$(git -C "$REPO" diff --quiet || echo '+dirty')  bridge port: ${bridge:-unknown}  evidence: $(run_var "$run" EVIDENCE)"
  [ "$ok" = 1 ] || exit 1
}

cmd_cleanup() {
  local run="${1:-}"
  [ -f "$run/run.env" ] || die "cleanup needs a run dir from launch"
  local pid identifier evidence
  pid=$(run_var "$run" PID); identifier=$(run_var "$run" IDENTIFIER)
  evidence=$(run_var "$run" EVIDENCE)
  local tree; tree="$(descendants "$pid") $pid"
  kill -TERM $tree 2>/dev/null || true
  sleep 3
  kill -KILL $tree 2>/dev/null || true
  case "$identifier" in
    ai.brightblock.hyprlayer.verify-*)
      rm -rf "$(config_dir "$identifier")" "$(data_dir "$identifier")" "$(log_dir "$identifier")" ;;
  esac
  hypr_rule "${identifier##*.}" off
  cp "$run/dev.log" "$evidence/dev.log" 2>/dev/null || true
  # The container this launch started goes too; one another launch shares stays.
  [ "$(run_var "$run" OWNS_BOX)" != 1 ] || "$CONTAINER" stop "$(run_var "$run" BOX)"
  release_ports "$run" "$(run_var "$run" VITE_PORT)"
  rm -rf "$run"
  echo "cleaned $identifier; evidence kept at $evidence"
}

case "${1:-}" in
  launch) shift; cmd_launch "$@" ;;
  doctor) shift; cmd_doctor "$@" ;;
  cleanup) shift; cmd_cleanup "$@" ;;
  *) echo "usage: $0 launch isolated|shared|container <run> | doctor <run-dir> | cleanup <run-dir>" >&2; exit 2 ;;
esac
