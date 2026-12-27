#!/usr/bin/env bash
# Runs a native test server logged out, or on logins made only for tests; the user's own never enter the run.
# usage: real-login.sh ready [claude] [codex] | check [--seeded] <run or profile dir>
#   | dir | serve <run> <hyprlayer-server> [claude=<binary>] [codex=<binary>]
set -euo pipefail
set +x

LOGINS=${HL_LOGINS_DIR:-${XDG_CONFIG_HOME:-$HOME/.config}/hyprlayer-dev}
TOKEN=$LOGINS/claude-token
CODEX=$LOGINS/codex
die() { echo "real-login.sh: $*" >&2; exit 1; }

claude_steps() {
  cat >&2 << EOF
real-login.sh: $1
The user makes the test token once, in their own terminal (it lasts a year and needs a claude subscription):
  1. mkdir -p "$LOGINS"
  2. claude setup-token        # approve in the browser; it prints the token and saves it nowhere
  3. rm -f "$TOKEN"; (umask 077; cat > "$TOKEN")        # paste the token on one line, then Enter and Ctrl-D
EOF
  exit 1
}

codex_steps() {
  cat >&2 << EOF
real-login.sh: $1
The user signs codex in once more, into a home only tests use:
  1. mkdir -p "$CODEX" && chmod 700 "$CODEX"
  2. echo 'cli_auth_credentials_store = "file"' > "$CODEX/config.toml"
  3. CODEX_HOME="$CODEX" codex login
Never copy or link the login from the everyday codex home.
EOF
  exit 1
}

# Looks at names, types, inodes and link targets only; never opens a login file.
paths() {
  python3 -I - "$HOME" "${CLAUDE_CONFIG_DIR:-}" "${CODEX_HOME:-}" "${XDG_DATA_HOME:-}" "$@" << 'EOF'
import os, stat, sys
home, claude, codex, data, mode, target, *own = sys.argv[1:]
real = os.path.realpath
own = {real(p) for p in own}
users = {real(p) for p in [
    f"{home}/.claude/.credentials.json", f"{home}/.codex/auth.json", f"{home}/.local/share/opencode/auth.json",
    f"{home}/.gemini/antigravity-cli/antigravity-oauth-token-unified", f"{home}/Library/Keychains/login.keychain-db",
    *([f"{claude}/.credentials.json"] if claude else []), *([f"{codex}/auth.json"] if codex else []),
    *([f"{data}/opencode/auth.json"] if data else [])]} - own
reaches = lambda p: any(u == p or u.startswith(p.rstrip("/") + "/") for u in users)
named = lambda n: n in (".credentials.json", "auth.json") or n.startswith("antigravity-oauth-token")
same = lambda p: any(os.path.exists(u) and os.path.samefile(p, u) for u in users)

if mode == "own":
    s = os.lstat(target)
    bad = ("is a link" if stat.S_ISLNK(s.st_mode) else "is not a plain file" if not stat.S_ISREG(s.st_mode)
           else "has a second hard link" if s.st_nlink > 1 else "is the user's own login" if real(target) in users
           else "is readable by others (chmod 600 it)" if s.st_mode & 0o077 else "")
    print(f"{target} {bad}" if bad else "", end="")
    sys.exit(bool(bad))

root = real(target)
bad = [f"{root}: holds the user's own logins"] if reaches(root) else []
def unreadable(e): bad.append(f"{e.filename}: can't be listed, so it wasn't checked")
for d, dirs, files in [] if bad else os.walk(root, onerror=unreadable):
    for name in dirs + files:
        p = f"{d}/{name}"
        try:
            s = os.lstat(p)
        except FileNotFoundError:
            continue
        if stat.S_ISLNK(s.st_mode):
            to = real(p)
            if reaches(to):
                bad.append(f"{p}: links to the user's login, {to}")
            elif named(name) and to not in own and not to.startswith(root + "/"):
                bad.append(f"{p}: a login linked from outside the run, {to}")
        elif named(name) and not stat.S_ISDIR(s.st_mode) and (same(p) or mode == "scan"):
            bad.append(f"{p}: " + ("the user's login, hard-linked" if same(p) else "a login file, and a run holds none: it may be a copy"))
print("\n".join(bad) if bad else f"no {'login file' if mode == 'scan' else 'link to a login'} in {root}")
sys.exit(bool(bad))
EOF
}

# --seeded: a kept E2E sandbox holds logins its scenario made up, so only links and hard links fail.
check() {
  local mode=scan
  [ "${1:-}" != --seeded ] || { mode=seeded; shift; }
  [ -d "${1:-}" ] || die "check needs a run or profile dir"
  paths $mode "$1" "$CODEX/auth.json" >&2 || die "STOP: use nothing in $1, stop the run's own processes and tell the Lead. Don't open, copy or delete what is listed."
}

ready() {
  local p why
  for p; do
    case $p in
      claude)
        [ -e "$TOKEN" ] || [ -L "$TOKEN" ] || claude_steps "no claude test token at $TOKEN."
        why=$(paths own "$TOKEN") || claude_steps "$why."
        [[ $(< "$TOKEN") =~ ^[A-Za-z0-9_-]+$ ]] || claude_steps "$TOKEN must hold only the token, on one line."
        ;;
      codex)
        [ -e "$CODEX/auth.json" ] || [ -L "$CODEX/auth.json" ] || codex_steps "no codex test login in $CODEX."
        why=$(paths own "$CODEX/auth.json") || codex_steps "$why."
        ;;
      *) die "no test login for '$p', only for claude and codex: use a stand-in" ;;
    esac
  done
}

serve() {
  [ -d "${1:-}" ] && [ -x "${2:-}" ] || die "serve <run> <hyprlayer-server> [claude=<binary>] [codex=<binary>]"
  local r server arg p cli bin names='' overrides='{}'
  r=$(cd "$1" && pwd -P)
  server=$(cd "$(dirname "$2")" && pwd -P)/$(basename "$2")
  shift 2
  for arg; do
    p=${arg%%=*}
    [[ $arg == *=/* && -x ${arg#*=} ]] || die "$arg: pass $p=<full path of its binary>"
    ready "$p"
    names+=" $p"
  done
  check "$r"

  local h=$r/home settings=$r/srv/config/settings.json
  mkdir -p "$h/.claude" "$h/.codex" "$h/.config" "$h/.cache" "$h/.local/share" "$h/.local/state" \
    "$r/srv/config" "$r/srv/data" "$r/srv/logs" "$r/tmp" "$r/bin"
  [ -e "$h/.claude/.claude.json" ] || echo '{"hasCompletedOnboarding":true,"theme":"dark"}' > "$h/.claude/.claude.json"
  # A provider not named gets a stand-in, on PATH too: on macOS a real agy may find the user's keychain login from any home.
  for p in claude codex opencode antigravity; do
    cli=$p bin=''
    [ "$p" != antigravity ] || cli=agy
    for arg; do [ "${arg%%=*}" != "$p" ] || bin=${arg#*=}; done
    if [ -n "$bin" ]; then
      printf '#!/bin/sh\nexec "%s" "$@"\n' "$bin" > "$r/bin/$cli"
    else
      printf '#!/bin/sh\necho "%s: a stand-in, this run has no login for it" >&2\nexit 1\n' "$cli" > "$r/bin/$cli"
    fi
    chmod 755 "$r/bin/$cli"
    [ "$cli" = agy ] || overrides=$(jq -c --arg p "$p" --arg b "${bin:-$r/bin/$cli}" '.[$p] = $b' <<< "$overrides")
  done
  [ -e "$settings" ] || echo '{}' > "$settings"
  # A stand-in of the run's own, such as goal_claude, stays only from inside the run dir.
  jq --argjson o "$overrides" --arg r "$r/" '.providers.antigravity.binaryPath = $r + "bin/agy" | .binaryOverrides = ((.binaryOverrides // {}) as $had | $had + ($o | with_entries(
    if (.value | startswith($r)) and (($had[.key] // "") | startswith($r)) then .value = $had[.key] else . end)))' \
    "$settings" > "$settings.new"
  mv "$settings.new" "$settings"

  local codex_home=$h/.codex token=''
  [[ $names != *" codex"* ]] || codex_home=$CODEX
  [[ $names != *" claude"* ]] || token=$TOKEN
  echo "home $h; attach the client to $r/srv/data; real logins:${names:- none}" >&2
  cd "$h"
  # The token goes from its file into the environment, never into an argument, which ps shows to everyone.
  exec python3 -I -c '
import os, sys
token, server, *pairs = sys.argv[1:]
env = dict(p.split("=", 1) for p in pairs)
if token:
    env["CLAUDE_CODE_OAUTH_TOKEN"] = open(token).read().strip()
os.execve(server, [server, "serve"], env)' "$token" "$server" \
    HOME="$h" PATH="$r/bin:$PATH" TMPDIR="$r/tmp" USER="$(id -un)" LOGNAME="$(id -un)" SHELL="${SHELL:-/bin/sh}" \
    LANG="${LANG:-C.UTF-8}" TERM="${TERM:-xterm-256color}" CLAUDE_CONFIG_DIR="$h/.claude" CODEX_HOME="$codex_home" \
    XDG_CONFIG_HOME="$h/.config" XDG_DATA_HOME="$h/.local/share" XDG_STATE_HOME="$h/.local/state" XDG_CACHE_HOME="$h/.cache" \
    HYPRLAYER_APP_CONFIG_DIR="$r/srv/config" HYPRLAYER_APP_DATA_DIR="$r/srv/data" HYPRLAYER_APP_LOG_DIR="$r/srv/logs"
}

cmd=${1:-}
shift || true
case $cmd in
  ready) [ $# -gt 0 ] || set -- claude codex; ready "$@"; echo "ready: $*" ;;
  check) check "$@" ;;
  dir) echo "$LOGINS" ;;
  serve) serve "$@" ;;
  *) sed -n '3,4p' "$0" >&2; exit 2 ;;
esac
