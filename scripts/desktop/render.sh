#!/usr/bin/env bash
# Renders a packaging template to stdout: each @KEY@ takes packaging/desktop/names.env's value, or a
# KEY=VALUE argument's, which wins. --dev reads names.dev.env over names.env. Fails on a placeholder
# nothing fills.
#   scripts/desktop/render.sh [--dev] <template> [KEY=VALUE...]
set -euo pipefail

DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)/packaging/desktop"
NAMES=("$DIR/names.env")
[[ ${1:-} != --dev ]] || { NAMES+=("$DIR/names.dev.env"); shift; }
TEMPLATE=${1:?usage: render.sh [--dev] <template> [KEY=VALUE...]}
shift
for file in "${NAMES[@]}"; do . "$file"; done

text="$(cat "$TEMPLATE")"
# macOS's bash 3.2 keeps quotes written around a replacement, so the value goes in unquoted, with bash 5.2's
# patsub_replacement off to keep an & literal.
shopt -u patsub_replacement 2>/dev/null || true
fill() { local value=$2; text="${text//@$1@/$value}"; }
for pair in "$@"; do
  [[ $pair == [A-Z]*=* ]] || { echo "render.sh: '$pair' is not KEY=VALUE" >&2; exit 2; }
  fill "${pair%%=*}" "${pair#*=}"
done
for key in $(sed -nE 's/^([A-Z][A-Z0-9_]*)=.*/\1/p' "${NAMES[0]}"); do
  fill "$key" "${!key}"
done

if [[ $text =~ @[A-Z][A-Z0-9_]*@ ]]; then
  echo "render.sh: $TEMPLATE has no value for ${BASH_REMATCH[0]}" >&2
  exit 1
fi
printf '%s\n' "$text"
