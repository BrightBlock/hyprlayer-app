#!/usr/bin/env bash
set -euo pipefail

SELF="$0"
ORIGIN_SLUG="BrightBlock/hyprlayer-app"
BOOTSTRAP="bash <(gh api repos/$ORIGIN_SLUG/contents/scripts/dev-install-macos.sh -H 'Accept: application/vnd.github.raw')"
REPO=""
if self_dir="$(cd "$(dirname -- "$SELF")/.." 2>/dev/null && pwd)" \
  && [[ -e "$self_dir/.git" && -f "$self_dir/scripts/$(basename -- "$SELF")" ]]; then
  REPO="$self_dir"
fi

[[ "$(uname -s)" == Darwin ]] || {
  printf 'error: this is the macOS installer; on Linux use scripts/dev-install-linux.sh\n' >&2
  exit 1
}

CACHE_DIR="${HYPRLAYER_DEV_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/hyprlayer-dev}"
SRC_DIR="$CACHE_DIR/src"
TARGET_DIR="$CACHE_DIR/target"
APPDIR="${HYPRLAYER_DEV_APPDIR:-$HOME/Applications}"
APP_ID="ai.brightblock.hyprlayer.main"
DATA_DIR="$HOME/Library/Application Support/$APP_ID"

# Names come from packaging/desktop/names.dev.env at the built commit. The manifest names the
# bundle it installed, so --uninstall needs no checkout.
STAMP="$CACHE_DIR/installed-gpui"
MANIFEST="$CACHE_DIR/installed-gpui.paths"
APP_BUNDLE="$(head -n1 "$MANIFEST" 2>/dev/null || true)"

REF="origin/main"
FORCE=0
FETCH=1
UNINSTALL=0
VERSION_SUFFIX=1
RESTART_WHEN_IDLE=0
REMOTES=()

step() { printf '\033[1;34m==>\033[0m %s\n' "$*"; }
info() { printf '    %s\n' "$*"; }
warn() { printf '\033[1;33mwarning:\033[0m %s\n' "$*" >&2; }
die()  { printf '\033[1;31merror:\033[0m %s\n' "$*" >&2; exit 1; }

usage() {
  printf '%s\n' \
    'dev-install-macos.sh - build and install "Hyprlayer Dev" from origin/main' \
    '' \
    '  --force               rebuild even if the ref has not moved' \
    '  --ref <ref>           track something else (a branch, tag, SHA)' \
    '  --no-fetch            use what is already fetched (offline)' \
    '  --no-version-suffix   build a bare x.y.z' \
    '  --remote <ssh-host>   also build this commit'"'"'s server (only the server) on a' \
    '                        Linux host and share it (repeatable; the host must pin' \
    '                        this profile)' \
    '  --restart-when-idle   stop the running server once nothing runs on it, so the' \
    '                        app reconnects to the new one (waits in the background)' \
    '  --uninstall           remove the install (keeps its data dir)'
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --gpui)      shift ;;  # accepted as a no-op; the GPUI desktop is the only client
    --force)     FORCE=1; shift ;;
    --no-fetch)  FETCH=0; shift ;;
    --uninstall) UNINSTALL=1; shift ;;
    --restart-when-idle) RESTART_WHEN_IDLE=1; shift ;;
    --no-version-suffix) VERSION_SUFFIX=0; shift ;;
    --ref)       REF="${2:?--ref needs a value}"; shift 2 ;;
    --remote)    REMOTES+=("${2:?--remote needs a host}"); shift 2 ;;
    -h|--help)   usage; exit 0 ;;
    *)           die "unknown argument: $1" ;;
  esac
done

if [[ $UNINSTALL -eq 1 ]]; then
  step "Removing the dev install"
  for bundle in "$APP_BUNDLE" "$APPDIR/Hyprlayer Dev.app" "$APPDIR/Hyprlayer Dev GPUI.app"; do
    if [[ -n "$bundle" && -e "$bundle" ]]; then
      rm -rf "$bundle"
      info "removed $bundle"
    fi
  done
  rm -fv "$MANIFEST" "$STAMP" "$CACHE_DIR/installed"
  info "Kept (delete by hand if you want a clean slate):"
  info "  build cache  $CACHE_DIR"
  info "  app data     $DATA_DIR"
  exit 0
fi

for tool in git cargo rustc rustup; do
  command -v "$tool" >/dev/null || die "missing required tool: $tool"
done

if [[ ! -d "$SRC_DIR/.git" ]]; then
  step "Creating build clone at $SRC_DIR"
  mkdir -p "$CACHE_DIR"
  rm -rf "$SRC_DIR"
  if [[ -n "$REPO" ]]; then
    git clone --quiet "$REPO" "$SRC_DIR"
    git -C "$SRC_DIR" remote set-url origin "$(git -C "$REPO" remote get-url origin)"
  elif [[ -z "${HYPRLAYER_DEV_ORIGIN:-}" ]] && command -v gh >/dev/null; then
    info "source: $ORIGIN_SLUG via gh"
    gh repo clone "$ORIGIN_SLUG" "$SRC_DIR" -- --quiet \
      || die "clone failed — is gh authenticated for $ORIGIN_SLUG? (gh auth status)"
  else
    info "source: ${HYPRLAYER_DEV_ORIGIN:-https://github.com/$ORIGIN_SLUG.git}"
    git clone --quiet "${HYPRLAYER_DEV_ORIGIN:-https://github.com/$ORIGIN_SLUG.git}" "$SRC_DIR"
  fi
fi

if [[ $FETCH -eq 1 ]]; then
  step "Fetching $REF"
  # --force: origin's tags win. A clone from before the repo's history rewrite holds tags of the same
  # names on old commits, and a plain fetch refuses to move them.
  git -C "$SRC_DIR" fetch --quiet --force --prune --tags origin \
    || die "fetch failed (try --no-fetch to build what's already here)"
fi

SHA="$(git -C "$SRC_DIR" rev-parse --verify "$REF^{commit}" 2>/dev/null)" \
  || die "no such ref in the build clone: $REF"
SHORT="${SHA:0:8}"  # fixed width: --short varies by repo, and --remote compares versions across hosts
COMMITS="$(git -C "$SRC_DIR" rev-list --count "$SHA")"
SUBJECT="$(git -C "$SRC_DIR" log -1 --format=%s "$SHA")"

restart_when_idle() {
  [[ $RESTART_WHEN_IDLE -eq 1 ]] || return 0
  local log_dir="$HOME/Library/Logs/$APP_ID"
  local log="$log_dir/restart-when-idle.log"
  mkdir -p "$log_dir"
  step "Stopping the $APP_ID server once it is idle"
  HYPRLAYER_APP_CONFIG_DIR="$DATA_DIR" HYPRLAYER_APP_DATA_DIR="$DATA_DIR" HYPRLAYER_APP_LOG_DIR="$log_dir" \
    nohup "$APP_BUNDLE/Contents/MacOS/hyprlayer-server" stop --when-idle >"$log" 2>&1 </dev/null &
  disown
  info "waits for 2 minutes with no working agent or script; log in $log"
}

install_remotes() {
  [[ ${#REMOTES[@]} -gt 0 ]] || return 0
  local server_version flags=() host
  server_version="$(sed -n 's/^version = "\(.*\)"$/\1/p' "$SRC_DIR/crates/hyprlayer-server/Cargo.toml" | head -n1)"
  [[ $FORCE -eq 1 ]] && flags+=(--force)
  [[ $VERSION_SUFFIX -eq 0 ]] && flags+=(--no-version-suffix)
  for host in "${REMOTES[@]}"; do
    "$SRC_DIR/scripts/dev-install-remote.sh" --host "$host" --ref "$SHA" --app-id "$APP_ID" \
      --version "$server_version" --cache-root "$DATA_DIR/server-cache" ${flags[@]+"${flags[@]}"} \
      || die "--remote $host failed"
  done
}

install_desktop() {
  [[ -f packaging/desktop/names.dev.env && -f scripts/desktop/dev-version.sh ]] \
    || die "$SHORT predates the GPUI dev install (no packaging/desktop/names.dev.env)"
  . packaging/desktop/names.env
  . packaging/desktop/names.dev.env
  [[ "$IDENTIFIER" == "$APP_ID" ]] || die "names.dev.env's profile is $IDENTIFIER, not $APP_ID"
  [[ $VERSION_SUFFIX -eq 0 ]] || scripts/desktop/dev-version.sh "+dev.$COMMITS.$SHORT" >/dev/null

  local out="$CACHE_DIR/gpui-out" built version
  step "Building $PRODUCT_NAME (release profile, no packaged feature, ad hoc)"
  info "target dir: $TARGET_DIR — first run is a cold build, later runs are incremental"
  export CARGO_TARGET_DIR="$TARGET_DIR"
  unset APPLE_SIGNING_IDENTITY APPLE_API_KEY APPLE_API_ISSUER APPLE_API_KEY_PATH
  cargo xtask build-macos --dev --out "$out" | tee "$CACHE_DIR/gpui-build.log"
  built="$(sed -n 's/^APP=//p' "$CACHE_DIR/gpui-build.log")"
  version="$(sed -n 's/^VERSION=//p' "$CACHE_DIR/gpui-build.log")"
  [[ -d "$built" ]] || die "expected bundle not found: $built"

  APP_BUNDLE="$APPDIR/$MAC_APP"
  step "Installing to $APPDIR"
  if pgrep -f "$APP_BUNDLE/Contents/MacOS/" >/dev/null 2>&1; then
    warn "$PRODUCT_NAME is running — quit it and rerun for a clean swap"
  fi
  mkdir -p "$APPDIR"
  local stage="$APPDIR/.$MAC_APP.new"
  rm -rf "$stage"
  ditto "$built" "$stage"
  rm -rf "$APP_BUNDLE"
  mv "$stage" "$APP_BUNDLE"
  touch "$APP_BUNDLE"
  printf '%s\n' "$APP_BUNDLE" >"$MANIFEST"
  printf '%s\n' "$SHA" >"$STAMP"

  step "Installed $PRODUCT_NAME $version"
  info "commit    $SHORT — $SUBJECT"
  info "path      $APP_BUNDLE"
  info "launch    open -a \"$PRODUCT_NAME\"   (or \"$PRODUCT_NAME\" in Spotlight)"
  info "data      $DATA_DIR  (separate from the released app)"
  if [[ -n "$REPO" ]]; then
    info "refresh   $REPO/scripts/dev-install-macos.sh"
  else
    info "refresh   $BOOTSTRAP"
  fi
}

if [[ $FORCE -eq 0 && -n "$APP_BUNDLE" && -d "$APP_BUNDLE" && -f "$STAMP" ]] && grep -qx "$SHA" "$STAMP"; then
  step "Already on $REF ($SHORT — $SUBJECT)"
  info "Nothing to build. Use --force to rebuild anyway."
  restart_when_idle
  install_remotes
  exit 0
fi

step "Checking out $SHORT — $SUBJECT"
# --force: a prior build leaves its +dev version stamp in Cargo.toml/Cargo.lock.
git -C "$SRC_DIR" checkout --quiet --force --detach "$SHA"
git -C "$SRC_DIR" reset --hard --quiet "$SHA"
git -C "$SRC_DIR" clean -qfd

cd "$SRC_DIR"
. scripts/zig.sh
hl_zig "$PWD"

install_desktop
restart_when_idle
install_remotes
