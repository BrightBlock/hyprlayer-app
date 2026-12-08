#!/usr/bin/env bash
# Checks retract.sh --dry-run against a scratch website with a release history: it goes back exactly one good
# release, byte for byte, and refuses otherwise, and that publish.sh refuses a retracted version. No network.
# It overwrites target/desktop-release/{retract,publish}, so don't run it beside a publish or retract.
set -uo pipefail
cd "$(dirname "$0")/../.." || exit
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
export XDG_CACHE_HOME="$TMP/cache"
# A user's git config (commit signing, say) must not reach the scratch commits.
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
OUT_SITE=target/desktop-release/retract/site
pass=0 fail=0
ok_() { pass=$((pass + 1)); }
bad() { echo "FAIL $*"; fail=$((fail + 1)); }
check() { if eval "$1"; then ok_; else bad "$2"; fi; }

commit() { git -C "$TMP/site" add -A && git -C "$TMP/site" -c user.name=t -c user.email=t@invalid commit -qm "$1"; }
# publish <manifest> <version>
publish() {
  printf '{"version":"%s","pub_date":"d-%s","platforms":{"darwin-aarch64":{"signature":"sig-%s","url":"https://example.invalid/%s"}}}\n' \
    "$2" "$2" "$2" "$2" >"$TMP/site/public/updates/$1"
  commit "$1 $2"
}
# site <tag…>: a fresh website with the given release tags.
site() {
  rm -rf "$TMP/site"
  mkdir -p "$TMP/site/public/updates"
  git -C "$TMP/site" init -q
  printf '{"name":"s","version":"1.0.0","scripts":{"build":"mkdir -p node_modules"}}\n' >"$TMP/site/package.json"
  printf '{"name":"s","version":"1.0.0","lockfileVersion":3,"requires":true,"packages":{"":{"name":"s","version":"1.0.0"}}}\n' \
    >"$TMP/site/package-lock.json"
  echo '{"versions":[{"version":"0.10.1"},{"version":"0.10.0"},{"version":"0.10.0-rc.2"},{"version":"0.9.4"}]}' \
    >"$TMP/site/public/updates/changelog.json"
  commit start
  printf 'v%s\n' "$@" >"$TMP/tags.txt"
}
retract() { OUT="$(scripts/desktop/retract.sh --dry-run --fixtures "$TMP" "$@" 2>&1)"; }
served() { node -p 'JSON.parse(require("fs").readFileSync(process.argv[1], "utf8")).version' "$OUT_SITE/public/updates/$1"; }
changelog() { node -p 'JSON.parse(require("fs").readFileSync(process.argv[1], "utf8")).versions.map((e) => e.version).join(" ")' "$1/public/updates/changelog.json"; }
history() {
  site 0.9.4 0.10.0-rc.1 0.10.0-rc.2 0.10.0 0.10.1
  publish latest.json 0.9.4
  publish latest.json 0.10.0
  publish latest.json 0.10.1
  publish rc.json 0.10.0-rc.1
  publish rc.json 0.10.0-rc.2
}

history
retract 0.10.1 && ok_ || bad "a stable retract failed: $OUT"
check '[[ "$(served latest.json)" == 0.10.0 ]]' "latest.json is not back at 0.10.0"
check 'cmp -s <(git -C "$TMP/site" show HEAD~3:public/updates/latest.json) "$OUT_SITE/public/updates/latest.json"' \
  "the manifest is not the published bytes"
check '[[ "$(changelog "$OUT_SITE")" == "0.10.0 0.10.0-rc.2 0.9.4" ]]' "changelog: $(changelog "$OUT_SITE")"
check '[[ "$(served rc.json)" == 0.10.0-rc.2 ]]' "rc.json moved with a stable retract"
check '[[ $OUT == *"dry run, skipped: git"* && -z "$(git -C "$TMP/site" status --porcelain)" ]]' "the fixture was touched or a push not skipped"

# The next publish keeps the retracted entry off the site, though the repo's changelog still has it.
cp "$TMP/site/public/updates/changelog.json" "$TMP/repo-changelog.json"
bash -c '. scripts/desktop/site.sh; site_changelog "$1" "$2"' site "$TMP/repo-changelog.json" "$OUT_SITE"
check '[[ "$(changelog "$OUT_SITE")" == "0.10.0 0.10.0-rc.2 0.9.4" ]]' "publish would bring 0.10.1 back"

# Retracting twice in a row never returns to the first retracted release.
rm -rf "$TMP/site" && cp -R "$OUT_SITE" "$TMP/site"
retract 0.10.1 && [[ $OUT == *"already retracted"* ]] && ok_ || bad "a re-run was not recognised: $OUT"
retract 0.10.0 && ok_ || bad "the second retract failed: $OUT"
check '[[ "$(served latest.json)" == 0.9.4 ]]' "latest.json is not back at 0.9.4"

history
retract 0.10.0-rc.2 && [[ "$(served rc.json)" == 0.10.0-rc.1 && "$(served latest.json)" == 0.10.1 ]] && ok_ || bad "rc retract: $OUT"

site 0.9.4 0.10.0-rc.1
publish rc.json 0.10.0-rc.1
retract 0.10.0-rc.1 && [[ ! -e $OUT_SITE/public/updates/rc.json ]] && ok_ || bad "the first rc was not removed: $OUT"

history
if retract 0.10.0; then bad "retracted a release that is not being served"; else ok_; fi

# 0.10.0 never reached latest.json: going to 0.9.4 would pass a tagged release, so it takes --skip.
site 0.9.4 0.10.0 0.10.1
publish latest.json 0.9.4
publish latest.json 0.10.1
if retract 0.10.1; then bad "went back past 0.10.0: $OUT"; else ok_; fi
check '[[ $OUT == *"--skip"* ]]' "no --skip hint: $OUT"
retract --skip 0.10.0 0.10.1 && [[ "$(served latest.json)" == 0.9.4 ]] && ok_ || bad "--skip: $OUT"

# A shallow clone has no earlier manifest to copy.
history
git clone -q --depth 1 "file://$TMP/site" "$TMP/shallow" && rm -rf "$TMP/site" && mv "$TMP/shallow" "$TMP/site"
if retract 0.10.1; then bad "retracted from a shallow clone: $OUT"; else ok_; fi

site 0.9.4
publish latest.json 0.9.4
if retract 0.9.4; then bad "removed the only stable manifest"; else ok_; fi

# Retracting a stable names the candidate of that version that rc.json still offers, and no other.
site 0.9.4 0.10.0-rc.2 0.10.0
publish latest.json 0.9.4
publish latest.json 0.10.0
publish rc.json 0.10.0-rc.2
retract 0.10.0 && [[ $OUT == *"retract.sh 0.10.0-rc.2"* ]] && ok_ || bad "no reminder about the candidate: $OUT"
check '[[ "$(served rc.json)" == 0.10.0-rc.2 ]]' "the candidate was retracted unasked"
history
retract 0.10.1 && [[ $OUT != *"still offers"* ]] && ok_ || bad "reminded about another version's candidate: $OUT"

# Without npm the retract still happens, unbuilt, and says so.
mkdir -p "$TMP/bin"
for tool in bash git sed awk grep cp rm mkdir dirname cat head; do ln -s "$(command -v "$tool")" "$TMP/bin/$tool"; done
ln -s "$(node -p process.execPath)" "$TMP/bin/node"
history
OUT="$(PATH="$TMP/bin" scripts/desktop/retract.sh --dry-run --fixtures "$TMP" 0.10.1 2>&1)" \
  && [[ $OUT == *"no npm"* && "$(served latest.json)" == 0.10.0 ]] && ok_ || bad "retract without npm: $OUT"

# publish.sh refuses a retracted version before it builds anything. The stubs stop a build if it does not.
mkdir -p "$TMP/stubs"
for tool in docker pnpm rustc; do
  printf '#!/bin/sh\nexit 1\n' >"$TMP/stubs/$tool"
  chmod +x "$TMP/stubs/$tool"
done
history
printf '["%s"]\n' "$(scripts/desktop/version.sh current)" >"$TMP/site/public/updates/retracted.json"
if OUT="$(PATH="$TMP/stubs:$PATH" scripts/desktop/publish.sh --dry-run --fixtures "$TMP" 2>&1)"; then
  bad "published a retracted version: $OUT"
else
  [[ $OUT == *"was retracted"* && $OUT != *Building* && $OUT != *Reusing* ]] && ok_ || bad "not refused before the builds: $OUT"
fi

echo "$pass passed, $fail failed"
((fail == 0))
