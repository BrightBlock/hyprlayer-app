#!/usr/bin/env bash
# Cuts a desktop release: checks, sets crates/hyprlayer-desktop's version, then commits and tags it locally.
#   scripts/desktop/release.sh <rc|promote|patch|minor|major|x.y.z[-rc.N]>
# rc cuts the next minor's -rc.1, or -rc.N+1 after an rc. promote turns the newest rc into its final and
# refuses if anything but the changelog and the version changed since. Pushes nothing: publish.sh does.
set -euo pipefail

cd "$(dirname "$0")/../.."
BUMP=${1:-}
[[ -n $BUMP ]] || { sed -n '3p' "$0" >&2; exit 2; }

say() { printf '\033[1;36m→ %s\033[0m\n' "$*"; }
ok() { printf '\033[1;32m✓ %s\033[0m\n' "$*"; }
warn() { printf '\033[1;33m! %s\033[0m\n' "$*" >&2; }
die() { printf '\033[1;31m✗ %s\033[0m\n' "$*" >&2; exit 1; }

V=scripts/desktop/version.sh
CHANGELOG=changelog.json
DESKTOP_TOML=crates/hyprlayer-desktop/Cargo.toml

[[ -z "$(git status --porcelain | grep -v " $CHANGELOG\$" || true)" ]] \
  || die "the working tree has changes besides $CHANGELOG: commit or stash them first"
BRANCH="$(git rev-parse --abbrev-ref HEAD)"
[[ $BRANCH == main ]] || die "releases are cut from main only (on $BRANCH)"
say "Fetching origin"
git fetch -q origin main --tags || die "could not fetch origin"
[[ "$(git rev-parse HEAD)" == "$(git rev-parse origin/main)" ]] \
  || die "HEAD is not origin/main: pull, or publish the release already cut (scripts/desktop/publish.sh)"

NEWEST="$(git tag -l 'v*' | sed 's/^v//' | "$V" newest)"
NEW="$("$V" next "$BUMP" "$NEWEST")" || die "cannot cut '$BUMP' after v$NEWEST"
CUR="$("$V" current)"
[[ $CUR == "$NEWEST" || $CUR == "$NEW" ]] \
  || die "$DESKTOP_TOML says $CUR, but the newest tag is v$NEWEST: tag or fix the version by hand first"
say "Cutting v$NEW (the newest tag is v$NEWEST)"

if [[ $BUMP == promote ]]; then
  CHANGED="$(git diff --name-only "v$NEWEST" HEAD | grep -vxF -e "$CHANGELOG" -e "$DESKTOP_TOML" -e Cargo.lock || true)"
  [[ -z $CHANGED ]] || die "promote ships v$NEWEST's code, but these changed since: $(echo $CHANGED). Cut another rc."
fi

# The server is versioned apart from the app (ADR-0009) and never takes an rc. These paths match
# scripts/release.sh's, the Tauri app's cut, which stops at the first desktop stable.
SERVER_VERSION="$(sed -nE 's/^version = "(.*)"$/\1/p' crates/hyprlayer-server/Cargo.toml)"
[[ $SERVER_VERSION =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] \
  || die "crates/hyprlayer-server's version '$SERVER_VERSION' is not x.y.z: the server never takes an rc"
SERVER_TAG="server-v$SERVER_VERSION"
SERVER_PATHS=(crates/hyprlayer-server crates/hyprlayer-core crates/hyprlayer-models crates/hyprlayer-proto
  crates/ghostty-vt vendor/libghostty-vt vendor/portable-pty)
NEW_SERVER=1
if git rev-parse -q --verify "refs/tags/$SERVER_TAG" >/dev/null; then
  NEW_SERVER=0
  if ! git diff --quiet "$SERVER_TAG" HEAD -- "${SERVER_PATHS[@]}"; then
    git diff --stat "$SERVER_TAG" HEAD -- "${SERVER_PATHS[@]}" | tail -n 5 >&2
    die "server code changed since $SERVER_TAG, but crates/hyprlayer-server is still $SERVER_VERSION. Bump it, and raise MIN_SERVER_VERSION in crates/hyprlayer-client/src/server_version.rs if the app needs the change."
  fi
  say "hyprlayer-server $SERVER_VERSION is unchanged since $SERVER_TAG: no server release"
else
  say "hyprlayer-server $SERVER_VERSION is new: this release tags and publishes $SERVER_TAG"
fi

# OK when the entry is complete. A missing entry gets a stub, or for a promote the rc entries' notes,
# and stops the cut for review.
CL_STATUS="$(node -e '
  const fs = require("fs");
  const [file, v, promote] = process.argv.slice(1);
  let j;
  try { j = JSON.parse(fs.readFileSync(file, "utf8")); }
  catch (e) { if (e.code !== "ENOENT") throw e; j = { versions: [] }; }
  if (!Array.isArray(j.versions)) j.versions = [];
  const today = new Date().toISOString().slice(0, 10);
  const save = () => fs.writeFileSync(file, JSON.stringify(j, null, 2) + "\n");
  let top = j.versions[0];
  if (!top || top.version !== v) {
    const rcs = j.versions.filter((e) => typeof e?.version === "string" && e.version.startsWith(v + "-rc."));
    const notes = [...new Set(rcs.slice().reverse().flatMap((e) => (Array.isArray(e.notes) ? e.notes : []))
      .map((n) => String(n).trim()).filter(Boolean))];
    const prefill = promote === "1" && rcs.length > 0;
    j.versions.unshift({ version: v, date: today, summary: prefill ? rcs[0].summary ?? "" : "", notes: prefill ? notes : [""] });
    save();
    process.stdout.write(prefill ? "PREFILLED" : "INCOMPLETE");
    process.exit(0);
  }
  top.date = today;
  save();
  const summary = typeof top.summary === "string" ? top.summary.trim() : "";
  const notes = Array.isArray(top.notes) && top.notes.some((n) => typeof n === "string" && n.trim());
  if (!summary || !notes) { process.stdout.write("INCOMPLETE"); process.exit(0); }
  if (summary.split(/\s+/).length > 15) process.stderr.write("  ⚠ summary >15 words: it renders in a narrow card.\n");
  process.stdout.write("OK");
' "$CHANGELOG" "$NEW" "$([[ $BUMP == promote ]] && echo 1 || echo 0)")"
case $CL_STATUS in
  OK) ok "$CHANGELOG has the $NEW entry" ;;
  PREFILLED) die "$CHANGELOG's new $NEW entry holds the rc entries' summary and notes: edit them for the release, then re-run: scripts/desktop/release.sh $BUMP" ;;
  *) die "$CHANGELOG needs the $NEW entry: write the stub's \"summary\" (15 words at most) and at least one \"notes\" bullet, both user-facing, then re-run: scripts/desktop/release.sh $BUMP" ;;
esac

# Runs even with RELEASE_SKIP_CHECKS: an app calling RPCs its MIN_SERVER_VERSION lacks breaks at runtime.
node scripts/check-server-compat.mjs
if [[ ${RELEASE_SKIP_CHECKS:-} == 1 ]]; then
  warn "RELEASE_SKIP_CHECKS=1: skipping the gate"
elif [[ "$(uname -s)" == Darwin && ${GATE_HOST:-} != local ]]; then
  say "Gate on the Linux test host (GATE_HOST=local runs it here)"
  scripts/remote-host.sh run 'bash scripts/desktop/gate.sh'
else
  say "Gate"
  bash scripts/desktop/gate.sh
fi

say "Setting the desktop version to $NEW"
# awk, not sed -i: this runs on macOS too. The first version line is the [package] one.
awk -v v="$NEW" '!done && /^version = / { print "version = \"" v "\""; done = 1; next } { print }' \
  "$DESKTOP_TOML" >"$DESKTOP_TOML.new" && mv "$DESKTOP_TOML.new" "$DESKTOP_TOML"
awk -v v="$NEW" 'prev == "name = \"hyprlayer-desktop\"" && /^version = / { $0 = "version = \"" v "\"" } { print; prev = $0 }' \
  Cargo.lock >Cargo.lock.new && mv Cargo.lock.new Cargo.lock
[[ "$("$V" current)" == "$NEW" ]] || die "$DESKTOP_TOML did not take $NEW"
grep -A1 -xF 'name = "hyprlayer-desktop"' Cargo.lock | grep -qxF "version = \"$NEW\"" \
  || die "Cargo.lock did not take hyprlayer-desktop $NEW"

git add "$CHANGELOG" "$DESKTOP_TOML" Cargo.lock
# The version and changelog can already be on main (the first rc), so there may be nothing to commit.
if git diff --cached --quiet; then
  say "$DESKTOP_TOML and $CHANGELOG already say $NEW: tagging HEAD"
else
  git commit -q -m "release: v$NEW"
fi
git tag "v$NEW"
[[ $NEW_SERVER == 0 ]] || git tag "$SERVER_TAG"

echo ""
ok "Tagged v$NEW$([[ $NEW_SERVER == 1 ]] && echo " and $SERVER_TAG")"
echo "  Rehearse: scripts/desktop/publish.sh --dry-run"
echo "  Publish:  scripts/desktop/publish.sh"
"$V" is-rc "$NEW" \
  || warn "From now on scripts/release.sh and scripts/release-local.sh must not run: they would put a Tauri build in updates/latest.json."
