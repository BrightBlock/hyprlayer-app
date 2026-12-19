#!/usr/bin/env bash
# The claude, codex and OpenCode driver smokes, and the PTY prompt drift smoke: real CLIs and real model calls.
# usage: scripts/smoke.sh claude|codex|opencode|prompts [name…] [--exact] [--skip name] [--test-threads n] [--nocapture] [-q]
# On macOS they run on the Linux test host (SMOKE_HOST=local runs them here); on Linux, here. `prompts` drives a
# spawner's real claude, codex, opencode and agy children through read_prompt and answer_prompt (filter by engine:
# claude, codex, opencode, antigravity). It gives them a scratch HOME linking only their logins (claude's
# credentials, codex's auth.json, ~/.gemini) and removes it after; agy's trust entries for the smoke's sandboxes
# land in the linked ~/.gemini.
set -euo pipefail

root=$(git -C "$(dirname "$0")" rev-parse --show-toplevel)
case ${1:-} in
  claude | codex | opencode) test=${1}_driver_smoke ;;
  prompts) test=pty_prompt_smoke ;;
  *) sed -n 3p "$0" >&2; exit 2 ;;
esac
mode=$1
shift
# The arguments main's per-smoke libtest binaries took, as one nextest filterset on the smoke's module: a name matches
# anywhere in a test's name after its module (with --exact, all of it), --skip drops the tests it matches.
supported='test names, --exact, --skip <name> (or --skip=<name>), --test-threads <n> (or --test-threads=<n>), --nocapture, -q'
refuse() { echo "smoke.sh: $1; it takes $supported" >&2; exit 2; }
given=("$@") exact='' threads='' nocapture='' names=() skips=() flags=(--no-fail-fast)
while (($#)); do
  case $1 in
    --exact) exact=1 ;;
    --skip) (($# > 1)) || refuse "--skip needs a name"; skips+=("$2"); shift ;;
    --skip=*) skips+=("${1#*=}") ;;
    --test-threads) (($# > 1)) || refuse "--test-threads needs a count"; threads=$2; shift ;;
    --test-threads=*) threads=${1#*=} ;;
    --nocapture) nocapture=1 ;;
    -q) flags+=(--cargo-quiet --status-level fail) ;;
    -*) refuse "$1 is not supported" ;;
    *) names+=("$1") ;;
  esac
  shift
done
for n in ${names[@]+"${names[@]}"} ${skips[@]+"${skips[@]}"}; do
  [[ $n =~ ^[A-Za-z0-9_]+$ ]] || refuse "'$n' is not a test name"
done
[[ -z $threads || $threads =~ ^[1-9][0-9]*$ ]] || refuse "--test-threads takes a count, not '$threads'"
if [[ $mode == prompts ]]; then
  : "${threads:=1}"
  nocapture=1
fi
[[ -z $threads ]] || flags+=(--test-threads "$threads")
[[ -z $nocapture ]] || flags+=(--no-capture)
matches() {
  local n out=()
  for n; do
    if [[ -n $exact ]]; then out+=("test(=$test::$n)"); else out+=("test(/^$test::.*$n/)"); fi
  done
  local joined
  printf -v joined ' | %s' "${out[@]}"
  echo "${joined:3}"
}
filter="test(/^$test::/)"
((${#names[@]} == 0)) || filter="$filter & ($(matches "${names[@]}"))"
((${#skips[@]} == 0)) || filter="$filter & not ($(matches "${skips[@]}"))"
cmd="cargo nextest run -p hyprlayer-e2e --test e2e --run-ignored only -E '$filter'$(printf ' %q' "${flags[@]}")"

# A HOME holding only the CLIs' logins, so their transcripts, trust lists and history stay out of the real one.
smoke_home() {
  local home
  home=$(mktemp -d "${TMPDIR:-/tmp}/hl-smoke-home-XXXXXX")
  mkdir -p "$home/.claude" "$home/.codex" "$home/.config"
  [[ -e $HOME/.claude/.credentials.json ]] && ln -s "$HOME/.claude/.credentials.json" "$home/.claude/.credentials.json"
  [[ -e $HOME/.codex/auth.json ]] && ln -s "$HOME/.codex/auth.json" "$home/.codex/auth.json"
  [[ -e $HOME/.local/share/opencode/auth.json ]] &&
    mkdir -p "$home/.local/share/opencode" && ln -s "$HOME/.local/share/opencode/auth.json" "$home/.local/share/opencode/auth.json"
  [[ -e $HOME/.gemini ]] && ln -s "$HOME/.gemini" "$home/.gemini"
  printf '{"hasCompletedOnboarding":true,"theme":"dark"}\n' >"$home/.claude.json"
  printf '%s\n' "$home"
}

if [[ $(uname -s) != Darwin || ${SMOKE_HOST:-} == local ]]; then
  . "$root/scripts/zig.sh"
  hl_zig "$root"
  if [[ $mode == prompts ]]; then
    HYPRLAYER_SMOKE_HOME=$(smoke_home)
    export HYPRLAYER_SMOKE_HOME
    trap 'rm -rf "${HYPRLAYER_SMOKE_HOME:?}"' EXIT
  fi
  cd "$root" && eval "$cmd"
  exit
fi
if [[ $mode == prompts ]]; then
  args=
  ((${#given[@]} == 0)) || args=$(printf ' %q' "${given[@]}")
  "$root/scripts/remote-host.sh" run "export PATH=\$HOME/.local/share/mise/shims:\$PATH && SMOKE_HOST=local scripts/smoke.sh prompts$args"
  exit
fi
# The test host's codex login is a free ChatGPT plan, which refuses the account's first listed model;
# OpenCode's opencode/*-free models need no key. mise's shims put both on PATH.
: "${HYPRLAYER_CODEX_MODEL:=gpt-5.6-luna}"
env=
for v in HYPRLAYER_CODEX_MODEL HYPRLAYER_OPENCODE_FREE_MODEL; do
  [[ -z ${!v:-} ]] || env+=" $v=$(printf '%q' "${!v}")"
done
"$root/scripts/remote-host.sh" run "export PATH=\$HOME/.local/share/mise/shims:\$PATH$env && $cmd"
