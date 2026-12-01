#!/bin/sh
# Model-checks StreamCredit.tla and EventGaps.tla one rule at a time and compares with expected.txt.
# Usage: check.sh   Prints one line per rule, PASS or FAIL, and keeps each TLC log in $OUT (default: a temp dir).
set -eu

here=$(cd "$(dirname "$0")" && pwd)
. "$here/../tlc.sh"
out=${OUT:-$(mktemp -d)}
mkdir -p "$out"

got=$out/result.txt
check() {
  : > "$got"
  for model in StreamCredit EventGaps; do
    rules=$(sed -n '/^INVARIANTS/,$p' "$here/$model.cfg" | tail -n +2 | tr -d ' ')
    consts=$(sed -n '/^CONSTANTS/,/^SPECIFICATION/p' "$here/$model.cfg" | sed '$d')
    for rule in $rules; do
      dir=$out/$model.$rule
      mkdir -p "$dir"
      cp "$here/$model.tla" "$dir/$model.tla"
      printf '%s\nSPECIFICATION Spec\nINVARIANT %s\n' "$consts" "$rule" > "$dir/$model.cfg"
      (cd "$dir" && "$java" $jvm -cp "$TLA2TOOLS" tlc2.TLC \
          -workers "$workers" -metadir "$dir/states" "$model.tla" > tlc.out 2>&1) || true
      if grep -q "Invariant $rule is violated" "$dir/tlc.out"; then
        verdict=FAIL
      elif grep -q "No error has been found" "$dir/tlc.out"; then
        verdict=PASS
      else
        verdict=ERROR
      fi
      printf '%s %s\n' "$verdict" "$model.$rule" | tee -a "$got"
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
