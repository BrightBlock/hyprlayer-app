#!/usr/bin/env bash
# Builds variants' Windows installers in the builder containers (Docker on this machine), then has the Mac
# minisign each with the updater key. Into $HL_LIVE_ROOT/artifacts/win/<variant>/.
#   build-win.sh <variant>…
set -euo pipefail
. "$(dirname "$0")/lib.sh"
(($#)) || die "usage: build-win.sh <variant>…"
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-8}"

cd "$LIVE_REPO"
for variant; do
  version="$(live_version "$variant")"
  out="$LIVE_ARTIFACTS/win/$variant"
  rm -rf "$out"
  mkdir -p "$out"
  commit="$("$LIVE_DIR/source.sh" "$variant")"
  say "$variant $version: building the Windows installer from $commit"
  if [[ $(live_kind "$variant") == tauri ]]; then
    tgz="$(mktemp --suffix=.tgz)"
    git archive --format=tar.gz -o "$tgz" "$commit"
    scripts/builders/run.sh windows "$tgz" "$out"
    rm -f "$tgz"
  else
    scripts/desktop/build-windows.sh --ref "$commit" --features "$LIVE_GPUI_FEATURES" --out "$out"
  fi
  setup=("$out"/*-setup.exe)
  [[ -f ${setup[0]} ]] || die "$variant: no setup exe in $out"
  say "$variant: minisigning on the Mac"
  mac_ssh "mkdir -p $LIVE_MAC_WORK/win/$variant $LIVE_MAC_WORK/harness"
  mac_scp "$LIVE_DIR/mac/minisign.sh" "hl-live-mac:$LIVE_MAC_WORK/harness/"
  mac_scp "${setup[0]}" "hl-live-mac:$LIVE_MAC_WORK/win/$variant/"
  name="$(basename "${setup[0]}")"
  mac_ssh "zsh -lc 'bash $LIVE_MAC_WORK/harness/minisign.sh $LIVE_MAC_WORK/win/$variant/$name'"
  mac_scp "hl-live-mac:$LIVE_MAC_WORK/win/$variant/$name.sig" "$out/"
done
