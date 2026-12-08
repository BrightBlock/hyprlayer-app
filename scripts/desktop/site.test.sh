#!/usr/bin/env bash
# Checks site.sh against scratch sites: a build that fails stops with its error, one that passes reuses its
# node_modules, and the live check passes only on the expected version. No network: the sites have no
# dependencies and the "live" manifest is a file:// URL.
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

echo '{"version":"0.10.0-rc.1"}' >"$TMP/rc.json"
run site_wait_live "file://$TMP/rc.json" 0.10.0-rc.1 && ok_ || bad "the served version did not pass: $OUT"
if run site_wait_live "file://$TMP/rc.json" 0.10.0-rc.2; then bad "an old version passed"; else ok_; fi
[[ $OUT == *"check Vercel"* ]] && ok_ || bad "no Vercel message: $OUT"
if run site_wait_live "file://$TMP/missing.json" 0.10.0-rc.1; then bad "a missing manifest passed"; else ok_; fi

# A removed manifest is a 404, which file:// cannot answer, so curl is stubbed.
gone() { OUT="$(bash -c 'say() { :; }; ok() { :; }; die() { echo "$*"; exit 1; }
  curl() { echo "$CODE"; }; . scripts/desktop/site.sh; site_wait_live https://example.invalid/rc.json none' 2>&1)"; }
export CODE; CODE=404; gone && ok_ || bad "a 404 did not count as removed: $OUT"
CODE=200; if gone; then bad "a served manifest counted as removed"; else ok_; fi

[[ "$(bash -c '. scripts/desktop/site.sh; update_base')" == https://*/updates/ ]] && ok_ || bad "update_base found no URL"

echo "$pass passed, $fail failed"
((fail == 0))
