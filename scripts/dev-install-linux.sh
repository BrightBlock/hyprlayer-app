#!/usr/bin/env bash
set -euo pipefail

SELF="$0"
ORIGIN_SLUG="BrightBlock/hyprlayer-app"
BOOTSTRAP="bash <(gh api repos/$ORIGIN_SLUG/contents/scripts/dev-install-linux.sh -H 'Accept: application/vnd.github.raw')"
REPO=""
if self_dir="$(cd "$(dirname -- "$SELF")/.." 2>/dev/null && pwd)" \
  && [[ -e "$self_dir/.git" && -f "$self_dir/scripts/$(basename -- "$SELF")" ]]; then
  REPO="$self_dir"
fi

[[ "$(uname -s)" == Linux ]] || {
  printf 'error: this is the Linux installer; on macOS use scripts/dev-install-macos.sh\n' >&2
  exit 1
}

CACHE_DIR="${HYPRLAYER_DEV_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/hyprlayer-dev}"
SRC_DIR="$CACHE_DIR/src"
TARGET_DIR="$CACHE_DIR/target"
PREFIX="${HYPRLAYER_DEV_PREFIX:-$HOME/.local}"
APP_ID="ai.brightblock.hyprlayer.main"
DATA_DIR="$HOME/.local/share/$APP_ID"
CONFIG_DIR="$HOME/.config/$APP_ID"

# The desktop and its server live beside each other in one dir. Its other names come from
# packaging/desktop/names.dev.env at the built commit; the manifest lists what it installed,
# so --uninstall needs no checkout.
APP_LIB="$PREFIX/lib/hyprlayer-dev"
STAMP="$CACHE_DIR/installed-gpui"
MANIFEST="$CACHE_DIR/installed-gpui.paths"
INSTALLED_BIN="$APP_LIB/hyprlayer-native"
INSTALLED_SERVER="$APP_LIB/hyprlayer-server"

# --server-only: what --remote runs on its hosts. Its own stamp, so it never vouches for an app install.
SERVER_STAMP="$CACHE_DIR/installed-server"

REF="origin/main"
SERVER_ONLY=0
FORCE=0
FETCH=1
UNINSTALL=0
VERSION_SUFFIX=1
RESTART_WHEN_IDLE=0
REMOTES=()

step() { printf '\033[1;34m==>\033[0m %s\n' "$*"; }
info() { printf '    %s\n' "$*"; }
die()  { printf '\033[1;31merror:\033[0m %s\n' "$*" >&2; exit 1; }

usage() {
  printf '%s\n' \
    'dev-install-linux.sh - build and install "Hyprlayer Dev" from origin/main' \
    '' \
    '  --server-only         build and install only hyprlayer-server, no app (what' \
    '                        --remote runs on its hosts; needs git, cargo and Zig)' \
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

refresh_caches() {
  command -v update-desktop-database >/dev/null \
    && update-desktop-database -q "$PREFIX/share/applications" 2>/dev/null || true
  command -v gtk-update-icon-cache >/dev/null \
    && gtk-update-icon-cache -qtf "$PREFIX/share/icons/hicolor" 2>/dev/null || true
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --gpui)      shift ;;  # accepted as a no-op; the GPUI desktop is the only client
    --server-only) SERVER_ONLY=1; shift ;;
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

[[ $SERVER_ONLY -eq 0 || ( $UNINSTALL -eq 0 && ${#REMOTES[@]} -eq 0 ) ]] \
  || die "--server-only does not combine with --uninstall or --remote"

if [[ $SERVER_ONLY -eq 1 ]]; then
  STAMP="$SERVER_STAMP"
  INSTALLED_SERVER="$PREFIX/bin/hyprlayer-server"
  INSTALLED_BIN="$INSTALLED_SERVER"
fi

if [[ $UNINSTALL -eq 1 ]]; then
  step "Removing the dev install"
  if [[ -f "$MANIFEST" ]]; then
    while IFS= read -r path; do rm -fv "$path"; done <"$MANIFEST"
  fi
  rm -rfv "$PREFIX/lib/hyprlayer-dev-gpui"
  rm -fv "$PREFIX/bin/Hyprlayer-Dev-GPUI" \
    "$PREFIX/share/applications/Hyprlayer-Dev-GPUI.desktop" \
    "$PREFIX/share/icons/hicolor/32x32/apps/Hyprlayer-Dev-GPUI.png" \
    "$PREFIX/share/icons/hicolor/128x128/apps/Hyprlayer-Dev-GPUI.png" \
    "$PREFIX/share/icons/hicolor/256x256/apps/Hyprlayer-Dev-GPUI.png"
  rmdir "$APP_LIB" 2>/dev/null || true
  rm -fv "$MANIFEST" "$STAMP" "$CACHE_DIR/installed"
  refresh_caches
  info "Kept (delete by hand if you want a clean slate):"
  info "  build cache  $CACHE_DIR"
  info "  app data     $DATA_DIR"
  info "  settings     $CONFIG_DIR"
  exit 0
fi

TOOLS=(git cargo rustc install)
[[ $SERVER_ONLY -eq 0 ]] || TOOLS=(git cargo install)
for tool in "${TOOLS[@]}"; do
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
  local log="$DATA_DIR/logs/restart-when-idle.log"
  mkdir -p "$(dirname "$log")"
  step "Stopping the $APP_ID server once it is idle"
  HYPRLAYER_APP_CONFIG_DIR="$CONFIG_DIR" HYPRLAYER_APP_DATA_DIR="$DATA_DIR" \
    HYPRLAYER_APP_LOG_DIR="$DATA_DIR/logs" \
    setsid -f nohup "$INSTALLED_SERVER" stop --when-idle >"$log" 2>&1 </dev/null
  info "waits for 2 minutes with no working agent or script; log in $log"
}

server_version() {
  sed -n 's/^version = "\(.*\)"$/\1/p' "$SRC_DIR/crates/hyprlayer-server/Cargo.toml" | head -n1
}

install_server_only() {
  if [[ $VERSION_SUFFIX -eq 1 ]]; then
    scripts/desktop/dev-version.sh "+dev.$COMMITS.$SHORT" >/dev/null
  fi
  step "Building hyprlayer-server $(server_version) (release profile)"
  info "target dir: $TARGET_DIR — first run is a cold build, later runs are incremental"
  export CARGO_TARGET_DIR="$TARGET_DIR"
  cargo build --release -p hyprlayer-server

  step "Installing to $PREFIX"
  mkdir -p "$PREFIX/bin"
  # Renamed over, not written into: the server is usually running from here.
  install -m 755 "$TARGET_DIR/release/hyprlayer-server" "$INSTALLED_SERVER.new"
  mv -f "$INSTALLED_SERVER.new" "$INSTALLED_SERVER"
  printf '%s\n' "$SHA" >"$STAMP"

  step "Installed hyprlayer-server $(server_version)"
  info "commit    $SHORT — $SUBJECT"
  info "path      $INSTALLED_SERVER"
}

install_remotes() {
  [[ ${#REMOTES[@]} -gt 0 ]] || return 0
  local sv flags=() host
  sv="$(server_version)"
  [[ $FORCE -eq 1 ]] && flags+=(--force)
  [[ $VERSION_SUFFIX -eq 0 ]] && flags+=(--no-version-suffix)
  for host in "${REMOTES[@]}"; do
    "$SRC_DIR/scripts/dev-install-remote.sh" --host "$host" --ref "$SHA" --app-id "$APP_ID" \
      --version "$sv" --cache-root "$DATA_DIR/server-cache" ${flags[@]+"${flags[@]}"} \
      || die "--remote $host failed"
  done
}

install_desktop() {
  [[ -f packaging/desktop/names.dev.env && -f scripts/desktop/dev-version.sh ]] \
    || die "$SHORT predates the GPUI dev install (no packaging/desktop/names.dev.env)"
  . packaging/desktop/names.env
  . packaging/desktop/names.dev.env
  [[ "$IDENTIFIER" == "$APP_ID" ]] || die "names.dev.env's profile is $IDENTIFIER, not $APP_ID"
  local version triple bin path icon_dir
  if [[ $VERSION_SUFFIX -eq 1 ]]; then
    version="$(scripts/desktop/dev-version.sh "+dev.$COMMITS.$SHORT")"
  else
    version="$(sed -nE 's/^version = "(.*)"$/\1/p' crates/hyprlayer-desktop/Cargo.toml | head -n1)"
  fi
  triple="$(rustc -vV | sed -n 's/^host: //p')"

  step "Building $PRODUCT_NAME $version (release profile, no packaged feature)"
  info "target dir: $TARGET_DIR — first run is a cold build, later runs are incremental"
  export CARGO_TARGET_DIR="$TARGET_DIR"
  HYPRLAYER_DESKTOP_IDENTIFIER="$IDENTIFIER" scripts/desktop/compile.sh "$triple" ""
  bin="$TARGET_DIR/$triple/release"

  step "Installing to $PREFIX"
  local installed=("$INSTALLED_BIN" "$INSTALLED_SERVER" "$PREFIX/bin/$LINUX_BIN"
    "$PREFIX/share/applications/$LINUX_BIN.desktop")
  mkdir -p "$APP_LIB" "$PREFIX/bin" "$PREFIX/share/applications"
  # Renamed over, not written into: the server is usually running from here.
  install -m 755 "$bin/hyprlayer-native" "$INSTALLED_BIN.new"
  mv -f "$INSTALLED_BIN.new" "$INSTALLED_BIN"
  install -m 755 "$bin/hyprlayer-server" "$INSTALLED_SERVER.new"
  mv -f "$INSTALLED_SERVER.new" "$INSTALLED_SERVER"
  ln -sfn "$INSTALLED_BIN" "$PREFIX/bin/$LINUX_BIN"
  icon_dir="packaging/desktop/icons"
  for icon in 32x32:32x32.png 128x128:128x128.png 256x256:128x128@2x.png; do
    path="$PREFIX/share/icons/hicolor/${icon%%:*}/apps/$LINUX_BIN.png"
    mkdir -p "$(dirname "$path")"
    install -m 644 "$icon_dir/${icon##*:}" "$path"
    installed+=("$path")
  done
  scripts/desktop/render.sh --dev packaging/desktop/linux/hyprlayer-desktop.desktop \
    >"$PREFIX/share/applications/$LINUX_BIN.desktop"
  refresh_caches
  printf '%s\n' "${installed[@]}" >"$MANIFEST"
  printf '%s\n' "$SHA" >"$STAMP"

  step "Installed $PRODUCT_NAME $version"
  info "commit    $SHORT — $SUBJECT"
  info "path      $INSTALLED_BIN"
  info "launch    $LINUX_BIN   (or \"$PRODUCT_NAME\" in the app launcher; window class $LINUX_WM_CLASS)"
  info "data      $DATA_DIR  (separate from the released app)"
  if [[ -n "$REPO" ]]; then
    info "refresh   $REPO/scripts/dev-install-linux.sh"
  else
    info "refresh   $BOOTSTRAP"
  fi
}

if [[ $FORCE -eq 0 && -x "$INSTALLED_BIN" && -f "$STAMP" ]] && grep -qx "$SHA" "$STAMP"; then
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

if [[ $SERVER_ONLY -eq 1 ]]; then
  install_server_only
  restart_when_idle
  exit 0
fi

install_desktop
restart_when_idle
install_remotes
