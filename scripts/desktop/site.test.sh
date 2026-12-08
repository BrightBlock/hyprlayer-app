#!/usr/bin/env bash
# Checks site.sh against scratch sites: a build that fails stops with its error, one that passes reuses its
# node_modules, and the live check passes only on the exact published manifest. Also gh-release.sh against a
# stubbed gh. No network: the sites have no dependencies and the "live" manifest is a file:// URL.
set -uo pipefail
cd "$(dirname "$0")/../.." || exit
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
export XDG_CACHE_HOME="$TMP/cache" HYPRLAYER_DEPLOY_TIMEOUT=2 HYPRLAYER_DEPLOY_POLL=1
pass=0 fail=0
ok_() { pass=$((pass + 1)); }
bad() { echo "FAIL $*"; fail=$((fail + 1)); }

# run <function> <args…>: in a shell like publish.sh's, with its output kept for the checks.
run() {
  OUT="$(bash -c 'set -euo pipefail
    say() { echo "$*"; }; ok() { echo "$*"; }; die() { echo "$*" >&2; exit 1; }
    . scripts/desktop/site.sh
    "$@"' site "$@" 2>&1)"
}
site() {
  local dir=$TMP/site
  rm -rf "$dir"
  mkdir -p "$dir"
  printf '{"name":"s","version":"1.0.0","scripts":{"build":"%s"}}\n' "$1" >"$dir/package.json"
  printf '{"name":"s","version":"1.0.0","lockfileVersion":3,"requires":true,"packages":{"":{"name":"s","version":"1.0.0"}}}\n' \
    >"$dir/package-lock.json"
  git -C "$dir" init -q
  git -C "$dir" add -A
  git -C "$dir" -c user.name=t -c user.email=t@invalid commit -qm site
}

site 'echo the-banner-broke; exit 1'
if run site_build "$TMP/site"; then bad "a failing build passed"; else ok_; fi
[[ $OUT == *the-banner-broke* && $OUT == *"not pushed"* ]] && ok_ || bad "no error tail: $OUT"

site 'mkdir -p node_modules dist && date > dist/out'
run site_build "$TMP/site" && ok_ || bad "a good build failed: $OUT"
mkdir -p "$XDG_CACHE_HOME/hyprlayer-release/site/node_modules/kept"
run site_build "$TMP/site" && ok_ || bad "the second build failed: $OUT"
[[ -d $XDG_CACHE_HOME/hyprlayer-release/site/node_modules/kept && $OUT != *Installing* ]] && ok_ || bad "node_modules was not reused: $OUT"
[[ -z "$(git -C "$TMP/site" status --porcelain)" ]] && ok_ || bad "the build dirtied the clone"

echo '{"version":"0.10.0-rc.1","signature":"new"}' >"$TMP/want.json"
cp "$TMP/want.json" "$TMP/rc.json"
run site_wait_live "file://$TMP/rc.json" "$TMP/want.json" && ok_ || bad "the published manifest did not pass: $OUT"
echo '{"version":"0.10.0-rc.1","signature":"old"}' >"$TMP/rc.json"
if run site_wait_live "file://$TMP/rc.json" "$TMP/want.json"; then bad "a stale copy of the same version passed"; else ok_; fi
[[ $OUT == *"check Vercel"* && $OUT == *"a different copy of 0.10.0-rc.1"* ]] && ok_ || bad "no stale-copy message: $OUT"
echo '{"version":"0.9.4"}' >"$TMP/rc.json"
if run site_wait_live "file://$TMP/rc.json" "$TMP/want.json"; then bad "an old version passed"; else ok_; fi
[[ $OUT == *"serves 0.9.4, not 0.10.0-rc.1"* ]] && ok_ || bad "no version in the message: $OUT"
if run site_wait_live "file://$TMP/missing.json" "$TMP/want.json"; then bad "a missing manifest passed"; else ok_; fi

# A removed manifest is a 404, which file:// cannot answer, so curl is stubbed.
gone() { OUT="$(bash -c 'say() { :; }; ok() { :; }; die() { echo "$*"; exit 1; }
  curl() { echo "$CODE"; }; . scripts/desktop/site.sh; site_wait_live https://example.invalid/rc.json "$1"' gone "$TMP/removed.json" 2>&1)"; }
export CODE; CODE=404; gone && ok_ || bad "a 404 did not count as removed: $OUT"
CODE=200; if gone; then bad "a served manifest counted as removed"; else ok_; fi

# gh_release against a stubbed gh whose release holds the asset and $LIVE_BODY.
echo asset >"$TMP/asset"
printf 'new notes\n' >"$TMP/notes.md"
release() {
  : >"$TMP/gh.log"
  OUT="$(bash -c 'set -euo pipefail
    . scripts/desktop/gh-release.sh
    DRY_RUN=0 RELEASES_REPO=o/r
    ok() { echo "$*"; }; send() { "$@"; }; sha256() { echo abc; }
    gh() {
      echo "$1 $2 ${*:3}" >>"$LOG"
      case "$1 $2 $*" in
        "release view "*--json*) printf "%s" "$LIVE_BODY" ;;
        "release view "*) [[ -n $EXISTS ]] ;;
        "api "*) echo "asset sha256:abc" ;;
      esac
    }
    gh_release v1 "$1" --title v1 -- "$2"' release "$TMP/notes.md" "$TMP/asset" 2>&1)"
}
export LOG="$TMP/gh.log" EXISTS=1 LIVE_BODY='old notes'
release && grep -q "^release edit v1 .*--notes-file $TMP/notes.md" "$LOG" && ok_ || bad "a stale body was kept: $OUT $(cat "$LOG")"
LIVE_BODY=$'new notes\r'
release && ! grep -q '^release edit' "$LOG" && ok_ || bad "a current body was edited: $OUT $(cat "$LOG")"
EXISTS=''
release && grep -q "^release create v1 .*--notes-file $TMP/notes.md --title v1" "$LOG" && ok_ || bad "create: $OUT $(cat "$LOG")"

[[ "$(bash -c '. scripts/desktop/site.sh; update_base')" == https://*/updates/ ]] && ok_ || bad "update_base found no URL"

echo "$pass passed, $fail failed"
((fail == 0))
