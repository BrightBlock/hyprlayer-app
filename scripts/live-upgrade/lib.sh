# Sourced (bash) by every live-upgrade script. docs/LIVE-UPGRADE.md says how to run them.
# Test machines are the ssh aliases `hl-live-mac` and `hl-live-win` in $HL_LIVE_SSH_CONFIG, so no host name
# is ever tracked.
LIVE_REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
LIVE_DIR="$LIVE_REPO/scripts/live-upgrade"
LIVE_ROOT="${HL_LIVE_ROOT:-$HOME/.cache/hl-live-upgrade}"
LIVE_SSH_CONFIG="${HL_LIVE_SSH_CONFIG:-$HOME/.config/hyprlayer-dev/live-ssh_config}"
LIVE_PORT="${HL_LIVE_PORT:-47831}"
LIVE_BASE="http://127.0.0.1:$LIVE_PORT"
LIVE_RESULTS="$LIVE_ROOT/results"
LIVE_ARTIFACTS="$LIVE_ROOT/artifacts"
# The candidates under test, kept between commands: HL_LIVE_* assignments.
if [[ -f $LIVE_ROOT/env ]]; then . "$LIVE_ROOT/env"; fi

# A version line no real release uses. v093 is the real 0.9.3 source with only its endpoint moved.
LIVE_V093=0.9.3
LIVE_V094="${HL_LIVE_BRIDGE_VERSION:-0.9.94}"
LIVE_RC1=0.10.90-rc.1
LIVE_RC2=0.10.90-rc.2
LIVE_STABLE=0.10.90

# The bridge (Tauri 0.9.4) and GPUI sources. LIVE_BRIDGE_OVERRIDE=1 once the bridge reads
# HYPRLAYER_UPDATE_BASE itself; until then its compiled endpoint is moved like v093's.
LIVE_BRIDGE_REF="${HL_LIVE_BRIDGE_REF:-origin/main}"
LIVE_BRIDGE_OVERRIDE="${HL_LIVE_BRIDGE_OVERRIDE:-0}"
LIVE_GPUI_REF="${HL_LIVE_GPUI_REF:-origin/main}"
# drive-bridge until the GPUI client reads HYPRLAYER_UPDATE_BASE in a plain packaged build.
LIVE_GPUI_FEATURES="${HL_LIVE_GPUI_FEATURES:-packaged,drive-bridge}"
# Set to a newer test version to make the rc.1 → rc.2 update swap the server, as one with server changes would.
LIVE_RC2_SERVER_VERSION="${HL_LIVE_RC2_SERVER_VERSION:-}"

# Relative to the Mac's real home. LIVE_MAC_HOME is the test app's whole HOME; it stays short because the
# server's socket lives under it and a Unix socket path is limited to 104 bytes.
LIVE_MAC_WORK=.cache/hl-run/live-upgrade
LIVE_MAC_HOME=.cache/hl-run/lu-home

say() { printf '\033[1;36m→ %s\033[0m\n' "$*" >&2; }
die() { printf '\033[1;31m✗ %s\033[0m\n' "$*" >&2; exit 1; }

live_version() {
  case $1 in
    v093) echo "$LIVE_V093" ;;
    v094) echo "$LIVE_V094" ;;
    rc1) echo "$LIVE_RC1" ;;
    rc2) echo "$LIVE_RC2" ;;
    stable) echo "$LIVE_STABLE" ;;
    *) die "unknown variant $1 (v093 v094 rc1 rc2 stable)" ;;
  esac
}
live_kind() { case $1 in v093 | v094) echo tauri ;; rc1 | rc2 | stable) echo gpui ;; *) die "unknown variant $1" ;; esac; }

live_ssh_opts() {
  [[ -f $LIVE_SSH_CONFIG ]] || die "no $LIVE_SSH_CONFIG with Host hl-live-mac and hl-live-win (docs/LIVE-UPGRADE.md)"
  printf '%s\n' -F "$LIVE_SSH_CONFIG" -o BatchMode=yes -o ConnectTimeout=60
}
mac_ssh() { local o; mapfile -t o < <(live_ssh_opts); ssh "${o[@]}" hl-live-mac "$@"; }
mac_scp() { local o; mapfile -t o < <(live_ssh_opts); scp -q -r "${o[@]}" "$@"; }
# Opens (or reuses) the shared connection first: a new one to a VM sometimes drops during key exchange,
# and retrying that is safe where retrying a command that may have run is not.
win_up() {
  local o i
  mapfile -t o < <(live_ssh_opts)
  ssh "${o[@]}" -O check hl-live-win >/dev/null 2>&1 && return
  for i in 1 2 3 4 5 6; do
    ssh "${o[@]}" hl-live-win "echo up" >/dev/null && return
    timeout 15 tail -f /dev/null || true
  done
  die "the Windows machine does not answer ssh"
}
win_ssh() { local o; mapfile -t o < <(live_ssh_opts); win_up; ssh "${o[@]}" hl-live-win "$@"; }
win_scp() { local o; mapfile -t o < <(live_ssh_opts); win_up; scp -q -r "${o[@]}" "$@"; }

# win_ps <script file> [KEY=value…]: runs a PowerShell script on the Windows machine over ssh, with the
# assignments set as variables first. -EncodedCommand, since quoting breaks across ssh and cmd.
win_ps() {
  local file=$1 kv prelude="\$ProgressPreference='SilentlyContinue';\$ErrorActionPreference='Stop';" body
  shift
  for kv in "$@"; do prelude+="\$${kv%%=*}='${kv#*=}';"; done
  # `exit 0`: a suppressed error would otherwise fail the script; a terminating one still does.
  body="$(printf '%s\n' "$prelude"; cat "$file"; echo "exit 0")"
  if ((${#body} < 2800)); then
    win_ssh "powershell -NoProfile -NonInteractive -ExecutionPolicy Bypass -EncodedCommand $(printf '%s' "$body" | iconv -f utf-8 -t utf-16le | base64 -w0)"
  else
    # cmd caps a command line near 8k, so a long script goes over as a file.
    local tmp
    tmp="$(mktemp)"
    printf '%s\n' "$body" >"$tmp"
    win_ssh 'cmd /c "if not exist C:\hl-live mkdir C:\hl-live"' >/dev/null
    win_scp "$tmp" "hl-live-win:C:/hl-live/$(basename "$file")"
    rm -f "$tmp"
    win_ssh "powershell -NoProfile -NonInteractive -ExecutionPolicy Bypass -File C:\\hl-live\\$(basename "$file")"
  fi
}
