#!/usr/bin/env bash
# Builds one platform's release artifacts in its container, with --server-only just
# the Linux hyprlayer-server, or with --desktop the GPUI desktop's packages (Windows compiles those on the
# Windows build host, scripts/builders/windows/compile-native.sh). The GPUI release runs its own port of the
# --desktop path (`cargo xtask build`); Tauri's release-local.sh and stage-server-binary.sh run this one:
#   scripts/builders/run.sh <windows|linux> <source.tgz> <out-dir> [--server-only|--desktop]
# Containers run on the Docker host's own architecture (HYPRLAYER_BUILDER_PLATFORM overrides).
set -euo pipefail

cd "$(dirname "$0")/../.."

USAGE="usage: run.sh <windows|linux> <source.tgz> <out-dir> [--server-only|--desktop]"
PLATFORM="${1:?$USAGE}"
SRC_TGZ="${2:?$USAGE}"
OUT="${3:?$USAGE}"
MODE="${4:-}"

[[ "$PLATFORM" == "windows" || "$PLATFORM" == "linux" ]] || { echo "$USAGE" >&2; exit 1; }
[[ -z "$MODE" || "$MODE" == "--server-only" || "$MODE" == "--desktop" ]] || { echo "$USAGE" >&2; exit 1; }
[[ "$MODE" != "--server-only" || "$PLATFORM" == "linux" ]] || { echo "--server-only builds the linux server only" >&2; exit 1; }
[[ -f "$SRC_TGZ" ]] || { echo "no source tarball at $SRC_TGZ" >&2; exit 1; }
# An ssh session on the Mac lacks Docker Desktop's bin dir, where its credential helper lives.
DOCKER_BIN=/Applications/Docker.app/Contents/Resources/bin
[[ "$(uname -s)" != Darwin || ! -d $DOCKER_BIN ]] || PATH="$DOCKER_BIN:$PATH"
docker info >/dev/null 2>&1 || { echo "Docker is not running" >&2; exit 1; }

# The Mac's toolchain, so all three legs compile with the same rustc and pnpm.
RUST_VERSION="$(rustc -V | awk '{print $2}')"
# Read without node, so a server or desktop leg runs on a host with none.
PNPM_VERSION="$(sed -n 's/^ *"packageManager": *"pnpm@\([^"]*\)".*/\1/p' package.json)"
[[ -n $PNPM_VERSION ]] || { echo "package.json's packageManager is not pnpm@<version>" >&2; exit 1; }
IMAGE="hyprlayer-builder/$PLATFORM"
# release-local.sh's cleanup removes containers by this label, so only its own.
RUN_LABEL="hyprlayer-builder.run=${HYPRLAYER_BUILDER_RUN:-run-$$}"
case "$(docker info --format '{{.Architecture}}')" in
  aarch64 | arm64) HOST_PLATFORM=linux/arm64 ;;
  *) HOST_PLATFORM=linux/amd64 ;;
esac
BUILDER_PLATFORM="${HYPRLAYER_BUILDER_PLATFORM:-$HOST_PLATFORM}"

echo "==> Preparing $IMAGE (rust $RUST_VERSION, pnpm $PNPM_VERSION, $BUILDER_PLATFORM)"
docker build --quiet --platform "$BUILDER_PLATFORM" \
  --build-arg "RUST_VERSION=$RUST_VERSION" --build-arg "PNPM_VERSION=$PNPM_VERSION" \
  --tag "$IMAGE" "scripts/builders/$PLATFORM" >/dev/null

IN="$(mktemp -d)"
trap 'rm -rf "$IN"' EXIT
cp "$SRC_TGZ" "$IN/hyprlayer-src.tgz"
mkdir -p "$OUT"
OUT="$(cd "$OUT" && pwd)"

# Both legs build at the host's own architecture (on the Mac, arm64 cross-compiling),
# so neither needs Rosetta or QEMU. Named volumes, not bind mounts: a cargo target dir
# on a macOS file share is slow, and these stay warm across releases. The cache volume
# keeps tauri-bundler from re-downloading its NSIS plugin on every run. The entrypoint's
# bash ignores signals as PID 1, so --init with TINI_KILL_PROCESS_GROUP signals its whole group.
case "$MODE" in
  --server-only) RUN=(--entrypoint bash "$IMAGE" /usr/local/bin/hyprlayer-build-server) ;;
  --desktop) RUN=(--entrypoint bash "$IMAGE" /usr/local/bin/hyprlayer-build-desktop) ;;
  *) RUN=("$IMAGE") ;;
esac
CONTAINER=(docker run --rm --init --env TINI_KILL_PROCESS_GROUP=1 --label "$RUN_LABEL" --platform "$BUILDER_PLATFORM")
# The Windows desktop is compiled natively on the Windows build host into $STAGE, so gpui's shaders come from
# fxc.exe, then signed and packed by a container.
STAGE=
if [[ $PLATFORM == windows && $MODE == --desktop ]]; then
  # A half-configured signing setup fails here rather than after the compile.
  scripts/desktop/windows-signing.sh >/dev/null
  STAGE="$(mktemp -d)"
  trap 'rm -rf "$IN" "$STAGE"' EXIT
  scripts/builders/windows/compile-native.sh "$IN/hyprlayer-src.tgz" "$STAGE"
else
  # A variable unset here passes nothing, so each builder keeps its default.
  "${CONTAINER[@]}" \
    --env HYPRLAYER_DESKTOP_FEATURES --env CARGO_BUILD_JOBS \
    --volume "$IN:/in:ro" \
    --volume "$OUT:/out" \
    --volume "hyprlayer-builder-$PLATFORM-target:/target" \
    --volume "hyprlayer-builder-$PLATFORM-cargo:/usr/local/cargo/registry" \
    --volume "hyprlayer-builder-$PLATFORM-pnpm:/pnpm-store" \
    --volume "hyprlayer-builder-$PLATFORM-cache:/root/.cache" \
    "${RUN[@]}"
fi

if [[ -n $STAGE ]]; then
  # Only this container gets the signing credentials, by name, so they stay out of every argument list and
  # image, and out of reach of the compile's build scripts. It mounts none of the compile's volumes.
  "${CONTAINER[@]}" \
    --env AZURE_TENANT_ID --env AZURE_CLIENT_ID --env AZURE_CLIENT_SECRET \
    --env HYPRLAYER_SIGNING_ENDPOINT --env HYPRLAYER_SIGNING_ACCOUNT --env HYPRLAYER_SIGNING_PROFILE \
    --volume "$IN:/in:ro" --volume "$STAGE:/stage:ro" --volume "$OUT:/out" \
    --entrypoint bash "$IMAGE" /usr/local/bin/hyprlayer-package-desktop
fi

if [[ "$PLATFORM" == "linux" && "$MODE" != "--server-only" ]]; then
  if [[ "$MODE" == "--desktop" ]]; then
    AUR_DIRS=($(cd "$OUT" && ls -d aur/*))
  else
    AUR_DIRS=(aur aur-server)
  fi
  echo "==> Rendering .SRCINFO with Arch's makepkg"
  docker build --quiet --platform linux/amd64 --tag hyprlayer-builder/aur scripts/builders/aur >/dev/null
  docker run --rm --init --label "$RUN_LABEL" --platform linux/amd64 --volume "$OUT:/out" hyprlayer-builder/aur \
    "${AUR_DIRS[@]/#//out/}"
  for d in "${AUR_DIRS[@]}"; do
    [[ -s "$OUT/$d/.SRCINFO" ]] || { echo "makepkg produced no $d/.SRCINFO" >&2; exit 1; }
  done
fi
