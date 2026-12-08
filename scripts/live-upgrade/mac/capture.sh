#!/usr/bin/env bash
# Run in a Terminal on the Mac and leave it open during a run; Ctrl-C ends it. ssh has no Screen Recording
# permission, the Terminal does (macOS asks the first time). All it does is photograph the test app's own
# windows, once per request file the harness drops in ../shots.
set -euo pipefail

work="$(cd "$(dirname "$0")/.." && pwd)"
mkdir -p "$work/shots"

if [[ -n ${SSH_CONNECTION:-} ]]; then
  echo "This is an ssh session, which macOS never lets record the screen." >&2
  echo "Open Terminal on the Mac itself (Spotlight, Terminal) and run the same command there." >&2
  exit 1
fi
if ! "$work/harness/winid" --allowed; then
  case ${TERM_PROGRAM:-} in
    Apple_Terminal) app=Terminal ;;
    iTerm.app) app=iTerm ;;
    *) app=${TERM_PROGRAM:-your terminal app} ;;
  esac
  echo "$app may not record the screen yet. To allow it:" >&2
  echo "  1. System Settings, Privacy & Security, Screen & System Audio Recording." >&2
  echo "  2. Turn on $app." >&2
  echo "  3. Quit $app completely (Cmd+Q), open it again and rerun this command." >&2
  exit 1
fi
echo "capturing the test app's windows on request; leave this open, Ctrl-C to stop"
while :; do
  for request in "$work/shots"/*.request; do
    [[ -e $request ]] || continue
    name="${request%.request}"
    rm -f "$request"
    n=0
    for id in $(bash "$work/harness/driver.sh" window || true); do
      n=$((n + 1))
      if screencapture -x -o -l "$id" "$name$([[ $n == 1 ]] || echo "-$n").png"; then
        echo "captured $(basename "$name")"
      else
        echo "screencapture failed for window $id; is the test app on screen and not minimised?" | tee "$name.none"
      fi
    done
    ((n)) || echo "no test app window" | tee "$name.none"
  done
  sleep 1
done
