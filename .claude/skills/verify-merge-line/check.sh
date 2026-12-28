#!/bin/sh
# Model-checks MergeLine.tla for each MergeLine-<design>-<actors>.cfg and compares the verdicts
# with expected.txt. A config runs all its rules at once; only when one breaks does it run each alone.
# Usage: check.sh [SPEC.tla] [PATTERN]   (defaults to the MergeLine.tla beside this script)
# A PATTERN such as 'current-*' checks the configs it matches and compares nothing.
# OUT=dir keeps the TLC logs (default: a temp dir).
set -eu

here=$(cd "$(dirname "$0")" && pwd)
spec=$here/MergeLine.tla
only=
for arg; do
  if [ -f "$arg" ]; then spec=$(cd "$(dirname "$arg")" && pwd)/$(basename "$arg"); else only=$arg; fi
done
. "$here/../tlc.sh"
out=${OUT:-$(mktemp -d)}
mkdir -p "$out"

got=$out/result.txt

# run DIR CONSTS SPECIFICATION INVARIANTS PROPERTY: writes DIR/tlc.out
run() {
  mkdir -p "$1"
  cp "$spec" "$1/MergeLine.tla"
  {
    printf '%s\nSPECIFICATION %s\n' "$2" "$3"
    [ -z "$4" ] || printf 'INVARIANTS\n%s\n' "$4"
    [ -z "$5" ] || printf 'PROPERTY\n%s\n' "$5"
  } > "$1/MergeLine.cfg"
  (cd "$1" && "$java" $jvm -cp "$TLA2TOOLS" tlc2.TLC \
      -workers "$workers" -deadlock -metadir "$1/states" MergeLine.tla > tlc.out 2>&1) || true
  rm -rf "${1:?}/states"
}

verdict() {
  if grep -q "is violated\|Temporal properties were violated" "$1/tlc.out"; then
    echo FAIL
  elif grep -q "No error has been found" "$1/tlc.out"; then
    echo PASS
  else
    echo ERROR
  fi
}

check() {
  : > "$got"
  for cfg in "$here"/MergeLine-*.cfg; do
    name=$(basename "$cfg" .cfg | sed 's/^MergeLine-//')
    case $name in ${only:-*}) ;; *) continue ;; esac
    consts=$(sed -n '/^CONSTANTS/,/^SPECIFICATION/p' "$cfg" | sed '$d')
    rules=$(sed -n '/^INVARIANTS/,/^PROPERTY/p' "$cfg" | grep '^  ' | grep -v NeverStuck | tr -d ' ')
    live=$(sed -n '/^PROPERTY/,$p' "$cfg" | tail -n +2 | tr -d ' ')
    run "$out/$name/all" "$consts" Spec "$rules" ""
    all=$(verdict "$out/$name/all")
    for rule in $rules; do
      one=$all
      if [ "$all" = FAIL ]; then
        run "$out/$name/$rule" "$consts" Spec "$rule" ""
        one=$(verdict "$out/$name/$rule")
      fi
      printf '%s %s %s\n' "$one" "$name" "$rule" | tee -a "$got"
    done
    for rule in $live; do
      run "$out/$name/$rule" "$consts" Fair "" "$rule"
      printf '%s %s %s\n' "$(verdict "$out/$name/$rule")" "$name" "$rule" | tee -a "$got"
    done
  done
}
tlc_run check "$@"

echo "logs: $out"
[ -z "$only" ] || exit 0
if diff -u "$here/expected.txt" "$got"; then
  echo "matches expected.txt"
else
  echo "differs from expected.txt"
  exit 1
fi
