#!/usr/bin/env bash
# Prints a throwaway commit holding a GPUI variant's source: its ref with only the version (and changelog entry)
# changed. No branch or working tree is touched. Released Tauri variants (v093, v094) are fetched as binaries
# with `stage.sh fetch-release`, not built from source.
#   source.sh <rc1|rc2|stable>
set -euo pipefail
. "$(dirname "$0")/lib.sh"

variant=${1:?usage: source.sh <rc1|rc2|stable>}
[[ $(live_kind "$variant") == gpui ]] || die "$variant is a released Tauri binary; fetch it with stage.sh fetch-release $variant"
version="$(live_version "$variant")"
ref=$LIVE_GPUI_REF
files=(crates/hyprlayer-desktop/Cargo.toml Cargo.lock changelog.json)
server=
if [[ $variant == rc2 && -n $LIVE_RC2_SERVER_VERSION ]]; then
  server=$LIVE_RC2_SERVER_VERSION
  files+=(crates/hyprlayer-server/Cargo.toml)
fi

cd "$LIVE_REPO"
index="$(mktemp -u)"
trap 'rm -f "$index"' EXIT
export GIT_INDEX_FILE="$index"
git read-tree "$ref"
for path in "${files[@]}"; do
  blob="$(git show "$ref:$path" | node "$LIVE_DIR/patch-source.mjs" "$path" "$version" "" "$server" | git hash-object -w --stdin)"
  git update-index --cacheinfo "100644,$blob,$path"
done
git commit-tree "$(git write-tree)" -p "$(git rev-parse "$ref^{commit}")" -m "live-upgrade test source: $variant $version"
