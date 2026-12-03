#!/usr/bin/env bash
# Builds the GPUI desktop's Linux packages from a git ref in the linux builder container: the deb, the rpm,
# the bare server, and the AUR PKGBUILDs with their .SRCINFO, under <out>/ and <out>/aur/<pkgname>/.
#   scripts/desktop/build-linux.sh [--ref <rev>] [--features <list>] [--out <dir>]
# Defaults: HEAD, the packaged feature, target/desktop-release/linux.
set -euo pipefail

cd "$(dirname "$0")/../.."
REF=HEAD
FEATURES=packaged
OUT=target/desktop-release/linux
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
HYPRLAYER_DESKTOP_FEATURES="$FEATURES" scripts/builders/run.sh linux "$TMP/hyprlayer-src.tgz" "$OUT" --desktop
