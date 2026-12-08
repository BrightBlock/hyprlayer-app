#!/usr/bin/env bash
# On the Mac, over ssh (mac.sh). The test app lives wholly under $HOME/.cache/hl-run/lu-home, which is its
# HOME: the user's own /Applications app, profile and server are never read or written, and processes are
# only ever matched by that path.
set -euo pipefail

verb=$1
shift
work="$(cd "$(dirname "$0")/.." && pwd)"
test_home="$HOME/.cache/hl-run/lu-home"
app="$test_home/Applications/Hyprlayer.app"
config="$test_home/Library/Application Support/ai.brightblock.hyprlayer"
logs="$test_home/Library/Logs/ai.brightblock.hyprlayer"

ours() { ps -axo pid=,command= | awk -v root="$test_home/" 'index($0, root) { print $1 }'; }
app_pids() { ps -axo pid=,command= | awk -v exe="$app/Contents/MacOS/Hyprlayer" 'index($0, exe) && !index($0, "hyprlayer-server") { print $1 }'; }
server_pids() { ps -axo pid=,command= | awk -v root="$test_home/" 'index($0, root) && index($0, "hyprlayer-server") && ($0 ~ /hyprlayer-server( serve)?$/) { print $1 }'; }
server() {
  HOME="$test_home" HYPRLAYER_APP_CONFIG_DIR="$config" HYPRLAYER_APP_DATA_DIR="$config" HYPRLAYER_APP_LOG_DIR="$logs" \
    "$app/Contents/MacOS/hyprlayer-server" "$@"
}
stop_pids() {
  local pids
  pids="$("$@")"
  [[ -z $pids ]] && return 0
  kill $pids 2>/dev/null || true
  for _ in $(seq 20); do
    [[ -z "$("$@")" ]] && return 0
    sleep 1
  done
  kill -9 $("$@") 2>/dev/null || true
}

case $verb in
  clean)
    stop_pids ours
    rm -rf "$test_home"
    mkdir -p "$test_home/Applications" "$config"
    echo clean
    ;;
  install)
    variant=$1
    dmg=("$work/signed/$variant"/*.dmg)
    mount="$(mktemp -d)"
    hdiutil attach -quiet -nobrowse -readonly -mountpoint "$mount" "${dmg[0]}"
    rm -rf "$app"
    mkdir -p "$test_home/Applications"
    ditto "$mount/Hyprlayer.app" "$app"
    hdiutil detach -quiet "$mount"
    echo "installed $(defaults read "$app/Contents/Info.plist" CFBundleShortVersionString)"
    ;;
  launch)
    base=$1
    open -n --env "HOME=$test_home" --env "CFFIXED_USER_HOME=$test_home" --env "HYPRLAYER_UPDATE_BASE=$base" "$app"
    # Checks run right after a launch, so it returns once the app has its server.
    for _ in $(seq 30); do
      [[ -n "$(server_pids)" ]] && break
      sleep 1
    done
    ;;
  quit) stop_pids app_pids ;;
  stop-server) stop_pids server_pids ;;
  init-profile)
    # The app's own server creates the database and default settings, then stops.
    server serve >/dev/null 2>&1 &
    for _ in $(seq 60); do
      server status >/dev/null 2>&1 && [[ -f $config/settings.json ]] && break
      sleep 1
    done
    server status
    server stop >/dev/null
    wait || true
    ;;
  agent-build)
    mkdir -p "$test_home/hl-seed"
    rm -f "$test_home"/hl-seed/fake-claude.log "$test_home"/hl-seed/fake-claude-*.history
    install -m 755 "$work/harness/fake-claude" "$test_home/hl-seed/fake-claude"
    echo "$test_home/hl-seed/fake-claude"
    ;;
  agents)
    ps -axo pid=,lstart=,command= | awk -v root="$test_home/" 'index($0, root) && /MacOS\/Hyprlayer|hyprlayer-server|fake-claude/' |
      cut -c1-220
    log="$test_home/hl-seed/fake-claude.log"
    if [[ -f $log ]]; then
      grep -v ' beat ' "$log"
      awk '/ beat / { n[$2]++ } END { for (pid in n) print "terminal " pid ": beats=" n[pid] }' "$log"
    fi
    echo "now=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
    ;;
  window)
    # Window ids of the test app, for capture.sh.
    pids="$(app_pids | tr '\n' ' ')"
    [[ -n ${pids// /} ]] && "$work/harness/winid" $pids
    ;;
  collect)
    out="$work/snapshot"
    rm -rf "$out" "$work/snapshot.tgz"
    mkdir -p "$out/profile" "$out/logs"
    find "$config" -maxdepth 1 -type f ! -name '*.lock' -exec cp {} "$out/profile/" \;
    [[ -d $logs ]] && cp "$logs"/* "$out/logs/" 2>/dev/null || true
    cp "$test_home/hl-seed/fake-claude.log" "$out/logs/" 2>/dev/null || true
    status=
    [[ -x $app/Contents/MacOS/hyprlayer-server ]] && status="$(server status 2>&1 || true)"
    node "$work/harness/facts.mjs" "$app" "$status" "$test_home" >"$out/facts.json"
    COPYFILE_DISABLE=1 tar -czf "$work/snapshot.tgz" -C "$out" .
    echo collected
    ;;
  *) echo "unknown verb $verb" >&2; exit 2 ;;
esac
