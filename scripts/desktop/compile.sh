#!/usr/bin/env bash
# Compiles hyprlayer-native and hyprlayer-server in release for one target, as every native package ships them:
#   compile.sh <target-triple> [features]   (features default to packaged)
# The binaries land in ${CARGO_TARGET_DIR:-target}/<triple>/release.
set -euo pipefail

cd "$(dirname "$0")/../.."
TRIPLE=${1:?usage: compile.sh <target-triple> [features]}
FEATURES=${2-packaged}

# Lets packaging be checked before the packaged feature lands; publish.sh refuses a build without it.
if [[ ",$FEATURES," == *,packaged,* ]] && ! grep -qE '^packaged *=' crates/hyprlayer-desktop/Cargo.toml; then
  echo "compile.sh: hyprlayer-desktop has no packaged feature, so this build has no updater and is no release" >&2
  FEATURES=$(tr , '\n' <<<"$FEATURES" | grep -vx packaged | paste -sd, - || true)
fi

# A static CRT, so neither exe needs the VC++ redistributable (build-server-sidecar.mjs does the same).
# RUSTFLAGS only here: on Linux it would mask the builder's per-target sysroot flags.
[[ $TRIPLE != *windows* ]] || export RUSTFLAGS="${RUSTFLAGS:-} -C target-feature=+crt-static"

# Two builds, so the server's dependencies resolve the features a standalone server build gets.
cargo build --release --locked --target "$TRIPLE" -p hyprlayer-desktop --features "$FEATURES"
cargo build --release --locked --target "$TRIPLE" -p hyprlayer-server
