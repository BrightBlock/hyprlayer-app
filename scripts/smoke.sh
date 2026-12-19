#!/usr/bin/env bash
# The claude, codex and OpenCode driver smokes, and the PTY prompt drift smoke: real CLIs and real model calls.
# usage: scripts/smoke.sh claude|codex|opencode|prompts [test filter…]   SMOKE_HOST=local runs them here.
# On macOS they run on the Linux test host; on Linux, here. `prompts` drives a spawner's real claude, codex,
# opencode and agy children through read_prompt and answer_prompt (filter by engine: claude, codex, opencode,
# antigravity). It gives them a scratch HOME linking only their logins (claude's credentials, codex's auth.json,
# ~/.gemini) and removes it after; agy's trust entries for the smoke's sandboxes land in the linked ~/.gemini.
set -euo pipefail

root=$(git -C "$(dirname "$0")" rev-parse --show-toplevel)
case ${1:-} in
  claude | codex | opencode) test=${1}_driver_smoke ;;
  prompts) test=pty_prompt_smoke ;;
  *) sed -n 3p "$0" >&2; exit 2 ;;
esac
mode=$1
shift
# Each smoke is a module of the e2e binary: every filter is scoped to `<smoke>::`, and no filter runs the whole module.
filters=()
for a in "$@"; do [[ $a == -* ]] && filters+=("$a") || filters+=("$test::$a"); done
((${#filters[@]})) || filters=("$test::")
cmd="cargo test -p hyprlayer-e2e --test e2e --$(printf ' %q' "${filters[@]}") --ignored"
if [[ $mode == prompts ]]; then
  cmd="$cmd --test-threads=1 --nocapture"
fi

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
  "$root/scripts/remote-host.sh" run "export PATH=\$HOME/.local/share/mise/shims:\$PATH && SMOKE_HOST=local scripts/smoke.sh prompts$(printf ' %q' "$@")"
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
