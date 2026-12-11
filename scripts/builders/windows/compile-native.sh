#!/usr/bin/env bash
# The Windows desktop release's compile, run natively on the Windows build host over ssh, so gpui's build script
# compiles its shaders with fxc.exe: sends <source.tgz>, runs compile-native.ps1 there, and brings
# hyprlayer-native.exe and hyprlayer-server.exe back into <stage-dir> for package-desktop.sh.
#   scripts/builders/windows/compile-native.sh <source.tgz> <stage-dir>
# With --check it only confirms the host answers over ssh.
# The host is HL_WIN_BUILD_HOST, default HL_WINDOWS_HOST (scripts/hosts.env.example). HYPRLAYER_DESKTOP_FEATURES
# (default packaged) and CARGO_BUILD_JOBS pass through. With the host unreachable it fails: nothing cross-compiles instead.
set -euo pipefail

cd "$(dirname "$0")/../../.."

USAGE="usage: compile-native.sh <source.tgz> <stage-dir>, or compile-native.sh --check"
FEATURES="${HYPRLAYER_DESKTOP_FEATURES-packaged}"
JOBS="${CARGO_BUILD_JOBS:-}"

die() { printf 'error: %s\n' "$*" >&2; exit 1; }

# shellcheck source=scripts/hosts.sh
. scripts/hosts.sh
HOST="${HL_WIN_BUILD_HOST:-${HL_WINDOWS_HOST:-}}"
[[ -n $HOST ]] || { hl_need HL_WINDOWS_HOST; exit 1; }

# Its own connection, never a shared ControlMaster one: keepalives come from whichever ssh opened the master, and
# without them a proxy with an idle timeout (nc -w) drops the session while rustc works silently for minutes.
SSH=(ssh -o BatchMode=yes -o ServerAliveInterval=30 -o ControlPath=none)

"${SSH[@]}" -o ConnectTimeout=20 "$HOST" "echo ok" >/dev/null 2>&1 \
  || die "the Windows build host $HOST is unreachable over ssh. The Windows release compiles only there: start it, or point HL_WIN_BUILD_HOST at another (docs/RELEASING.md)"
[[ ${1:-} != --check ]] || exit 0

SRC_TGZ="${1:?$USAGE}"
STAGE="${2:?$USAGE}"
[[ -f $SRC_TGZ ]] || die "no source tarball at $SRC_TGZ"
[[ -d $STAGE ]] || die "no stage dir at $STAGE"
# Both reach cmd.exe on the host unquoted.
[[ $FEATURES =~ ^[A-Za-z0-9_,/-]*$ ]] || die "HYPRLAYER_DESKTOP_FEATURES has characters a feature list never has: $FEATURES"
[[ $JOBS =~ ^[0-9]*$ ]] || die "CARGO_BUILD_JOBS is not a number: $JOBS"

# sshd's shell on the host is cmd.exe, started in %USERPROFILE%, which is also where scp's relative paths land.
# Each run has its own dir, so two runs never share a tarball or out\; they share only the warm target dir.
RUN_ID="$(date +%s)-$$"
REMOTE=".cache\\hl-run\\release\\$RUN_ID"
REMOTE_SCP=".cache/hl-run/release/$RUN_ID"
LOG="$(mktemp)"
BUILT=
# Windows' sshd leaves the build running when this side stops, so a run that ends before its build finished
# kills that build there. However it ends, its dir (pid file included) goes.
cleanup() {
  rm -f "$LOG"
  local pid_file="$REMOTE\\build.pid"
  local kill="(if exist $pid_file for /f %p in ($pid_file) do taskkill /T /F /PID %p)"
  "${SSH[@]}" -o ConnectTimeout=20 "$HOST" \
    "$([[ -n $BUILT ]] || echo "$kill & ")if exist $REMOTE rmdir /s /q $REMOTE" >/dev/null 2>&1 || true
}
trap cleanup EXIT
trap 'exit 130' INT TERM HUP

echo "==> Sending the source to $HOST"
"${SSH[@]}" "$HOST" "mkdir $REMOTE"
scp -q -o BatchMode=yes "$SRC_TGZ" "$HOST:$REMOTE_SCP/hyprlayer-src.tgz"
scp -q -o BatchMode=yes scripts/builders/windows/compile-native.ps1 "$HOST:$REMOTE_SCP/compile-native.ps1"

ARGS=$([[ -n $FEATURES ]] && echo "-Features $FEATURES" || echo "-NoFeatures")
[[ -z $JOBS ]] || ARGS+=" -Jobs $JOBS"
"${SSH[@]}" "$HOST" "powershell -NoProfile -ExecutionPolicy Bypass -File $REMOTE\\compile-native.ps1 $ARGS" 2>&1 | tee "$LOG" \
  || die "the native Windows compile failed on $HOST (see above)"
BUILT=1

echo "==> Fetching the binaries from $HOST"
sha256() { if command -v sha256sum >/dev/null; then sha256sum "$1"; else shasum -a 256 "$1"; fi | awk '{print $1}'; }
for exe in hyprlayer-native.exe hyprlayer-server.exe; do
  scp -q -o BatchMode=yes "$HOST:$REMOTE_SCP/out/$exe" "$STAGE/$exe"
  want="$(tr -d '\r' <"$LOG" | awk -v f="$exe" '$1 == "SHA256" && $3 == f {print $2}')"
  [[ -n $want && $(sha256 "$STAGE/$exe") == "$want" ]] || die "$exe arrived from $HOST damaged or missing its checksum"
  echo "$want  $exe"
done
