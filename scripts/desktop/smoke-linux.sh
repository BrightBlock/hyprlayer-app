#!/usr/bin/env bash
# Installs the GPUI desktop's Linux packages on clean distro containers, checks what each laid down, and on
# Arch launches the app under Xvfb with software Vulkan until it reaches its server:
#   scripts/desktop/smoke-linux.sh <packages-dir> [out-dir]
# <packages-dir> is a build-linux.sh output; the version is crates/hyprlayer-desktop's.
set -euo pipefail

cd "$(dirname "$0")/../.."

PKGS="${1:?usage: smoke-linux.sh <packages-dir> [out-dir]}"
OUT="${2:-target/smoke/desktop-linux}"
. packaging/desktop/names.env
VERSION="$(scripts/desktop/version.sh current)"
DEB="$(scripts/desktop/version.sh asset deb "$VERSION")"
RPM="$(scripts/desktop/version.sh asset rpm "$VERSION")"
mkdir -p "$OUT"
PKGS="$(cd "$PKGS" && pwd)"
OUT="$(cd "$OUT" && pwd)"

# name, base image, install path
TARGETS=(
  "ubuntu-24.04 ubuntu:24.04 deb"
  "debian-13 debian:trixie-slim deb"
  "fedora fedora:latest rpm"
  "arch archlinux:base-devel aur"
)

PIDS=()
for t in "${TARGETS[@]}"; do
  read -r name base mode <<<"$t"
  (
    # A derived tag, because `docker run --platform` would re-point the shared base tag.
    printf 'FROM %s\n' "$base" | docker build --quiet --platform linux/amd64 -t "hyprlayer-smoke/$name" - >/dev/null
    docker run --rm --platform linux/amd64 \
      --env "VERSION=$VERSION" --env "DEB=$DEB" --env "RPM=$RPM" --env "AUR=$AUR_RC" \
      --env "PACKAGE=$LINUX_PACKAGE" --env "LIB_DIR=$LINUX_LIB_DIR" --env "BIN=$LINUX_BIN" \
      --env "COMPAT_BIN=$LINUX_COMPAT_BIN" --env "IDENTIFIER=$IDENTIFIER" \
      --volume "$PKGS:/pkg:ro" --volume "$OUT:/out" \
      --volume "$PWD/scripts/desktop/smoke-linux-host.sh:/smoke.sh:ro" \
      "hyprlayer-smoke/$name" sh /smoke.sh "$mode"
  ) >"$OUT/$name.log" 2>&1 &
  PIDS+=("$!:$name")
done

failed=0
for p in "${PIDS[@]}"; do
  name="${p#*:}"
  if wait "${p%%:*}"; then
    printf '\033[1;32m✓ %s\033[0m\n' "$name"
  else
    printf '\033[1;31m✗ %s — %s\033[0m\n' "$name" "$OUT/$name.log"
    failed=1
  fi
  grep -E '^(PASS|FAIL)' "$OUT/$name.log" | sed 's/^/    /' || true
done
exit "$failed"
