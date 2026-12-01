#!/usr/bin/env bash
# Docker work on nexus-dev (x86_64 Linux over Tailscale) instead of this Mac.
# usage: eval "$(scripts/nexus-dev.sh env)" | nexus-dev.sh sync | ssh <cmd> | run <cmd> | fetch <path> <dest> | win-clippy [clippy args]
set -euo pipefail

ROOT=$(git -C "$(dirname "$0")" rev-parse --show-toplevel)
HOST=nexus-dev.tail576ed2.ts.net
SHIM=$ROOT/scripts/nexus-dev-ssh
# One tree per checkout, so concurrent agents in other worktrees never share it.
SRC=hl-src/$(basename "$ROOT")

on_host() { PATH=$SHIM:$PATH ssh -p 22 "jt@$HOST" "$@"; }

# rsync, not a bind mount: a -v path names a dir on nexus-dev, not on this Mac.
sync_tree() {
  on_host "mkdir -p $SRC"
  rsync -a --delete -e "$SHIM/ssh -p 22" --exclude /target/ --exclude /src-tauri/binaries/ --exclude node_modules/ --exclude .git \
    "$ROOT/" "jt@$HOST:$SRC/"
  echo "/home/jt/$SRC"
}

cmd=${1:-}
shift || true
case "$cmd" in
  env) printf 'export DOCKER_HOST=ssh://jt@%s:22 PATH=%q:$PATH\n' "$HOST" "$SHIM" ;;
  sync) sync_tree ;;
  ssh) on_host "$@" ;;
  # <cmd> runs in the synced tree with cargo and the mise.toml Zig on PATH.
  run)
    src=$(sync_tree | tail -1)
    zig=$(sed -n 's/^zig = "\(.*\)"/\1/p' "$ROOT/mise.toml")
    on_host "cd $src && export PATH=\$HOME/.cargo/bin:\$(mise where zig@$zig):\$PATH && $*"
    ;;
  # Copies <path> (relative to the synced tree) back to <dest> on this machine; more args go to rsync.
  fetch) rsync -a -e "$SHIM/ssh -p 22" "${@:3}" "jt@$HOST:$SRC/$1" "$2" ;;
  win-clippy)
    src=$(sync_tree | tail -1)
    export DOCKER_HOST=ssh://jt@$HOST:22 PATH=$SHIM:$PATH
    rust=$(rustc -V | awk '{print $2}')
    pnpm=$(node -p 'require("'"$ROOT"'/package.json").packageManager.split("@")[1]')
    docker build --quiet --build-arg "RUST_VERSION=$rust" --build-arg "PNPM_VERSION=$pnpm" \
      --tag hyprlayer-builder/windows "$ROOT/scripts/builders/windows" > /dev/null
    args=${*:---workspace --all-targets}
    # tauri-build writes into its crate and wants the sidecar to exist: clippy runs on a copy, with a stub sidecar.
    docker run --rm --init -v "$src:/src:ro" -v hyprlayer-builder-windows-target:/target \
      -v hyprlayer-builder-windows-cargo:/usr/local/cargo/registry --entrypoint bash hyprlayer-builder/windows -c \
      "cp -a /src /work && cd /work && mkdir -p src-tauri/binaries && touch src-tauri/binaries/hyprlayer-server-x86_64-pc-windows-msvc.exe && export CARGO_TARGET_DIR=/target && eval \"\$(cargo xwin env --target x86_64-pc-windows-msvc)\" \
        && cargo clippy --locked --target x86_64-pc-windows-msvc $args -- -D warnings"
    ;;
  *) sed -n 3p "$0" >&2; exit 2 ;;
esac
