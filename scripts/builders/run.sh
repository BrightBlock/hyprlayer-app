#!/usr/bin/env bash
# Builds the Linux hyprlayer-server alone in the Linux builder container, for stage-server-binary.sh. The desktop
# legs are `cargo xtask build <linux|windows>`.
#   scripts/builders/run.sh linux <source.tgz> <out-dir> --server-only
# Containers run on the Docker host's own architecture (HYPRLAYER_BUILDER_PLATFORM overrides).
set -euo pipefail

cd "$(dirname "$0")/../.."

USAGE="usage: run.sh linux <source.tgz> <out-dir> --server-only"
PLATFORM="${1:?$USAGE}"
SRC_TGZ="${2:?$USAGE}"
OUT="${3:?$USAGE}"
MODE="${4:-}"

[[ "$PLATFORM" == "linux" && "$MODE" == "--server-only" ]] || { echo "$USAGE" >&2; exit 1; }
[[ -f "$SRC_TGZ" ]] || { echo "no source tarball at $SRC_TGZ" >&2; exit 1; }
# An ssh session on the Mac lacks Docker Desktop's bin dir, where its credential helper lives.
DOCKER_BIN=/Applications/Docker.app/Contents/Resources/bin
[[ "$(uname -s)" != Darwin || ! -d $DOCKER_BIN ]] || PATH="$DOCKER_BIN:$PATH"
docker info >/dev/null 2>&1 || { echo "Docker is not running" >&2; exit 1; }

# The host's rustc, so every leg compiles with the same toolchain.
RUST_VERSION="$(rustc -V | awk '{print $2}')"
IMAGE="hyprlayer-builder/$PLATFORM"
RUN_LABEL="hyprlayer-builder.run=${HYPRLAYER_BUILDER_RUN:-run-$$}"
case "$(docker info --format '{{.Architecture}}')" in
  aarch64 | arm64) HOST_PLATFORM=linux/arm64 ;;
  *) HOST_PLATFORM=linux/amd64 ;;
esac
BUILDER_PLATFORM="${HYPRLAYER_BUILDER_PLATFORM:-$HOST_PLATFORM}"

echo "==> Preparing $IMAGE (rust $RUST_VERSION, $BUILDER_PLATFORM)"
docker build --quiet --platform "$BUILDER_PLATFORM" \
  --build-arg "RUST_VERSION=$RUST_VERSION" \
  --tag "$IMAGE" "scripts/builders/$PLATFORM" >/dev/null

IN="$(mktemp -d)"
trap 'rm -rf "${IN:?}"' EXIT
cp "$SRC_TGZ" "$IN/hyprlayer-src.tgz"
mkdir -p "$OUT"
OUT="$(cd "$OUT" && pwd)"

# Named volumes, not bind mounts: a cargo target dir on a macOS file share is slow, and these stay warm across
# releases. The entrypoint's bash ignores signals as PID 1, so --init with TINI_KILL_PROCESS_GROUP signals its group.
docker run --rm --init --env TINI_KILL_PROCESS_GROUP=1 --label "$RUN_LABEL" --platform "$BUILDER_PLATFORM" \
  --env CARGO_BUILD_JOBS \
  --volume "$IN:/in:ro" \
  --volume "$OUT:/out" \
  --volume "hyprlayer-builder-$PLATFORM-target:/target" \
  --volume "hyprlayer-builder-$PLATFORM-cargo:/usr/local/cargo/registry" \
  --volume "hyprlayer-builder-$PLATFORM-cache:/root/.cache" \
  --entrypoint bash "$IMAGE" /usr/local/bin/hyprlayer-build-server
