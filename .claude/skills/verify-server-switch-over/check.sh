#!/bin/sh
# Model-checks ServerSwap.tla one rule at a time, for each ServerSwap-<config>.cfg,
# and compares the verdicts with expected.txt.
# Usage: check.sh [SPEC.tla]   (defaults to the ServerSwap.tla beside this script)
# OUT=dir keeps the TLC logs (default: a fresh dir under ~/.cache, never /tmp, which is RAM-backed).
set -eu

here=$(cd "$(dirname "$0")" && pwd)
spec=${1:-$here/ServerSwap.tla}
. "$here/../tlc.sh"
mkdir -p "$HOME/.cache/hyprlayer"
out=${OUT:-$(mktemp -d "$HOME/.cache/hyprlayer/verify-server-switch-over.XXXXXX")}
mkdir -p "$out"

got=$out/result.txt
check() {
  : > "$got"
  for cfg in "$here"/ServerSwap-*.cfg; do
    design=$(basename "$cfg" .cfg | sed 's/^ServerSwap-//')
    rules=$(sed -n '/^INVARIANTS/,$p' "$cfg" | tail -n +2 | tr -d ' ')
    consts=$(sed -n '/^CONSTANTS/,/^SPECIFICATION/p' "$cfg" | sed '$d')
    for rule in $rules; do
      dir=$out/$design/$rule
      mkdir -p "$dir"
      cp "$spec" "$dir/ServerSwap.tla"
      printf '%s\nSPECIFICATION Spec\nINVARIANT %s\n' "$consts" "$rule" > "$dir/ServerSwap.cfg"
      (cd "$dir" && "$java" $jvm -cp "$TLA2TOOLS" tlc2.TLC \
          -workers "$workers" -deadlock -metadir "$dir/states" ServerSwap.tla > tlc.out 2>&1) || true
      if grep -q "Invariant $rule is violated" "$dir/tlc.out"; then
        verdict=FAIL
      elif grep -q "No error has been found" "$dir/tlc.out"; then
        verdict=PASS
      else
        verdict=ERROR
      fi
      rm -rf "$dir/states"
      printf '%s %s %s\n' "$verdict" "$design" "$rule" | tee -a "$got"
    done
  done
}
tlc_run check "$@"

echo "logs: $out"
if diff -u "$here/expected.txt" "$got"; then
  echo "matches expected.txt"
else
  echo "differs from expected.txt"
  exit 1
fi
