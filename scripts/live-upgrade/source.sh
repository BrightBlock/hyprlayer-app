#!/usr/bin/env bash
# Prints a throwaway commit holding a variant's source: its ref with only the version (and, where the build
# can't be redirected at run time, the updater endpoint) changed. No branch or working tree is touched.
#   source.sh <v093|v094|rc1|rc2|stable>
set -euo pipefail
. "$(dirname "$0")/lib.sh"

variant=${1:?usage: source.sh <variant>}
version="$(live_version "$variant")"
endpoint=
files=(crates/hyprlayer-desktop/Cargo.toml Cargo.lock changelog.json)
case $variant in
  v093) ref=v0.9.3 endpoint="$LIVE_BASE/latest.json" files=(src-tauri/tauri.conf.json) ;;
  v094)
    ref=$LIVE_BRIDGE_REF files=(src-tauri/tauri.conf.json package.json)
    [[ $LIVE_BRIDGE_OVERRIDE == 1 ]] || endpoint="$LIVE_BASE/latest.json"
    ;;
  *) ref=$LIVE_GPUI_REF ;;
esac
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
  blob="$(git show "$ref:$path" | node "$LIVE_DIR/patch-source.mjs" "$path" "$version" "$endpoint" "$server" | git hash-object -w --stdin)"
  git update-index --cacheinfo "100644,$blob,$path"
done
git commit-tree "$(git write-tree)" -p "$(git rev-parse "$ref^{commit}")" -m "live-upgrade test source: $variant $version"
