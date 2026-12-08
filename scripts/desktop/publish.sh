#!/usr/bin/env bash
# Publishes the desktop release tagged at HEAD (scripts/desktop/release.sh cuts it):
#   scripts/desktop/publish.sh [--yes] [--rebuild] [--smoke] [--dry-run [--fixtures <dir>] [--sign-key <file>]]
# --smoke install-tests the Linux packages in distro containers and the Windows installer on the Windows test
# host before anything is published; a failure stops there and the re-run reuses the builds.
# Builds all three platforms, minisigns the updater artifacts, builds the website with the new manifest, pushes
# main and the tags, makes the GitHub releases, then pushes the website and waits for it to serve the manifest,
# and moves the cask, the AUR packages and, on a stable release whose server is newer than theirs, the server's
# formula and AUR package. A step whose target is already current changes nothing, so a failed publish is
# re-run as is; a build is reused while its source matches.
# It asks once before its first push; --yes doesn't, and is required when stdin is not a terminal.
#
# A real publish runs on the Mac. APPLE_SIGNING_IDENTITY, APPLE_API_KEY, APPLE_API_ISSUER, APPLE_API_KEY_PATH
# and the updater key (TAURI_SIGNING_PRIVATE_KEY_PATH, or the key itself in TAURI_SIGNING_PRIVATE_KEY) default
# to the release Mac's, as release-local.sh does.
# The Windows build is Authenticode-signed when its six signing variables are set (docs/RELEASING.md), in a
# dry run too. With none set, a release candidate ships unsigned with a warning and a stable release is
# refused unless HYPRLAYER_ALLOW_UNSIGNED_WINDOWS=1.
# --dry-run needs no tag or release credentials. It builds HEAD (ad hoc on macOS; elsewhere it reuses a
# macOS build) and works on scratch copies of the targets under target/desktop-release/publish/, printing
# each push and upload it skips. --fixtures <dir> seeds those copies from <dir>/site, <dir>/tap and
# <dir>/aur/<package>, and the published server sums from <dir>/server-sums.txt. --sign-key signs with a
# throwaway minisign key; a dry run never reads the release key.
set -euo pipefail

cd "$(dirname "$0")/../.."
ROOT="$PWD"
WEBSITE_REPO=jtsiros/hyprlayer.dev
TAP_REPO=BrightBlock/homebrew-tap
AUR_SSH="${HYPRLAYER_AUR_SSH:-aur@aur.archlinux.org}"
SERVER_AUR=hyprlayer-server-bin
FORMULA_PATH=Formula/hyprlayer-server.rb
FEATURES=packaged

say() { printf '\033[1;36m→ %s\033[0m\n' "$*"; }
ok() { printf '\033[1;32m✓ %s\033[0m\n' "$*"; }
warn() { printf '\033[1;33m! %s\033[0m\n' "$*" >&2; }
die() { printf '\033[1;31m✗ %s\033[0m\n' "$*" >&2; exit 1; }

DRY_RUN=0 REBUILD=0 ASSUME_YES=0 SMOKE=0 FIXTURES='' SIGN_KEY=''
while (($#)); do
  case $1 in
    --dry-run) DRY_RUN=1; shift ;;
    -y | --yes) ASSUME_YES=1; shift ;;
    --rebuild) REBUILD=1; shift ;;
    --smoke) SMOKE=1; shift ;;
    --fixtures) FIXTURES="$(cd "${2:?}" && pwd)"; shift 2 ;;
    --sign-key) SIGN_KEY="$(cd "$(dirname "${2:?}")" && pwd)/$(basename "$2")"; shift 2 ;;
    *) sed -n '3p' "$0" >&2; exit 2 ;;
  esac
done
((DRY_RUN)) || [[ -z $FIXTURES && -z $SIGN_KEY ]] || die "--fixtures and --sign-key go with --dry-run"
((DRY_RUN || ASSUME_YES)) || [[ -t 0 ]] || die "stdin is not a terminal, so nobody can confirm: pass --yes"

# An ssh session on the Mac lacks Docker Desktop's bin dir, where its credential helper lives.
DOCKER_BIN=/Applications/Docker.app/Contents/Resources/bin
[[ "$(uname -s)" != Darwin || ! -d $DOCKER_BIN ]] || PATH="$DOCKER_BIN:$PATH"

. scripts/desktop/site.sh
. packaging/desktop/names.env
V=scripts/desktop/version.sh
VERSION="$("$V" current)"
TAG="v$VERSION"
IS_RC=0
if "$V" is-rc "$VERSION"; then IS_RC=1; fi
OUT="$ROOT/target/desktop-release"
WORK="$OUT/publish"
rm -rf "$WORK"
mkdir -p "$WORK"

sha256() { if command -v sha256sum >/dev/null; then sha256sum "$@"; else shasum -a 256 "$@"; fi | awk '{print $1}'; }

# Every write to the world goes through here, so a dry run skips exactly these.
send() {
  if ((DRY_RUN)); then printf '  \033[2mdry run, skipped:%s\033[0m\n' "$(printf ' %q' "$@")"; else "$@"; fi
}
# A dry run commits under a stand-in identity. This is not an optional argument array: macOS's bash 3.2
# treats expanding an empty one as unbound under set -u.
git_commit() {
  local dir=$1
  shift
  if ((DRY_RUN)); then
    git -c user.name="publish.sh dry run" -c user.email=dry-run@invalid -C "$dir" commit "$@"
  else
    git -C "$dir" commit "$@"
  fi
}

say "Publishing $PRODUCT_NAME $TAG$( ((IS_RC)) && echo " (release candidate)")$( ((DRY_RUN)) && echo ", dry run")"
TOOLS=(git docker node npm pnpm)
((DRY_RUN)) || TOOLS+=(gh curl ssh ruby)
for tool in "${TOOLS[@]}"; do command -v "$tool" >/dev/null || die "missing tool: $tool"; done

# The updater key's text. A dry run takes only --sign-key. The signer refuses a key and a key path together,
# so both variables leave the environment here and the signer alone gets the one chosen.
KEY=''
KEY_PASSWORD="${TAURI_SIGNING_PRIVATE_KEY_PASSWORD:-}"
if ((DRY_RUN)); then
  [[ -z $SIGN_KEY ]] || KEY="$(cat "$SIGN_KEY")" || die "cannot read $SIGN_KEY"
elif [[ -z ${TAURI_SIGNING_PRIVATE_KEY_PATH:-} && -n ${TAURI_SIGNING_PRIVATE_KEY:-} ]]; then
  # Tauri takes either the key or a path to it in this variable.
  if [[ -f $TAURI_SIGNING_PRIVATE_KEY ]]; then KEY="$(cat "$TAURI_SIGNING_PRIVATE_KEY")"; else KEY="$TAURI_SIGNING_PRIVATE_KEY"; fi
else
  KEY_PATH="${TAURI_SIGNING_PRIVATE_KEY_PATH:-$HOME/.tauri/hyprlayer_updater.key}"
  [[ -f $KEY_PATH ]] || die "no updater key at $KEY_PATH (set TAURI_SIGNING_PRIVATE_KEY_PATH or TAURI_SIGNING_PRIVATE_KEY)"
  [[ -z ${TAURI_SIGNING_PRIVATE_KEY:-} ]] \
    || warn "TAURI_SIGNING_PRIVATE_KEY_PATH and TAURI_SIGNING_PRIVATE_KEY are both set: signing with the file at the path"
  KEY="$(cat "$KEY_PATH")" || die "cannot read $KEY_PATH"
fi
unset TAURI_SIGNING_PRIVATE_KEY TAURI_SIGNING_PRIVATE_KEY_PATH TAURI_SIGNING_PRIVATE_KEY_PASSWORD

if ((DRY_RUN)); then
  [[ -z "$(git status --porcelain)" ]] \
    || warn "uncommitted changes: the Linux and Windows legs build HEAD, a macOS leg builds the working tree"
else
  [[ "$(uname -s)" == Darwin ]] || die "a real publish runs on the Mac: it signs and notarizes the macOS leg"
  [[ -z "$(git status --porcelain)" ]] || die "the working tree has changes: publish builds the tagged commit"
  [[ "$(git rev-parse --abbrev-ref HEAD)" == main ]] || die "publish from main"
  [[ "$(git rev-parse -q --verify "refs/tags/$TAG^{commit}" || true)" == "$(git rev-parse HEAD)" ]] \
    || die "HEAD is not tagged $TAG: cut it with scripts/desktop/release.sh"
  git fetch -q origin main --tags || die "could not fetch origin"
  git merge-base --is-ancestor origin/main HEAD \
    || die "origin/main has commits HEAD lacks: this release is stale, cut a new one"
  gh auth status >/dev/null 2>&1 || die "gh is not signed in: gh auth login"
  # The release Mac's identity and notary key, as scripts/release-local.sh has them.
  export APPLE_SIGNING_IDENTITY="${APPLE_SIGNING_IDENTITY:-Developer ID Application: JON TSIROS (V6KMPZJD7H)}"
  export APPLE_API_KEY="${APPLE_API_KEY:-JUMDZ7DQF5}"
  export APPLE_API_ISSUER="${APPLE_API_ISSUER:-4724564e-817f-4077-8b88-b4411b7978e9}"
  export APPLE_API_KEY_PATH="${APPLE_API_KEY_PATH:-$HOME/.tauri/AuthKey_$APPLE_API_KEY.p8}"
  [[ -f $APPLE_API_KEY_PATH ]] || die "no notary key at $APPLE_API_KEY_PATH (set APPLE_API_KEY_PATH)"
  ssh -o BatchMode=yes -o ConnectTimeout=10 -o StrictHostKeyChecking=accept-new "$AUR_SSH" help >/dev/null 2>&1 \
    || die "no AUR ssh access as $AUR_SSH: load its key, then re-run"
fi
CL_TOP="$(node -p 'JSON.parse(require("fs").readFileSync("changelog.json", "utf8")).versions[0].version' 2>/dev/null || true)"
[[ $CL_TOP == "$VERSION" ]] || die "changelog.json's top entry is '$CL_TOP', not $VERSION"
WINDOWS_SIGNING="$(scripts/desktop/windows-signing.sh)"
# Part of what makes a cached Windows build current: new credentials rebuild an unsigned one.
if [[ $WINDOWS_SIGNING == signed ]]; then
  say "The Windows build will be Authenticode-signed"
  WINDOWS_SIGNING="signed by $HYPRLAYER_SIGNING_ACCOUNT/$HYPRLAYER_SIGNING_PROFILE"
else
  UNSIGNED="no Windows signing credentials: Windows ships unsigned, so SmartScreen warns of an unknown publisher"
  AZURE_DOCS="docs/RELEASING.md, \"Windows (Authenticode through Azure Artifact Signing)\""
  if ((IS_RC)); then
    warn "$UNSIGNED ($AZURE_DOCS)"
  elif [[ ${HYPRLAYER_ALLOW_UNSIGNED_WINDOWS:-} == 1 ]]; then
    warn "################################################################"
    warn "HYPRLAYER_ALLOW_UNSIGNED_WINDOWS=1: THE STABLE $VERSION SHIPS AN UNSIGNED WINDOWS BUILD"
    warn "$UNSIGNED"
    warn "################################################################"
  elif ((DRY_RUN)); then
    warn "$UNSIGNED. A real publish of the stable $VERSION would refuse: set the six variables ($AZURE_DOCS)"
  else
    die "a stable release must not ship an unsigned Windows build: set AZURE_TENANT_ID, AZURE_CLIENT_ID, AZURE_CLIENT_SECRET, HYPRLAYER_SIGNING_ENDPOINT, HYPRLAYER_SIGNING_ACCOUNT and HYPRLAYER_SIGNING_PROFILE ($AZURE_DOCS). HYPRLAYER_ALLOW_UNSIGNED_WINDOWS=1 ships it unsigned anyway"
  fi
  WINDOWS_SIGNING="no Authenticode"
fi
# Before anything builds: a stopped or busy Windows host would fail the release after the builds.
if ((SMOKE)); then
  [[ $WINDOWS_SIGNING != signed* || -n ${HYPRLAYER_SIGNING_PUBLISHER:-} ]] \
    || die "--smoke checks who signed the Windows build: set HYPRLAYER_SIGNING_PUBLISHER (docs/RELEASING.md)"
  say "Checking the Windows smoke-test host is up and idle"
  scripts/builders/smoke/windows.sh --check \
    || die "the Windows smoke test cannot run (see above): start or free its host, or drop --smoke"
fi

SERVER_VERSION="$(sed -nE 's/^version = "(.*)"$/\1/p' crates/hyprlayer-server/Cargo.toml)"
SERVER_TAG="server-v$SERVER_VERSION"
SERVER_AT="$(git rev-parse -q --verify "refs/tags/$SERVER_TAG^{commit}" || true)"
# release.sh tags server-v<X> on the release commit only when that server version is new.
if [[ -n $SERVER_AT ]]; then
  SHIP_SERVER=0
  [[ $SERVER_AT != "$(git rev-parse HEAD)" ]] || SHIP_SERVER=1
elif ((DRY_RUN)); then
  SHIP_SERVER=1
else
  die "no $SERVER_TAG tag: cut the release with scripts/desktop/release.sh"
fi
((SHIP_SERVER)) && say "hyprlayer-server $SERVER_VERSION is new in this release" \
  || say "hyprlayer-server $SERVER_VERSION shipped before ($SERVER_TAG)"

LINUX_OUT="$OUT/linux" WIN_OUT="$OUT/windows" MAC_OUT="$OUT/macos"
SOURCE="$VERSION $(git rev-parse 'HEAD^{tree}') $FEATURES"
MAC_SOURCE="$SOURCE $( ((DRY_RUN)) && echo ad-hoc || echo "$APPLE_SIGNING_IDENTITY, notarized")"
[[ -z "$(git status --porcelain)" ]] || MAC_SOURCE="$MAC_SOURCE, working tree $(date +%s)"
built() { ((REBUILD == 0)) && [[ "$(cat "$1/.source" 2>/dev/null)" == "$2" ]]; }
# leg <name> <out dir> <source> <build command…>: builds unless <out dir> already holds a build of <source>.
leg() {
  local name=$1 dir=$2 source=$3
  shift 3
  if built "$dir" "$source"; then ok "Reusing the $name build"; return; fi
  say "Building the $name leg"
  rm -f "$dir/.source"
  "$@"
  echo "$source" >"$dir/.source"
}
leg Linux "$LINUX_OUT" "$SOURCE" scripts/desktop/build-linux.sh --features "$FEATURES" --out "$LINUX_OUT"
leg Windows "$WIN_OUT" "$SOURCE $WINDOWS_SIGNING" scripts/desktop/build-windows.sh --features "$FEATURES" --out "$WIN_OUT"
if [[ "$(uname -s)" == Darwin ]]; then
  MAC_ARGS=(--features "$FEATURES" --out "$MAC_OUT")
  ((DRY_RUN == 0)) || MAC_ARGS+=(--adhoc)
  leg macOS "$MAC_OUT" "$MAC_SOURCE" scripts/desktop/build-macos.sh "${MAC_ARGS[@]}"
else
  built "$MAC_OUT" "$MAC_SOURCE" || die "the macOS leg builds on a Mac, and $MAC_OUT holds no build of this tree"
  ok "Reusing the macOS build"
fi

DMG="$MAC_OUT/$("$V" asset dmg "$VERSION")"
TARBALL="$MAC_OUT/$("$V" asset app-tarball "$VERSION")"
SETUP="$WIN_OUT/$("$V" asset setup "$VERSION")"
DEB="$LINUX_OUT/$("$V" asset deb "$VERSION")"
RPM="$LINUX_OUT/$("$V" asset rpm "$VERSION")"
SERVER_BINS=("$MAC_OUT/hyprlayer-server-aarch64-apple-darwin" "$LINUX_OUT/hyprlayer-server-x86_64-unknown-linux-gnu"
  "$WIN_OUT/hyprlayer-server-x86_64-pc-windows-msvc.exe")
AUR_PACKAGES=("$AUR_RC")
((IS_RC)) || AUR_PACKAGES+=("$AUR_STABLE")
for file in "$DMG" "$TARBALL" "$SETUP" "$DEB" "$RPM" "${SERVER_BINS[@]}"; do
  [[ -s $file ]] || die "the build left no $file"
done
DEB_SHA="$(sha256 "$DEB")"
for pkg in "${AUR_PACKAGES[@]}"; do
  [[ -s $LINUX_OUT/aur/$pkg/.SRCINFO ]] || die "the Linux build left no $LINUX_OUT/aur/$pkg/.SRCINFO"
  grep -qF "$DEB_SHA" "$LINUX_OUT/aur/$pkg/PKGBUILD" || die "$pkg's PKGBUILD is not for $DEB"
done

# sign <file>: its minisign signature, kept beside it per file and key so a re-run republishes the same one.
sign() {
  local file=$1 source
  if [[ -z $KEY ]]; then echo "unsigned dry run"; return; fi
  source="$(sha256 "$file") $(printf '%s\n' "$KEY" | sha256)"
  if [[ ! -s $file.sig || "$(cat "$file.sig.source" 2>/dev/null)" != "$source" ]]; then
    rm -f "$file.sig"
    # Exported in a subshell, not passed to env(1), so the key is in no argument list.
    (
      export TAURI_SIGNING_PRIVATE_KEY="$KEY" TAURI_SIGNING_PRIVATE_KEY_PASSWORD="$KEY_PASSWORD"
      pnpm exec tauri signer sign "$file" >/dev/null
    )
    [[ -s $file.sig ]] || die "signing made no $file.sig"
    echo "$source" >"$file.sig.source"
  fi
  cat "$file.sig"
}
say "Signing the updater artifacts$( [[ -n $KEY ]] || echo ": no --sign-key, so the manifest says unsigned")"
TARBALL_SIG="$(sign "$TARBALL")"
SETUP_SIG="$(sign "$SETUP")"
# The minisign key id in a base64 minisign file: the apps' public key, or a signature.
key_id() {
  node -p 'Buffer.from(Buffer.from(process.argv[1], "base64").toString().split("\n")[1], "base64").subarray(2, 10).toString("hex")' "$1"
}
if ((DRY_RUN == 0)); then
  PUBKEY="$(sed -nE 's/^pub const PUBKEY: &str = "(.*)";$/\1/p' crates/hyprlayer-client/src/update/mod.rs)"
  [[ -n $PUBKEY && "$(key_id "$TARBALL_SIG")" == "$(key_id "$PUBKEY")" && "$(key_id "$SETUP_SIG")" == "$(key_id "$PUBKEY")" ]] \
    || die "the updater key is not the one the apps trust, so none of them would install this: check TAURI_SIGNING_PRIVATE_KEY(_PATH)"
fi
ASSETS=("$DMG" "$TARBALL" "$SETUP" "$DEB" "$RPM")
[[ -z $KEY ]] || ASSETS+=("$TARBALL.sig" "$SETUP.sig")
for file in "${ASSETS[@]}"; do
  [[ "$(basename "$file")" =~ ^[A-Za-z0-9._+-]+$ ]] || die "$(basename "$file") is no plain ASCII asset name"
done

if ((SMOKE)); then
  say "Smoke-testing the Linux packages"
  scripts/desktop/smoke-linux.sh "$LINUX_OUT" || die "the Linux smoke test failed: nothing was published"
  say "Smoke-testing the Windows installer"
  WIN_SMOKE=(--desktop)
  [[ $WINDOWS_SIGNING != signed* ]] || WIN_SMOKE+=(--signed)
  scripts/builders/smoke/windows.sh "${WIN_SMOKE[@]}" "$SETUP" "${SERVER_BINS[2]}" target/smoke/desktop-windows \
    || die "the Windows smoke test failed, or its host was unreachable or busy: nothing was published"
  ok "Smoke tests passed"
fi

gh_clone() { gh repo clone "$2" "$1" -- -q --depth 1; }
aur_clone() { git clone -q "ssh://$AUR_SSH/$2.git" "$1" && git -C "$1" checkout -q -B master; }
# checkout <name> <clone fn> <repo>: a working copy of a publish target at $WORK/<name>. A dry run starts
# a scratch repo from the fixture of that name instead, so its diff is what a real run would push.
checkout() {
  local dir="$WORK/$1"
  mkdir -p "$(dirname "$dir")"
  if ((DRY_RUN == 0)); then "$2" "$dir" "$3"; return; fi
  mkdir -p "$dir"
  [[ -z $FIXTURES || ! -d $FIXTURES/$1 ]] || cp -R "$FIXTURES/$1/." "$dir/"
  git -c init.defaultBranch=master -C "$dir" init -q
  git -C "$dir" add -A
  git_commit "$dir" -q --allow-empty -m "as published before $TAG"
}
# commit <dir> <message>: commits what changed in <dir>; false when nothing did.
commit() {
  local dir=$1 message=$2
  git -C "$dir" add -A || die "git add failed in $dir"
  if git -C "$dir" diff --cached --quiet; then ok "${dir#"$WORK"/} is already current"; return 1; fi
  git_commit "$dir" -q -m "$message" || die "git commit failed in $dir"
  ((DRY_RUN == 0)) || git -C "$dir" show --stat --format='  %s' HEAD | sed '/^$/d'
}
# commit_push <dir> <message> <push args…>: commits what changed in <dir> and pushes it; no change, no push.
commit_push() {
  local dir=$1 message=$2
  shift 2
  commit "$dir" "$message" || return 0
  send git -C "$dir" push -q "$@"
}
# Whether server version <a> is above <b>; nothing published yet counts as below.
newer() { [[ -z $2 || "$("$V" cmp "$1" "$2")" == 1 ]]; }

BASE="https://github.com/$RELEASES_REPO/releases/download/$TAG"
SERVER_BASE="https://github.com/$RELEASES_REPO/releases/download/$SERVER_TAG"

# The website is made and built before anything is public, and pushed once the assets it names are up.
MANIFEST="public/updates/$( ((IS_RC)) && echo rc.json || echo latest.json)"
say "Update manifest $MANIFEST"
checkout site gh_clone "$WEBSITE_REPO"
SITE="$WORK/site"
RETRACTED="$(site_retracted "$SITE")" || die "the website's updates/retracted.json is not readable"
! grep -qxF "$VERSION" <<<"$RETRACTED" || die "$VERSION was retracted: cut a new version instead"
PUB_DATE="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
if [[ -f $SITE/$MANIFEST ]]; then
  LIVE="$(node -p 'JSON.parse(require("fs").readFileSync(process.argv[1], "utf8")).version' "$SITE/$MANIFEST")"
  "$V" check "$LIVE" 2>/dev/null || die "the live $MANIFEST serves '$LIVE', which is no x.y.z[-rc.N]"
  case "$("$V" cmp "$VERSION" "$LIVE")" in
    -1) die "the live $MANIFEST serves $LIVE, above $VERSION: a manifest never goes down" ;;
    # A re-run keeps the first publish's date, so it changes nothing.
    0) PUB_DATE="$(node -p 'JSON.parse(require("fs").readFileSync(process.argv[1], "utf8")).pub_date' "$SITE/$MANIFEST")" ;;
  esac
fi
# Tauri's updater, which reads latest.json until its users move over, fails the whole manifest on any
# platform without a signature string; the Linux keys are read for the notice and never installed.
node -e '
  const fs = require("fs");
  const path = require("path");
  const [file, version, pubDate, base, tarball, tarballSig, setup, setupSig, deb, rpm] = process.argv.slice(1);
  const entry = JSON.parse(fs.readFileSync("changelog.json", "utf8")).versions.find((v) => v.version === version);
  const notes = [entry.summary, (entry.notes ?? []).filter(Boolean).map((n) => `- ${n}`).join("\n")]
    .filter(Boolean).join("\n\n");
  const manifest = {
    version,
    notes,
    pub_date: pubDate,
    platforms: {
      "darwin-aarch64": { signature: tarballSig, url: `${base}/${tarball}` },
      "windows-x86_64": { signature: setupSig, url: `${base}/${setup}` },
      "linux-x86_64-deb": { signature: "", url: `${base}/${deb}` },
      "linux-x86_64-rpm": { signature: "", url: `${base}/${rpm}` },
    },
  };
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, JSON.stringify(manifest, null, 2) + "\n");
' "$SITE/$MANIFEST" "$VERSION" "$PUB_DATE" "$BASE" "$(basename "$TARBALL")" "$TARBALL_SIG" \
  "$(basename "$SETUP")" "$SETUP_SIG" "$(basename "$DEB")" "$(basename "$RPM")"
site_changelog changelog.json "$SITE"
SITE_CHANGED=0
if commit "$SITE" "hyprlayer: $(basename "$MANIFEST") → $VERSION, and the changelog"; then SITE_CHANGED=1; fi
if ((DRY_RUN)) && [[ ! -f $SITE/package.json ]]; then
  warn "no website source in --fixtures <dir>/site: skipping the site build"
else
  site_build "$SITE"
fi

if ((DRY_RUN == 0 && ASSUME_YES == 0)); then
  echo ""
  echo "About to publish $TAG: push main and the tags, the GitHub release$( ((SHIP_SERVER)) && echo "s ($TAG, $SERVER_TAG)"),"
  echo "updates/$( ((IS_RC)) && echo rc.json || echo "latest.json, the cask") and the AUR (${AUR_PACKAGES[*]})."
  echo "Windows: $WINDOWS_SIGNING."
  read -r -p "Proceed? [y/N] " reply
  [[ $reply == [yY] ]] || die "stopped before publishing anything; the builds stay under $OUT"
fi

say "Pushing main and the tags"
REFS=(main "refs/tags/$TAG")
((SHIP_SERVER == 0)) || REFS+=("refs/tags/$SERVER_TAG")
send git push origin "${REFS[@]}"

# gh_release <tag> <create flags…> -- <asset…>: creates the release, or uploads the assets it lacks or
# holds with other bytes. Matching assets stay, so an updater never meets a half-replaced release.
gh_release() {
  local tag=$1 flags=() assets=() live file
  shift
  while [[ $1 != -- ]]; do flags+=("$1"); shift; done
  shift
  if ((DRY_RUN)) || ! gh release view "$tag" --repo "$RELEASES_REPO" >/dev/null 2>&1; then
    send gh release create "$tag" --repo "$RELEASES_REPO" --verify-tag "${flags[@]}" "$@"
    return
  fi
  live="$(gh api "repos/$RELEASES_REPO/releases/tags/$tag" --jq '.assets[] | "\(.name) \(.digest // "")"')"
  for file; do
    grep -qxF "$(basename "$file") sha256:$(sha256 "$file")" <<<"$live" || assets+=("$file")
  done
  if ((${#assets[@]})); then
    gh release upload "$tag" --repo "$RELEASES_REPO" --clobber "${assets[@]}"
  else
    ok "$tag already holds these assets"
  fi
}
say "GitHub release $TAG"
NOTES="$WORK/release-notes.md"
NOTES_ARGS=("$VERSION")
[[ $WINDOWS_SIGNING != signed* ]] || NOTES_ARGS+=(--windows-signed)
node scripts/desktop/release-notes.mjs "${NOTES_ARGS[@]}" "${ASSETS[@]}" >"$NOTES"
RELEASE_FLAGS=(--latest)
((IS_RC == 0)) || RELEASE_FLAGS=(--prerelease --latest=false)
gh_release "$TAG" --title "$TAG" --notes-file "$NOTES" "${RELEASE_FLAGS[@]}" -- "${ASSETS[@]}"

SUMS="$WORK/hyprlayer-server-sha256sums.txt"
if ((SHIP_SERVER)); then
  say "GitHub release $SERVER_TAG"
  for bin in "${SERVER_BINS[@]}"; do printf '%s  %s\n' "$(sha256 "$bin")" "$(basename "$bin")"; done >"$SUMS"
  gh_release "$SERVER_TAG" --latest=false --title "hyprlayer-server $SERVER_VERSION" \
    --notes "hyprlayer-server $SERVER_VERSION, first shipped with $PRODUCT_NAME $TAG. $PRODUCT_NAME installs it on remote hosts itself; these binaries are for headless and packaged installs." \
    -- "${SERVER_BINS[@]}" "$SUMS"
fi

say "Checking the published assets"
for file in "${ASSETS[@]}"; do
  if ((DRY_RUN)); then send curl -fsI -L "$BASE/$(basename "$file")"; continue; fi
  curl -fsI -L "$BASE/$(basename "$file")" >/dev/null || die "not reachable: $BASE/$(basename "$file")"
done
if ((SHIP_SERVER && !DRY_RUN)); then
  curl -fsI -L "$SERVER_BASE/hyprlayer-server-sha256sums.txt" >/dev/null || die "not reachable: $SERVER_BASE"
fi

say "Pushing the website"
if ((SITE_CHANGED)); then
  send git -C "$SITE" push -q origin HEAD \
    || die "the website push failed (it may have moved since it was cloned): re-run publish"
fi
LIVE_URL="$(update_base)$(basename "$MANIFEST")"
[[ $LIVE_URL == https://* ]] || die "no DEFAULT_BASE in crates/hyprlayer-client/src/update/mod.rs"
if ((DRY_RUN)); then send curl -fsSL "$LIVE_URL"; else site_wait_live "$LIVE_URL" "$VERSION"; fi

# The server's own packages, from the sums its release published: never from this build's bytes.
published_sums() {
  if ((DRY_RUN == 0)); then curl -fsSL "$SERVER_BASE/hyprlayer-server-sha256sums.txt"
  elif [[ -n $FIXTURES && -f $FIXTURES/server-sums.txt ]]; then cat "$FIXTURES/server-sums.txt"
  elif ((SHIP_SERVER)); then cat "$SUMS"
  else return 1; fi
}
sum_of() { awk -v name="$1" '$2 == name { print $1 }' <<<"$SERVER_SUMS"; }
srcinfo() {
  docker build --quiet --platform linux/amd64 --tag hyprlayer-builder/aur scripts/builders/aur >/dev/null
  docker run --rm --init --platform linux/amd64 --volume "$1:/pkg" hyprlayer-builder/aur /pkg
}
SERVER_SUMS=''
if ((IS_RC == 0)); then
  SERVER_SUMS="$(published_sums)" || warn "no published sums for $SERVER_TAG in a dry run: pass them in --fixtures"
fi
MAC_SERVER_SHA="$(sum_of hyprlayer-server-aarch64-apple-darwin)"
LINUX_SERVER_SHA="$(sum_of hyprlayer-server-x86_64-unknown-linux-gnu)"
[[ -z $SERVER_SUMS || ($MAC_SERVER_SHA =~ ^[0-9a-f]{64}$ && $LINUX_SERVER_SHA =~ ^[0-9a-f]{64}$) ]] \
  || die "$SERVER_TAG's sums lack the macOS or Linux server"

if ((IS_RC)); then
  say "No cask, formula or $SERVER_AUR move for a release candidate"
else
  say "Homebrew tap $TAP_REPO"
  checkout tap gh_clone "$TAP_REPO"
  TAP="$WORK/tap"
  mkdir -p "$TAP/Casks"
  scripts/desktop/render.sh packaging/desktop/homebrew/hyprlayer-desktop.rb VERSION="$VERSION" \
    SHA256="$(sha256 "$DMG")" >"$TAP/Casks/$CASK.rb"
  if command -v ruby >/dev/null; then ruby -c "$TAP/Casks/$CASK.rb" >/dev/null || die "the cask is not valid Ruby"; fi
  commit_push "$TAP" "$CASK $VERSION" origin HEAD

  FORMULA_VERSION="$(sed -nE 's/^  version "(.*)"$/\1/p' "$TAP/$FORMULA_PATH" 2>/dev/null || true)"
  if [[ -n $SERVER_SUMS ]] && newer "$SERVER_VERSION" "$FORMULA_VERSION"; then
    say "Formula hyprlayer-server ${FORMULA_VERSION:-(none)} → $SERVER_VERSION"
    mkdir -p "$TAP/$(dirname "$FORMULA_PATH")"
    # @PLIST@ takes the launchd plist indented into the formula's heredoc; @BIN@ is the formula's own.
    FORMULA="$(cat packaging/homebrew/hyprlayer-server.rb)"
    PLIST="$(sed -E 's/^[[:space:]]+$//; s/^(.)/    \1/' packaging/launchd/ai.brightblock.hyprlayer.server.plist)"
    # Unquoted replacements with patsub_replacement off, as render.sh explains.
    shopt -u patsub_replacement 2>/dev/null || true
    FORMULA="${FORMULA//@VERSION@/$SERVER_VERSION}"
    FORMULA="${FORMULA//@SHA256_MACOS_ARM64@/$MAC_SERVER_SHA}"
    FORMULA="${FORMULA//@SHA256_LINUX_X86_64@/$LINUX_SERVER_SHA}"
    FORMULA="${FORMULA//@PLIST@/$PLIST}"
    printf '%s\n' "$FORMULA" >"$TAP/$FORMULA_PATH"
    ! grep -qE '@(VERSION|SHA256_MACOS_ARM64|SHA256_LINUX_X86_64|PLIST)@' "$TAP/$FORMULA_PATH" \
      || die "the formula kept a placeholder"
    if command -v ruby >/dev/null; then ruby -c "$TAP/$FORMULA_PATH" >/dev/null || die "the formula is not valid Ruby"; fi
    commit_push "$TAP" "hyprlayer-server $SERVER_VERSION" origin HEAD
  else
    say "Formula hyprlayer-server stays at ${FORMULA_VERSION:-(none)}"
  fi

  checkout "aur/$SERVER_AUR" aur_clone "$SERVER_AUR"
  DIR="$WORK/aur/$SERVER_AUR"
  AUR_SERVER_VERSION="$(sed -nE 's/^pkgver=(.*)$/\1/p' "$DIR/PKGBUILD" 2>/dev/null || true)"
  if [[ -n $SERVER_SUMS ]] && newer "$SERVER_VERSION" "$AUR_SERVER_VERSION"; then
    say "AUR $SERVER_AUR ${AUR_SERVER_VERSION:-(none)} → $SERVER_VERSION"
    UNIT=packaging/systemd/hyprlayer-server.service
    sed -e "s/@VERSION@/$SERVER_VERSION/g" -e "s/@SHA256_SERVER@/$LINUX_SERVER_SHA/g" \
      -e "s/@SHA256_UNIT@/$(sha256 "$UNIT")/g" packaging/aur/PKGBUILD-server.in >"$DIR/PKGBUILD"
    cp "$UNIT" "$DIR/"
    srcinfo "$DIR"
    commit_push "$DIR" "$SERVER_AUR $SERVER_VERSION" origin master
  else
    say "AUR $SERVER_AUR stays at ${AUR_SERVER_VERSION:-(none)}"
  fi
fi

# A stable release reaches both channels, so the rc package carries it too.
for pkg in "${AUR_PACKAGES[@]}"; do
  say "AUR $pkg"
  checkout "aur/$pkg" aur_clone "$pkg"
  DIR="$WORK/aur/$pkg"
  git -C "$DIR" rm -rqf --ignore-unmatch . >/dev/null
  cp "$LINUX_OUT/aur/$pkg/PKGBUILD" "$LINUX_OUT/aur/$pkg/.SRCINFO" "$DIR/"
  commit_push "$DIR" "$pkg $("$V" pkgver "$VERSION")" origin master
done

echo ""
if ((DRY_RUN)); then
  ok "Dry run of $TAG done: nothing left this machine. The rendered targets are under ${WORK#"$ROOT"/}/"
else
  ok "Published $PRODUCT_NAME $TAG"
  echo "  Release: https://github.com/$RELEASES_REPO/releases/tag/$TAG"
  for pkg in "${AUR_PACKAGES[@]}"; do echo "  AUR:     https://aur.archlinux.org/packages/$pkg"; done
fi
