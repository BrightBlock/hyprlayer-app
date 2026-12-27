#!/bin/sh
# Model-checks LeadThreads.tla for each LeadThreads-<design>-<actors>.cfg, all its rules in one walk of the
# states and, when one breaks, each rule by itself,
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
# $1 the config's name, $2 where its logs go, then the rules to check in one walk of the states
walk() {
  design=$1
  dir=$out/$design/$2
  shift 2
  mkdir -p "$dir"
  cp "$spec" "$dir/LeadThreads.tla"
  {
    sed -n '/^CONSTANTS/,/^SPECIFICATION/p' "$here/LeadThreads-$design.cfg"
    for rule in "$@"; do
      case $rule in
        NeverLost) echo "PROPERTY $rule" ;;
        *) echo "INVARIANT $rule" ;;
      esac
    done
  } > "$dir/LeadThreads.cfg"
  (cd "$dir" && "$java" $jvm -cp "$TLA2TOOLS" tlc2.TLC \
      -workers "$workers" -deadlock -metadir "$dir/states" LeadThreads.tla > tlc.out 2>&1) || true
}

check() {
  : > "$got"
  for cfg in "$here"/LeadThreads-*.cfg; do
    design=$(basename "$cfg" .cfg | sed 's/^LeadThreads-//')
    rules=$(sed -n '/^RULES/,$p' "$cfg" | tail -n +2 | tr -d ' ')
    walk "$design" all $rules
    held=no
    ! grep -q "No error has been found" "$out/$design/all/tlc.out" || held=yes
    for rule in $rules; do
      verdict=PASS
      if [ "$held" = no ]; then
        walk "$design" "$rule" "$rule"
        if grep -Eq "Invariant $rule is violated|Temporal properties were violated" "$dir/tlc.out"; then
          verdict=FAIL
        elif ! grep -q "No error has been found" "$dir/tlc.out"; then
          verdict=ERROR
        fi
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
