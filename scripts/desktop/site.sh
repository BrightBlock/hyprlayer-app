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

# site_retracted <site dir>: the versions scripts/desktop/retract.sh has taken back, one per line.
site_retracted() {
  [[ -f $1/public/updates/retracted.json ]] || return 0
  node -p 'JSON.parse(require("fs").readFileSync(process.argv[1], "utf8")).join("\n")' "$1/public/updates/retracted.json"
}

# site_changelog <changelog.json> <site dir>: publishes the changelog, without the retracted releases.
site_changelog() {
  local out="$2/public/updates/changelog.json"
  if [[ ! -f $2/public/updates/retracted.json ]]; then cp "$1" "$out"; return; fi
  node -e '
    const fs = require("fs");
    const [source, retracted, out] = process.argv.slice(1);
    const read = (file) => JSON.parse(fs.readFileSync(file, "utf8"));
    const gone = new Set(read(retracted));
    const changelog = read(source);
    const versions = changelog.versions.filter((e) => !gone.has(e.version));
    fs.writeFileSync(out, JSON.stringify({ ...changelog, versions }, null, 2) + "\n");
  ' "$1" "$2/public/updates/retracted.json" "$out"
}

# site_refuse_retracted <site dir> <version>: stops a publish of a version that was taken back.
site_refuse_retracted() {
  local retracted
  retracted="$(site_retracted "$1")" || die "the website's updates/retracted.json is not readable"
  ! grep -qxF "$2" <<<"$retracted" || die "$2 was retracted: cut a new version instead"
}

# The version in a manifest file, or nothing when it holds none.
manifest_version() {
  node -p 'JSON.parse(require("fs").readFileSync(process.argv[1], "utf8")).version' "$1" 2>/dev/null || true
}

# site_wait_live <manifest url> <manifest file>: until the url serves that file byte for byte, or, when there is
# no such file, answers 404. The version alone would pass an older copy of the same release.
# HYPRLAYER_DEPLOY_TIMEOUT is in seconds.
site_wait_live() {
  local url=$1 file=$2 timeout=${HYPRLAYER_DEPLOY_TIMEOUT:-300} served code want got deadline
  want="no manifest"
  [[ ! -f $file ]] || want="$(manifest_version "$file")"
  served="$(mktemp)"
  deadline=$((SECONDS + timeout))
  say "Waiting for $url to serve $want"
  while :; do
    : >"$served"
    code="$(curl -sSL --max-time 20 -o "$served" -w '%{http_code}' -H 'Cache-Control: no-cache' "$url" 2>/dev/null)" \
      || code=failed
    # A file:// URL has no status and reports 000.
    if [[ -f $file ]]; then
      if [[ $code == 200 || $code == 000 ]] && cmp -s "$file" "$served"; then break; fi
    elif [[ $code == 404 ]]; then
      break
    fi
    if ((SECONDS >= deadline)); then
      got="nothing readable"
      [[ $code != 200 && $code != 000 ]] || got="$(manifest_version "$served")"
      [[ $got != "$want" ]] || got="a different copy of $want"
      rm -f "$served"
      die "the website didn't deploy: check Vercel. After ${timeout}s $url serves ${got:-nothing readable}, not $want"
    fi
    sleep "${HYPRLAYER_DEPLOY_POLL:-10}"
  done
  rm -f "$served"
  ok "$url serves $want"
}
