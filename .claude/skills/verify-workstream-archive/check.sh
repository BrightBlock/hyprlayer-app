#!/bin/sh
# Model-checks ArchiveMove.tla and LinkDeletes.tla one rule at a time, for each <spec>-<design>.cfg,
# and compares the verdicts with expected.txt.
# Usage: check.sh [SPEC.tla]   (a changed copy of either, checked in place of the one beside this script)
# OUT=dir keeps the TLC logs (default: a temp dir).
set -eu

here=$(cd "$(dirname "$0")" && pwd)
changed=${1:-}
. "$here/../tlc.sh"
out=${OUT:-$(mktemp -d)}
mkdir -p "$out"

got=$out/result.txt
check() {
  : > "$got"
  for cfg in "$here"/*-*.cfg; do
    design=$(basename "$cfg" .cfg)
    module=${design%%-*}
    design=${design#*-}
    case $changed in
      *"$module.tla") spec=$changed ;;
      *) spec=$here/$module.tla ;;
    esac
    rules=$(sed -n '/^INVARIANTS/,$p' "$cfg" | tail -n +2 | tr -d ' ')
    consts=$(sed -n '/^CONSTANTS/,/^SPECIFICATION/p' "$cfg" | sed '$d')
    for rule in $rules; do
      dir=$out/$design/$rule
      mkdir -p "$dir"
      cp "$spec" "$dir/$module.tla"
      printf '%s\nSPECIFICATION Spec\nINVARIANT %s\n' "$consts" "$rule" > "$dir/$module.cfg"
      (cd "$dir" && "$java" $jvm -cp "$TLA2TOOLS" tlc2.TLC \
          -workers "$workers" -deadlock -metadir "$dir/states" "$module.tla" > tlc.out 2>&1) || true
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
