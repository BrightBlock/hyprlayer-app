#!/usr/bin/env bash
# The codex and OpenCode driver smokes: real CLIs and real model calls, run on nexus-dev from macOS.
# usage: scripts/smoke.sh codex|opencode [test filter…]   SMOKE_HOST=local runs them here.
set -euo pipefail

root=$(git -C "$(dirname "$0")" rev-parse --show-toplevel)
case ${1:-} in
  codex | opencode) test=${1}_driver_smoke ;;
  *) sed -n 3p "$0" >&2; exit 2 ;;
esac
shift
cmd="cargo test -p hyprlayer-core --features test-support --test $test --$(printf ' %q' "$@") --ignored"
if [[ $(uname -s) != Darwin || ${SMOKE_HOST:-} == local ]]; then
  cd "$root" && eval "$cmd"
  exit
fi
# nexus-dev's codex login is a free ChatGPT plan, which refuses the account's first listed model;
# OpenCode's opencode/*-free models need no key. mise's shims put both on PATH.
: "${HYPRLAYER_CODEX_MODEL:=gpt-5.6-luna}"
env=
for v in HYPRLAYER_CODEX_MODEL HYPRLAYER_OPENCODE_FREE_MODEL; do
  [[ -z ${!v:-} ]] || env+=" $v=$(printf '%q' "${!v}")"
done
"$root/scripts/nexus-dev.sh" run "export PATH=\$HOME/.local/share/mise/shims:\$PATH$env && $cmd"
