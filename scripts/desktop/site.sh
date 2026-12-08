# shellcheck shell=bash
# The website side of a publish, sourced from the repo root by a script that defines say, ok and die.

# Where the apps read the manifests from, so a check of the live site asks the same address.
update_base() {
  sed -nE 's/^pub const DEFAULT_BASE: &str = "(.*)";$/\1/p' crates/hyprlayer-client/src/update/mod.rs
}

# site_build <site clone>: builds the clone's HEAD as the host will, before it is pushed. The build runs in a
# cache dir outside this repo, so node_modules stays across runs and no config of ours leaks into the site's.
site_build() {
  local site=$1 build="${XDG_CACHE_HOME:-$HOME/.cache}/hyprlayer-release/site" log lock stamp
  mkdir -p "$build"
  find "$build" -mindepth 1 -maxdepth 1 ! -name node_modules ! -name .installed -exec rm -rf {} +
  git -C "$site" archive HEAD | tar -x -C "$build" || die "could not unpack the website's HEAD into $build"
  log="$build/build.log"
  lock="$(git -C "$site" rev-parse -q --verify HEAD:package-lock.json)" || die "the website has no package-lock.json"
  stamp="$lock $(node -v) $(uname -sm)"
  if [[ ! -d $build/node_modules || "$(cat "$build/.installed" 2>/dev/null)" != "$stamp" ]]; then
    say "Installing the website's dependencies"
    rm -f "$build/.installed"
    (cd "$build" && npm ci --no-audit --no-fund) >"$log" 2>&1 \
      || { tail -n 30 "$log" >&2; die "npm ci failed for the website, so it was not pushed (log: $log)"; }
    echo "$stamp" >"$build/.installed"
  fi
  say "Building the website"
  (cd "$build" && ASTRO_TELEMETRY_DISABLED=1 npm run build) >"$log" 2>&1 \
    || { tail -n 30 "$log" >&2; die "the website build failed, so it was not pushed (log: $log)"; }
  ok "The website builds"
}

# site_wait_live <manifest url> <version>: until the url serves <version>. HYPRLAYER_DEPLOY_TIMEOUT is in seconds.
site_wait_live() {
  local url=$1 version=$2 timeout=${HYPRLAYER_DEPLOY_TIMEOUT:-300} live deadline
  deadline=$((SECONDS + timeout))
  say "Waiting for $url to serve $version"
  while :; do
    live="$(curl -fsSL --max-time 20 -H 'Cache-Control: no-cache' "$url" 2>/dev/null \
      | node -p 'JSON.parse(require("fs").readFileSync(0, "utf8")).version' 2>/dev/null || true)"
    if [[ $live == "$version" ]]; then ok "$url serves $version"; return; fi
    ((SECONDS < deadline)) \
      || die "the website didn't deploy: check Vercel. After ${timeout}s $url serves ${live:-nothing readable}, not $version"
    sleep "${HYPRLAYER_DEPLOY_POLL:-10}"
  done
}
