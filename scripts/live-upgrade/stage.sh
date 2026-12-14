#!/usr/bin/env bash
# The staging channel.
#   stage.sh serve                     start the server and the reverse tunnels to both test machines
#   stage.sh stop                      stop them
#   stage.sh fetch-mac <variant>…      pull what sign-mac.sh made on the Mac
#   stage.sh fetch-release <v093|v094>… download released Tauri binaries from GitHub releases
#   stage.sh publish <latest|rc> <variant>|none
#   stage.sh status                    what is served, and the last requests
set -euo pipefail
. "$(dirname "$0")/lib.sh"

SERVE="$LIVE_ROOT/serve"
RUN="$LIVE_ROOT/run"
mkdir -p "$SERVE" "$RUN"

running() { [[ -f $RUN/$1.pid ]] && kill -0 "$(cat "$RUN/$1.pid")" 2>/dev/null; }
start() {
  local name=$1
  shift
  running "$name" && return
  setsid "$@" >>"$RUN/$name.log" 2>&1 </dev/null &
  echo $! >"$RUN/$name.pid"
}

case ${1:-} in
  serve)
    start http node "$LIVE_DIR/serve.mjs" "$SERVE" "$LIVE_PORT"
    mapfile -t opts < <(live_ssh_opts)
    win_up
    for host in mac win; do
      # Its own connection: a forward added to a shared one would outlive `stage.sh stop`.
      # Reconnects: a new connection to a VM sometimes drops during key exchange.
      start "tunnel-$host" bash -c 'while :; do "$@"; echo "tunnel closed ($?), reconnecting"; sleep 5; done' tunnel \
        ssh "${opts[@]}" -o ControlMaster=no -o ControlPath=none -o ExitOnForwardFailure=yes \
        -o ServerAliveInterval=30 -N -R "$LIVE_PORT:127.0.0.1:$LIVE_PORT" "hl-live-$host"
    done
    printf x >"$SERVE/probe"
    say "waiting for both tunnels"
    for i in $(seq 30); do
      mac_ssh "curl -fsS -o /dev/null $LIVE_BASE/probe" 2>/dev/null && win_ssh "curl.exe -fsS -o NUL $LIVE_BASE/probe" 2>/dev/null && break
      ((i < 30)) || die "a test machine cannot reach the staging server: see $RUN/tunnel-*.log"
      sleep 5
    done
    for name in http tunnel-mac tunnel-win; do
      running "$name" && say "$name up" || { tail -n3 "$RUN/$name.log" >&2; die "$name did not start"; }
    done
    ;;
  stop)
    for name in tunnel-mac tunnel-win http; do
      # setsid made each a group leader, so the group takes the loop and its ssh.
      if running "$name"; then kill -- "-$(cat "$RUN/$name.pid")" && say "$name stopped"; fi
      rm -f "$RUN/$name.pid"
    done
    ;;
  fetch-mac)
    shift
    for variant; do
      mkdir -p "$LIVE_ARTIFACTS/mac/$variant"
      version="$(live_version "$variant")"
      stem="hyprlayer-desktop_${version}_aarch64"
      for file in "$stem.app.tar.gz" "$stem.app.tar.gz.sig" "$stem.dmg"; do
        mac_scp "hl-live-mac:$LIVE_MAC_WORK/signed/$variant/$file" "$LIVE_ARTIFACTS/mac/$variant/"
      done
    done
    ;;
  fetch-release)
    shift
    for variant; do
      [[ $(live_kind "$variant") == tauri ]] || die "fetch-release is for released Tauri variants (v093, v094), not $variant"
      tag="v$(live_version "$variant")"
      mkdir -p "$LIVE_ARTIFACTS/mac/$variant" "$LIVE_ARTIFACTS/win/$variant"
      gh release download "$tag" -R BrightBlock/hyprlayer-app -D "$LIVE_ARTIFACTS/mac/$variant" --clobber \
        -p '*.dmg' -p '*.app.tar.gz' -p '*.app.tar.gz.sig'
      gh release download "$tag" -R BrightBlock/hyprlayer-app -D "$LIVE_ARTIFACTS/win/$variant" --clobber \
        -p '*-setup.exe' -p '*-setup.exe.sig'
      mac_ssh "mkdir -p $LIVE_MAC_WORK/signed/$variant"
      mac_scp "$LIVE_ARTIFACTS/mac/$variant/"*.dmg "hl-live-mac:$LIVE_MAC_WORK/signed/$variant/"
      say "fetched released $tag for $variant"
    done
    ;;
  publish)
    channel=${2:?latest or rc}
    variant=${3:?variant or none}
    [[ $channel == latest || $channel == rc ]] || die "channel is latest or rc"
    if [[ $variant == none ]]; then
      rm -f "$SERVE/$channel.json"
      exit
    fi
    shopt -s nullglob
    mac=("$LIVE_ARTIFACTS/mac/$variant"/*.app.tar.gz)
    win=("$LIVE_ARTIFACTS/win/$variant"/*-setup.exe)
    ((${#mac[@]} + ${#win[@]})) || die "no artifacts for $variant: build it first"
    node "$LIVE_DIR/manifest.mjs" "$SERVE" "$LIVE_BASE" "$channel" "$(live_version "$variant")" "${mac[0]:--}" "${win[0]:--}"
    say "$channel.json → $(live_version "$variant") (mac: ${#mac[@]}, windows: ${#win[@]})"
    ;;
  status)
    for channel in latest rc; do
      printf '%s.json: ' "$channel"
      node -e 'try{const m=JSON.parse(require("fs").readFileSync(process.argv[1]));console.log(m.version,Object.keys(m.platforms).join(" "))}catch{console.log("none")}' "$SERVE/$channel.json"
    done
    tail -n "${2:-20}" "$RUN/http.log" 2>/dev/null || true
    ;;
  *) sed -n '2,7p' "$0" >&2; exit 2 ;;
esac
