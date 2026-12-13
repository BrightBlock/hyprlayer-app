#!/usr/bin/env bash
# Docker work on the Linux test host (x86_64, HL_LINUX_HOST in scripts/hosts.env.example) instead of this Mac.
# usage: eval "$(scripts/remote-host.sh env)" | remote-host.sh sync | ssh <cmd> | run <cmd> | fetch <path> <dest> | gate-probe | win-clippy [clippy args]
set -euo pipefail

ROOT=$(git -C "$(dirname "$0")" rev-parse --show-toplevel)
. "$ROOT/scripts/hosts.sh"
hl_need HL_LINUX_HOST HL_LINUX_USER
DEST=$HL_LINUX_USER@$HL_LINUX_HOST
SHIM=$ROOT/scripts/remote-host-ssh
# One tree and one cargo target volume per checkout: cargo trusts mtimes, so a shared target reuses other branches' builds.
SRC=hl-src/$(basename "$ROOT")
KEY=$(basename "$ROOT" | tr -c 'A-Za-z0-9_.\n-' -)

on_host() { PATH=$SHIM:$PATH ssh -p 22 "$DEST" "$@"; }

# rsync, not a bind mount: a -v path names a dir on the test host, not on this Mac.
# Only git's tracked and unignored files, plus dist (src-tauri's frontendDist must exist to compile): an ignored dir
# (agents' worktrees, archived contexts) can hold tens of GB. The prune replaces --delete, which macOS's openrsync skips
# under --files-from.
sync_tree() {
  local list
  list=$(mktemp)
  { git -C "$ROOT" ls-files -co --exclude-standard -z; [[ ! -d $ROOT/dist ]] || (cd "$ROOT" && find dist -type f -print0); } |
    while IFS= read -r -d '' f; do
      [[ -e $ROOT/$f || -L $ROOT/$f ]] && printf '%s\0' "$f"
    done >"$list"
  home=$(on_host "mkdir -p $SRC && pwd")
  rsync -a -0 --files-from="$list" -e "$SHIM/ssh -p 22" "$ROOT/" "$DEST:$SRC/"
  on_host "python3 -c \"\$(echo $(base64 <"$ROOT/scripts/remote-host-prune.py" | tr -d '\n') | base64 -d)\" $SRC" <"$list"
  rm -f "$list"
  echo "$home/$SRC"
}

cmd=${1:-}
shift || true
case "$cmd" in
  env) printf 'export DOCKER_HOST=ssh://%s:22 PATH=%q:$PATH\n' "$DEST" "$SHIM" ;;
  sync) sync_tree ;;
  ssh) on_host "$@" ;;
  # <cmd> runs in the synced tree with cargo and the mise.toml Zig on PATH (scripts/zig.sh's hl_toolchain, so a
  # session without mise on PATH still finds them), under bash whatever the login shell: base64, which every shell
  # passes through unchanged.
  run)
    src=$(sync_tree | tail -1)
    script=$(printf 'cd %q || exit 1\n. scripts/zig.sh && hl_toolchain "$PWD" || exit 1\n%s\n' "$src" "$*" | base64 | tr -d '\n')
    on_host "bash -c \"\$(echo $script | base64 -d)\""
    ;;
  # Copies <path> (relative to the synced tree) back to <dest> on this machine; more args go to rsync.
  fetch) rsync -a -e "$SHIM/ssh -p 22" "${@:3}" "$DEST:$SRC/$1" "$2" ;;
  # Fails unless the host's release-gate lock (scripts/gate-lock.pl) is free. Syncs nothing. The script goes in argv, and
  # only its own answer passes: an empty program, from a stdin or payload that never arrived, would exit 0 too.
  gate-probe)
    answer=$(on_host "perl -e \"\$(echo $(base64 <"$ROOT/scripts/gate-lock.pl" | tr -d '\n') | base64 -d)\" probe")
    [[ $answer == "gate-lock: free" ]] || { echo "✗ the test host did not report its release-gate lock free${answer:+: $answer}" >&2; exit 1; }
    ;;
  win-clippy)
    src=$(sync_tree | tail -1)
    export DOCKER_HOST=ssh://$DEST:22 PATH=$SHIM:$PATH
    rust=$(rustc -V | awk '{print $2}')
    pnpm=$(sed -n 's/^ *"packageManager": *"pnpm@\([^"]*\)".*/\1/p' "$ROOT/package.json")
    docker build --quiet --build-arg "RUST_VERSION=$rust" --build-arg "PNPM_VERSION=$pnpm" \
      --tag hyprlayer-builder/windows "$ROOT/scripts/builders/windows" > /dev/null
    args=${*:---workspace --all-targets}
    # tauri-build writes into its crate and wants the sidecar to exist: clippy runs on a copy, with a stub sidecar.
    "$ROOT/scripts/sweep-target-volumes.sh" "hyprlayer-builder-windows-target-$KEY"
    docker run --rm --init -v "$src:/src:ro" \
      --mount "type=volume,src=hyprlayer-builder-windows-target-$KEY,dst=/target,volume-label=hyprlayer.per-checkout=1" \
      -v hyprlayer-builder-windows-cargo:/usr/local/cargo/registry --entrypoint bash hyprlayer-builder/windows -c \
      "cp -a /src /work && cd /work && . scripts/zig.sh && hl_zig /work && mkdir -p src-tauri/binaries && touch src-tauri/binaries/hyprlayer-server-x86_64-pc-windows-msvc.exe && export CARGO_TARGET_DIR=/target && eval \"\$(cargo xwin env --target x86_64-pc-windows-msvc)\" \
        && cargo clippy --locked --target x86_64-pc-windows-msvc $args -- -D warnings"
    ;;
  *) sed -n 3p "$0" >&2; exit 2 ;;
esac
