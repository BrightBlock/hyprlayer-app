#!/usr/bin/env bash
# Renders a packaging template to stdout: each @KEY@ takes packaging/desktop/names.env's value, or a
# KEY=VALUE argument's, which wins. Fails on a placeholder nothing fills.
#   scripts/desktop/render.sh <template> [KEY=VALUE...]
set -euo pipefail

NAMES="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)/packaging/desktop/names.env"
TEMPLATE=${1:?usage: render.sh <template> [KEY=VALUE...]}
shift
. "$NAMES"

text="$(cat "$TEMPLATE")"
# Quoted, so an & in a value stays literal under bash 5.2's patsub_replacement.
fill() { text="${text//@$1@/"$2"}"; }
for pair in "$@"; do
  [[ $pair == [A-Z]*=* ]] || { echo "render.sh: '$pair' is not KEY=VALUE" >&2; exit 2; }
  fill "${pair%%=*}" "${pair#*=}"
done
for key in $(sed -nE 's/^([A-Z][A-Z0-9_]*)=.*/\1/p' "$NAMES"); do
  fill "$key" "${!key}"
done

if [[ $text =~ @[A-Z][A-Z0-9_]*@ ]]; then
  echo "render.sh: $TEMPLATE has no value for ${BASH_REMATCH[0]}" >&2
  exit 1
fi
printf '%s\n' "$text"
