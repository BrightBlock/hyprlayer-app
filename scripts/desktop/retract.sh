#!/usr/bin/env bash
# Takes a published desktop release off its update manifest (docs/RELEASING-desktop.md, "Retracting a release"):
#   scripts/desktop/retract.sh [--yes] [--skip <version>]… [--dry-run --fixtures <dir>] <version>
# Puts updates/latest.json (rc.json for a release candidate) back to the previous release's manifest, byte for
# byte as the website's history last held it, so nothing is built or signed again. It also drops <version> from
# the website's changelog.json, records it in updates/retracted.json so publish.sh never brings it back, builds
# the site, pushes it and waits for the live manifest. With no earlier candidate, rc.json is removed.
# It refuses unless the manifest history and the release tags on origin agree on the previous release, so it
# never goes back further than one good release. --skip <version> leaves out a tagged release that should not
# be gone back to, such as one that never reached the manifest.
# It asks before pushing; --yes doesn't. GitHub releases, the AUR and the cask are left as they are. A stable
# retract also names a candidate of that version that rc.json still offers; it does not retract it for you.
# Without npm it pushes the site unbuilt and relies on the live check.
# --dry-run works on a copy of <dir>/site (a clone of the website, with history) and pushes nothing; it reads
# the release tags from <dir>/tags.txt, one per line, or this repo's own.
set -euo pipefail

cd "$(dirname "$0")/../.."
ROOT="$PWD"
WEBSITE_REPO=jtsiros/hyprlayer.dev

say() { printf '\033[1;36m→ %s\033[0m\n' "$*"; }
ok() { printf '\033[1;32m✓ %s\033[0m\n' "$*"; }
warn() { printf '\033[1;33m! %s\033[0m\n' "$*" >&2; }
die() { printf '\033[1;31m✗ %s\033[0m\n' "$*" >&2; exit 1; }
usage() { sed -n '3p' "$0" >&2; exit 2; }

DRY_RUN=0 ASSUME_YES=0 FIXTURES='' VERSION='' SKIPPED=''
while (($#)); do
  case $1 in
    --dry-run) DRY_RUN=1; shift ;;
    -y | --yes) ASSUME_YES=1; shift ;;
    --fixtures) FIXTURES="$(cd "${2:?}" && pwd)"; shift 2 ;;
    --skip) SKIPPED="$SKIPPED ${2:?}"; shift 2 ;;
    -*) usage ;;
    *) [[ -z $VERSION ]] || usage; VERSION=${1#v}; shift ;;
  esac
done
[[ -n $VERSION ]] || usage
V=scripts/desktop/version.sh
"$V" check "$VERSION" || die "'$VERSION' is no x.y.z[-rc.N[.M]]"
if ((DRY_RUN)); then
  [[ -n $FIXTURES && -d $FIXTURES/site/.git ]] || die "--dry-run needs --fixtures <dir> with a clone of the website at <dir>/site"
else
  [[ -z $FIXTURES ]] || die "--fixtures goes with --dry-run"
  ((ASSUME_YES)) || [[ -t 0 ]] || die "stdin is not a terminal, so nobody can confirm: pass --yes"
fi

. scripts/desktop/site.sh
IS_RC=0
if "$V" is-rc "$VERSION"; then IS_RC=1; fi
FILE="$( ((IS_RC)) && echo rc.json || echo latest.json)"
MANIFEST="public/updates/$FILE"
WORK="$ROOT/target/desktop-release/retract"
SITE="$WORK/site"
rm -rf "$WORK"
mkdir -p "$WORK"

TOOLS=(git node)
((DRY_RUN)) || TOOLS+=(gh curl)
for tool in "${TOOLS[@]}"; do command -v "$tool" >/dev/null || die "missing tool: $tool"; done
LIVE_URL="$(update_base)$FILE"
[[ $LIVE_URL == https://* ]] || die "no DEFAULT_BASE in crates/hyprlayer-client/src/update/mod.rs"

say "Retracting $VERSION from $FILE$( ((DRY_RUN)) && echo ", dry run")"
if ((DRY_RUN)); then
  cp -R "$FIXTURES/site" "$SITE"
else
  gh auth status >/dev/null 2>&1 || die "gh is not signed in: gh auth login"
  gh repo clone "$WEBSITE_REPO" "$SITE" -- -q || die "could not clone $WEBSITE_REPO"
fi

SERVED=none
[[ ! -f $SITE/$MANIFEST ]] || SERVED="$(manifest_version "$SITE/$MANIFEST")"
[[ -n $SERVED ]] || die "$MANIFEST is not readable"

# A candidate of a retracted stable may carry the same fault, and the Dev channel still offers it.
remind_candidate() {
  ((!IS_RC)) && [[ -f $SITE/public/updates/rc.json ]] || return 0
  local candidate
  candidate="$(manifest_version "$SITE/public/updates/rc.json")"
  [[ $candidate == "$VERSION"-rc.* ]] || return 0
  warn "rc.json still offers $candidate, a candidate for $VERSION: Dev channel users can still install it."
  warn "If it has the same fault, retract it too: scripts/desktop/retract.sh $candidate"
}
RETRACTED="$(site_retracted "$SITE")" || die "the website's updates/retracted.json is not readable"

if [[ $SERVED != "$VERSION" ]]; then
  grep -qxF "$VERSION" <<<"$RETRACTED" \
    || die "$FILE serves $SERVED, not $VERSION: only the release a manifest is serving can be retracted"
  ok "$VERSION is already retracted: the website has $FILE at $SERVED"
  if ((DRY_RUN == 0)); then site_wait_live "$LIVE_URL" "$SITE/$MANIFEST"; fi
  remind_candidate
  exit 0
fi

# Reads versions, one per line; prints the greatest of this channel below $VERSION that may be gone back to.
previous() {
  local candidate
  while IFS= read -r candidate; do
    "$V" check "$candidate" 2>/dev/null || continue
    if "$V" is-rc "$candidate"; then ((IS_RC)) || continue; else ((!IS_RC)) || continue; fi
    [[ "$("$V" cmp "$candidate" "$VERSION")" == -1 ]] || continue
    ! grep -qxF "$candidate" <<<"$RETRACTED" || continue
    [[ " $SKIPPED " != *" $candidate "* ]] || continue
    echo "$candidate"
  done | { "$V" newest 2>/dev/null || true; }
}

# "<version> <commit>" for every manifest the website's history held, newest commit first.
HISTORY="$(git -C "$SITE" log --format=%H -- "$MANIFEST" | while IFS= read -r commit; do
  served="$(git -C "$SITE" show "$commit:$MANIFEST" 2>/dev/null \
    | node -p 'JSON.parse(require("fs").readFileSync(0, "utf8")).version' 2>/dev/null)" || continue
  echo "$served $commit"
done)"

if ((DRY_RUN == 0)); then
  # publish.sh pushes a release's tag as it publishes it; a tag that was only cut stays local.
  TAGS="$(git ls-remote --tags --refs origin 'refs/tags/v*' | sed 's|.*refs/tags/v||')" || die "could not list origin's tags"
elif [[ -f $FIXTURES/tags.txt ]]; then
  TAGS="$(sed 's/^v//' "$FIXTURES/tags.txt")"
else
  TAGS="$(git tag -l 'v*' | sed 's/^v//')"
fi

FROM_HISTORY="$(awk '{print $1}' <<<"$HISTORY" | previous)"
FROM_TAGS="$(previous <<<"$TAGS")"
[[ $FROM_HISTORY == "$FROM_TAGS" ]] \
  || die "the previous release is unclear: $FILE's history says '${FROM_HISTORY:-none}', the release tags say '${FROM_TAGS:-none}'. If a tagged release never reached $FILE or must not come back, pass --skip <version>; a shallow clone of the website also looks like this"
PREVIOUS=$FROM_HISTORY

if [[ -n $PREVIOUS ]]; then
  COMMIT="$(awk -v v="$PREVIOUS" '$1 == v { print $2; exit }' <<<"$HISTORY")"
  say "$FILE goes back to $PREVIOUS, as of website commit ${COMMIT:0:8}"
  git -C "$SITE" show "$COMMIT:$MANIFEST" >"$SITE/$MANIFEST"
  # An app that is behind installs from these, so they have to still be there.
  URLS="$(node -p 'Object.values(JSON.parse(require("fs").readFileSync(process.argv[1], "utf8")).platforms).map((p) => p.url).join("\n")' "$SITE/$MANIFEST")"
  while IFS= read -r url; do
    if ((DRY_RUN)); then continue; fi
    curl -fsI -L --max-time 30 "$url" >/dev/null || die "$PREVIOUS's asset is gone, so it cannot be served again: $url"
  done <<<"$URLS"
else
  ((IS_RC)) || die "there is no earlier stable release to go back to"
  say "There is no earlier release candidate: removing $FILE"
  rm "$SITE/$MANIFEST"
fi

node -e '
  const fs = require("fs");
  const [dir, version] = process.argv.slice(1);
  const read = (name, missing) =>
    fs.existsSync(`${dir}/${name}`) ? JSON.parse(fs.readFileSync(`${dir}/${name}`, "utf8")) : missing;
  const write = (name, json) => fs.writeFileSync(`${dir}/${name}`, JSON.stringify(json, null, 2) + "\n");
  write("retracted.json", [...new Set([...read("retracted.json", []), version])]);
  const changelog = read("changelog.json", { versions: [] });
  write("changelog.json", { ...changelog, versions: changelog.versions.filter((e) => e.version !== version) });
' "$SITE/public/updates" "$VERSION"

if ((DRY_RUN)); then export GIT_AUTHOR_NAME="retract.sh dry run" GIT_AUTHOR_EMAIL=dry-run@invalid \
  GIT_COMMITTER_NAME="retract.sh dry run" GIT_COMMITTER_EMAIL=dry-run@invalid; fi
git -C "$SITE" add -A public/updates
git -C "$SITE" commit -q -m "hyprlayer: retract $VERSION, $FILE → ${PREVIOUS:-removed}"
git -C "$SITE" show --stat --format='  %s' HEAD | sed '/^$/d'
if command -v npm >/dev/null; then
  site_build "$SITE"
else
  warn "no npm: the website is not built before the push. If its build fails, the live check below times out"
fi

if ((DRY_RUN)); then
  printf '  \033[2mdry run, skipped: git -C %q push origin HEAD, and the check of %s\033[0m\n' "$SITE" "$LIVE_URL"
  ok "Dry run done: nothing left this machine. The result is under ${SITE#"$ROOT"/}/"
  remind_candidate
  exit 0
fi
if ((!ASSUME_YES)); then
  read -r -p "Push this to the website? [y/N] " reply
  [[ $reply == [yY] ]] || die "stopped: nothing was pushed"
fi
git -C "$SITE" push -q origin HEAD || die "the website push failed (it may have moved since it was cloned): re-run"
site_wait_live "$LIVE_URL" "$SITE/$MANIFEST"

ok "Retracted $VERSION"
echo "  Apps already on $VERSION stay on it until a higher version is published."
echo "  Still pointing at $VERSION, if it was published there:"
echo "    GitHub: gh release edit v$VERSION --prerelease --latest=false"
((IS_RC)) || echo "            gh release edit v$PREVIOUS --latest"
echo "    AUR$( ((IS_RC)) || echo " and the Homebrew cask"): see docs/RELEASING-desktop.md, \"Retracting a release\""
remind_candidate
