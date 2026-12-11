#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."
BUMP='' HEADLESS=0
for arg; do
  case "$arg" in
    -y | --yes) HEADLESS=1 ;;
    -*) echo "usage: scripts/release.sh [--yes] [patch|minor|major|x.y.z]" >&2; exit 2 ;;
    *) BUMP="$arg" ;;
  esac
done
BUMP="${BUMP:-patch}"
[[ -t 0 ]] || HEADLESS=1
DESKTOP_NEWEST="$(git tag -l 'v*' | sed 's/^v//' | scripts/desktop/version.sh newest)"
[[ "$(scripts/desktop/version.sh cmp "$DESKTOP_NEWEST" 0.10.0)" == -1 ]] || { echo "✗ v$DESKTOP_NEWEST is a GPUI desktop release, which owns updates/latest.json: release with scripts/desktop/release.sh"; exit 1; }

if [[ -n "$(git status --porcelain | grep -v ' changelog\.json$' || true)" ]]; then
  echo "✗ working tree dirty (other than changelog.json) — commit or stash first"
  exit 1
fi
BRANCH="$(git rev-parse --abbrev-ref HEAD)"
if [[ "$BRANCH" != "main" ]]; then
  echo "✗ releases are cut from main only (currently on $BRANCH)"
  exit 1
fi

# Runs even with RELEASE_SKIP_CHECKS: an app calling RPCs its MIN_SERVER_VERSION lacks breaks at runtime.
node scripts/check-server-compat.mjs

if [[ "${RELEASE_SKIP_CHECKS:-}" != "1" ]]; then
  echo "→ Verification gate (one cargo nextest run with local and container E2E, library targets, typecheck, lint, vitest)…"
  step() { local start=$SECONDS; "$@"; echo "  ⏱ $*: $((SECONDS - start))s"; }
  if [[ "$(uname -s)" == Darwin && "${GATE_HOST:-}" != local ]]; then
    # The container tier runs on the test host's Docker: the Rust half runs there, and its bindings.ts comes back.
    echo "  the Rust tests run on the Linux test host (GATE_HOST=local runs them here)"
    # Before the sync, which would rewrite the tree under a gate already running from this checkout.
    scripts/remote-host.sh gate-probe
    step scripts/remote-host.sh run 'bash scripts/gate-tests-tauri.sh'
    scripts/remote-host.sh fetch src/lib/bindings.ts src/lib/bindings.ts
  else
    bash scripts/gate-tests-tauri.sh
  fi
  step pnpm typecheck
  step pnpm lint
  step pnpm test
  if [[ -n "$(git status --porcelain -- src/lib/bindings.ts)" ]]; then
    echo "✗ src/lib/bindings.ts drifted — the test run regenerated it. Commit the diff first."
    exit 1
  fi
else
  echo "⚠ RELEASE_SKIP_CHECKS=1 — skipping the verification gate"
fi

# The server is versioned apart from the app (ADR-0009): a release ships a new
# one only when crates/hyprlayer-server's version has no server-v tag yet, and
# any server-side change since the last one must come with that bump.
SERVER_VERSION="$(sed -nE 's/^version = "(.*)"$/\1/p' crates/hyprlayer-server/Cargo.toml)"
[[ -n "$SERVER_VERSION" ]] || { echo "✗ no version line in crates/hyprlayer-server/Cargo.toml"; exit 1; }
SERVER_TAG="server-v$SERVER_VERSION"
SERVER_PATHS=(crates/hyprlayer-server crates/hyprlayer-core crates/hyprlayer-models crates/hyprlayer-proto
  crates/ghostty-vt vendor/libghostty-vt vendor/portable-pty)
NEW_SERVER=1
if git rev-parse -q --verify "refs/tags/$SERVER_TAG" >/dev/null; then
  NEW_SERVER=0
  if ! git diff --quiet "$SERVER_TAG" HEAD -- "${SERVER_PATHS[@]}"; then
    echo "✗ server code changed since $SERVER_TAG, but crates/hyprlayer-server is still $SERVER_VERSION."
    echo "  Bump its version, and raise MIN_SERVER_VERSION in crates/hyprlayer-client/src/server_version.rs"
    echo "  if this app needs the change. Changed:"
    git diff --stat "$SERVER_TAG" HEAD -- "${SERVER_PATHS[@]}" | tail -n 5
    exit 1
  fi
  echo "→ hyprlayer-server $SERVER_VERSION unchanged since $SERVER_TAG — no server release"
else
  echo "→ hyprlayer-server $SERVER_VERSION is new — this release publishes $SERVER_TAG"
fi

CUR="$(node -p 'require("./package.json").version')"
case "$BUMP" in
  patch) NEW=$(awk -F. -v OFS=. '{$3++; print}' <<<"$CUR") ;;
  minor) NEW=$(awk -F. -v OFS=. '{$2++; $3=0; print}' <<<"$CUR") ;;
  major) NEW=$(awk -F. -v OFS=. '{$1++; $2=0; $3=0; print}' <<<"$CUR") ;;
  *)     NEW="$BUMP" ;;
esac
echo "→ Bumping $CUR → $NEW"

CL_ARGS=("$NEW" --since "v$CUR" --rerun "./scripts/release.sh $BUMP")
[[ "$HEADLESS" == 0 ]] || CL_ARGS+=(--headless)
node scripts/changelog-entry.mjs "${CL_ARGS[@]}"

set_json_version() {
  node -e "const fs=require('fs');const f=process.argv[1];const j=JSON.parse(fs.readFileSync(f));j.version=process.argv[2];fs.writeFileSync(f,JSON.stringify(j,null,2)+'\n')" "$1" "$NEW"
}
set_json_version package.json
set_json_version src-tauri/tauri.conf.json

sed -i.bak -E "s/^version = \".*\"/version = \"$NEW\"/" Cargo.toml
rm Cargo.toml.bak

cargo update -p hyprlayer-app -p hyprlayer-core >/dev/null 2>&1 || true

git add package.json Cargo.toml Cargo.lock src-tauri/tauri.conf.json changelog.json
git commit -m "release: v$NEW"
git tag "v$NEW"
[[ "$NEW_SERVER" == "1" ]] && git tag "$SERVER_TAG"

echo ""
echo "✓ Tagged v$NEW."
[[ "$NEW_SERVER" == "1" ]] && echo "✓ Tagged $SERVER_TAG."
echo "  Publish (all three):   ./scripts/release-local.sh"
echo "  Publish (skip Linux):  ./scripts/release-local.sh --no-linux"
echo "  Publish (mac only):    ./scripts/release-local.sh --mac-only"
