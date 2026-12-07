#!/usr/bin/env bash
# Run in a Terminal on the Mac and leave it open during a run; Ctrl-C ends it. ssh has no Screen Recording
# permission, the Terminal does (macOS asks the first time). All it does is photograph the test app's own
# windows, once per request file the harness drops in ../shots.
set -euo pipefail

work="$(cd "$(dirname "$0")/.." && pwd)"
mkdir -p "$work/shots"
echo "capturing the test app's windows on request; leave this open, Ctrl-C to stop"
while :; do
  for request in "$work/shots"/*.request; do
    [[ -e $request ]] || continue
    name="${request%.request}"
    rm -f "$request"
    n=0
    for id in $(bash "$work/harness/driver.sh" window || true); do
      n=$((n + 1))
      screencapture -x -o -l "$id" "$name$([[ $n == 1 ]] || echo "-$n").png" && echo "captured $(basename "$name")"
    done
    ((n)) || echo "no test app window" | tee "$name.none"
  done
  sleep 1
done
