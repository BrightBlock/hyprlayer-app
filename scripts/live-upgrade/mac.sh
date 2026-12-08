#!/usr/bin/env bash
# Drives the Mac test app from here. Verbs marked * change what is on screen: announce each first.
#   mac.sh push                  send the on-Mac scripts
#   mac.sh clean                 stop the test app and delete its HOME
#   mac.sh install <variant>     copy the app out of the variant's dmg into the test HOME's Applications
#  *mac.sh launch                open it, pointed at staging
#  *mac.sh quit                  quit the app (its server stays)
#   mac.sh stop-server           stop the server, before editing the profile
#   mac.sh shot <png>            ask capture.sh (running in a Terminal on the Mac) for the window
#   mac.sh agent-build           put the slow claude stand-in in the test HOME, clearing its log
#   mac.sh agents                app, server and stand-in processes, and its turns
#   mac.sh collect <dir>         snapshot the bundle, profile, processes and logs
# Clicks on the Mac are the person's own: ssh has no Accessibility permission.
set -euo pipefail
. "$(dirname "$0")/lib.sh"

driver() { mac_ssh "zsh -lc 'bash $LIVE_MAC_WORK/harness/driver.sh $*'"; }

case ${1:-} in
  push)
    mac_ssh "mkdir -p $LIVE_MAC_WORK/harness $LIVE_MAC_WORK/shots"
    mac_scp "$LIVE_DIR/mac/." "hl-live-mac:$LIVE_MAC_WORK/harness/"
    mac_ssh "swiftc -O -o $LIVE_MAC_WORK/harness/winid $LIVE_MAC_WORK/harness/winid.swift"
    ;;
  clean | quit | stop-server | agent-build | agents) driver "$1" ;;
  install) driver install "${2:?variant}" ;;
  launch) driver launch "$LIVE_BASE/" ;;
  shot)
    png=${2:?png}
    name="$(basename "$png" .png)"
    mac_ssh "cd $LIVE_MAC_WORK/shots && rm -f $name.png $name.none && find . -name '$name-*.png' -delete && touch $name.request"
    for _ in $(seq 30); do
      mac_ssh "test -e $LIVE_MAC_WORK/shots/$name.png -o -e $LIVE_MAC_WORK/shots/$name.none" && break
      sleep 1
    done
    mkdir -p "$(dirname "$png")"
    mac_scp "hl-live-mac:$LIVE_MAC_WORK/shots/$name.png" "$png" ||
      die "no capture: $(mac_ssh "cat $LIVE_MAC_WORK/shots/$name.none 2>/dev/null" || echo "is capture.sh running on the Mac?")"
    echo "$png"
    ;;
  collect)
    out=${2:?dir}
    driver collect >/dev/null
    mkdir -p "$out"
    mac_scp "hl-live-mac:$LIVE_MAC_WORK/snapshot.tgz" "$out/snapshot.tgz"
    tar --warning=no-unknown-keyword -xzf "$out/snapshot.tgz" -C "$out"
    rm "$out/snapshot.tgz"
    ;;
  *) sed -n '2,13p' "$0" >&2; exit 2 ;;
esac
