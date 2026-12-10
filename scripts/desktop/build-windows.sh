#!/usr/bin/env bash
# Builds the GPUI desktop's Windows installer and bare server from a git ref, under <out>: compiled on the
# Windows build host over ssh, then signed and packed with makensis in the windows builder container.
#   scripts/desktop/build-windows.sh [--ref <rev>] [--features <list>] [--out <dir>]
# Defaults: HEAD, the packaged feature, target/desktop-release/windows. The builds are Authenticode-signed
# when the signing variables are set (docs/RELEASING.md); publish.sh minisigns the setup exe for the updater.
set -euo pipefail

cd "$(dirname "$0")/../.."
REF=HEAD
FEATURES=packaged
OUT=target/desktop-release/windows
while (($#)); do
  case $1 in
    --ref) REF=${2:?}; shift 2 ;;
    --features) FEATURES=${2?}; shift 2 ;;
    --out) OUT=${2:?}; shift 2 ;;
    *) sed -n '4p' "$0" >&2; exit 2 ;;
  esac
done

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
git archive --format=tar.gz -o "$TMP/hyprlayer-src.tgz" "$REF"
# publish.sh's record of what <out> holds, which this build replaces; publish.sh writes it again itself.
rm -f "$OUT/.source"
HYPRLAYER_DESKTOP_FEATURES="$FEATURES" scripts/builders/run.sh windows "$TMP/hyprlayer-src.tgz" "$OUT" --desktop
