#!/bin/sh
# Model-checks LeadHandoff.tla one rule at a time, for each LeadHandoff-<design>-<actors>.cfg,
# and compares the verdicts with expected.txt.
# Usage: check.sh [SPEC.tla]   (defaults to the LeadHandoff.tla beside this script)
# OUT=dir keeps the TLC logs (default: a temp dir).
set -eu

here=$(cd "$(dirname "$0")" && pwd)
spec=${1:-$here/LeadHandoff.tla}
. "$here/../tlc.sh"
out=${OUT:-$(mktemp -d)}
mkdir -p "$out"

got=$out/result.txt
check() {
  : > "$got"
  for cfg in "$here"/LeadHandoff-*.cfg; do
    design=$(basename "$cfg" .cfg | sed 's/^LeadHandoff-//')
    rules=$(sed -n '/^INVARIANTS/,$p' "$cfg" | tail -n +2 | tr -d ' ')
    consts=$(sed -n '/^CONSTANTS/,/^SPECIFICATION/p' "$cfg" | sed '$d')
    for rule in $rules; do
      dir=$out/$design/$rule
      mkdir -p "$dir"
      cp "$spec" "$dir/LeadHandoff.tla"
      printf '%s\nSPECIFICATION Spec\nINVARIANT %s\n' "$consts" "$rule" > "$dir/LeadHandoff.cfg"
      (cd "$dir" && "$java" $jvm -cp "$TLA2TOOLS" tlc2.TLC \
          -workers "$workers" -deadlock -metadir "$dir/states" LeadHandoff.tla > tlc.out 2>&1) || true
      if grep -q "Invariant $rule is violated" "$dir/tlc.out"; then
        verdict=FAIL
      elif grep -q "No error has been found" "$dir/tlc.out"; then
        verdict=PASS
      else
        verdict=ERROR
      fi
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
