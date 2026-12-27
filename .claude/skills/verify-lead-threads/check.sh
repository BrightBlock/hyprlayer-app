#!/bin/sh
# Model-checks LeadThreads.tla one rule at a time, for each LeadThreads-<design>-<actors>.cfg,
# and compares the verdicts with expected.txt.
# Usage: check.sh [SPEC.tla]   (defaults to the LeadThreads.tla beside this script)
# OUT=dir keeps the TLC logs (default: a temp dir).
set -eu

here=$(cd "$(dirname "$0")" && pwd)
spec=${1:-$here/LeadThreads.tla}
. "$here/../tlc.sh"
out=${OUT:-$(mktemp -d)}
mkdir -p "$out"

got=$out/result.txt
check() {
  : > "$got"
  for cfg in "$here"/LeadThreads-*.cfg; do
    design=$(basename "$cfg" .cfg | sed 's/^LeadThreads-//')
    rules=$(sed -n '/^RULES/,$p' "$cfg" | tail -n +2 | tr -d ' ')
    consts=$(sed -n '/^CONSTANTS/,/^SPECIFICATION/p' "$cfg" | sed '$d')
    for rule in $rules; do
      dir=$out/$design/$rule
      mkdir -p "$dir"
      cp "$spec" "$dir/LeadThreads.tla"
      kind=INVARIANT
      [ "$rule" != NeverLost ] || kind=PROPERTY
      printf '%s\nSPECIFICATION Spec\n%s %s\n' "$consts" "$kind" "$rule" > "$dir/LeadThreads.cfg"
      (cd "$dir" && "$java" $jvm -cp "$TLA2TOOLS" tlc2.TLC \
          -workers "$workers" -deadlock -metadir "$dir/states" LeadThreads.tla > tlc.out 2>&1) || true
      if grep -Eq "Invariant $rule is violated|Temporal properties were violated" "$dir/tlc.out"; then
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
