#!/usr/bin/env bash
# Compiles variants on the Mac over ssh, unsigned, into <work>/unsigned/<variant>/Hyprlayer.app. Developer ID
# signing needs the login keychain, so sign-mac.sh does it from a Terminal on the Mac.
#   build-mac.sh <variant>…
set -euo pipefail
. "$(dirname "$0")/lib.sh"
(($#)) || die "usage: build-mac.sh <variant>…"

mac_ssh "mkdir -p $LIVE_MAC_WORK/unsigned $LIVE_MAC_WORK/harness"
mac_scp "$LIVE_DIR/mac/." "hl-live-mac:$LIVE_MAC_WORK/harness/"
for variant; do
  commit="$("$LIVE_DIR/source.sh" "$variant")"
  say "$variant $(live_version "$variant"): sending source $commit"
  # One source dir for every variant, so the cargo target dir stays warm.
  git -C "$LIVE_REPO" archive "$commit" |
    mac_ssh "rm -rf $LIVE_MAC_WORK/src && mkdir -p $LIVE_MAC_WORK/src && tar -x -m -C $LIVE_MAC_WORK/src"
  say "$variant: building"
  mac_ssh "zsh -lc 'bash $LIVE_MAC_WORK/harness/compile.sh $(live_kind "$variant") $variant $(live_version "$variant") $LIVE_GPUI_FEATURES'"
done
