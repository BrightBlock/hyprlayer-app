#!/usr/bin/env bash
# A test server in a Docker container with a throwaway data dir; the client runs on this machine (Decision 27).
# usage: container.sh build | start ssh|socket [--profile <dir>] | attach <run> | sh <run> <script> | serve <run> | rpc <run> <cmd> [json]
#   | settings <run> <jq filter> | stub <run> pty-claude|pty-codex|screen-tui | drive <run> <op>... | audit <run> | stop <run>
set -euo pipefail

ROOT=$(git rev-parse --show-toplevel)
SKILL=$ROOT/.claude/skills/verify-hyprlayer
LABEL=hyprlayer-verify
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/crates/hyprlayer-server/Cargo.toml" | head -1)
die() { echo "container.sh: $*" >&2; exit 1; }

# On macOS the test containers run on the Linux test host unless DOCKER_HOST says otherwise.
[ "$(uname -s)" != Darwin ] || [ -n "${DOCKER_HOST:-}" ] || eval "$("$ROOT/scripts/remote-host.sh" env)"
case ${DOCKER_HOST:-} in
  ssh://*) REMOTE=1 DEST=${DOCKER_HOST#ssh://} DEST=${DEST%:*} ;;
  *) REMOTE='' ;;
esac
# The client relays only to Linux x86_64 (triple_for_uname), so an arm64 daemon runs the amd64 image.
case "$(docker version --format '{{.Server.Arch}}')" in
  amd64) TAG=native SUFFIX='' ;;
  arm64) TAG=amd64 SUFFIX=-amd64 ;;
  *) die "no container recipe for this Docker daemon" ;;
esac
PLATFORM=linux/amd64
# The tier's remote-host Dockerfile on trixie: the released hyprlayer CLI needs glibc 2.38, bookworm has 2.36.
IMAGE=hyprlayer-verify/remote-host:$TAG
OUT=$ROOT/target/e2e/linux$SUFFIX/release
# Per checkout, as containers.rs keys it: a target volume shared across worktrees serves other branches' stale builds.
KEY=$(basename "$ROOT" | tr -c 'A-Za-z0-9_.\n-' -)

ensure_tag() { docker image inspect "$2" > /dev/null 2>&1 || echo "FROM $1" | docker build --quiet --platform $PLATFORM --tag "$2" - > /dev/null; }
image() { docker build --quiet --platform $PLATFORM --build-arg "BASE=$2" --tag "$3" "$ROOT/crates/hyprlayer-e2e/containers/$1" > /dev/null; }

# Mirrors containers.rs: the same images, builder, cache volumes and output dir as the container tier.
build() {
  ensure_tag rust:1-bookworm hyprlayer-e2e/rust-base:$TAG
  ensure_tag debian:trixie-slim hyprlayer-verify/host-base:$TAG
  image builder hyprlayer-e2e/rust-base:$TAG hyprlayer-e2e/builder:$TAG
  image remote-host hyprlayer-verify/host-base:$TAG "$IMAGE"
  mkdir -p "$OUT"
  # A bind mount names a path on the daemon's machine, so a remote build works on a synced copy.
  local src=$ROOT out=$OUT
  if [ -n "$REMOTE" ]; then
    src=$("$ROOT/scripts/remote-host.sh" sync | tail -1)
    out=$src.out
  fi
  local target=hyprlayer-e2e-target$SUFFIX-$KEY
  "$ROOT/scripts/sweep-target-volumes.sh" "$target"
  # Two builds, so the server's features match the tier's and its cache doesn't churn.
  docker run --rm --platform $PLATFORM -v "$src:/src:ro" -v "$out:/out" \
    -v hyprlayer-e2e-cargo$SUFFIX:/usr/local/cargo/registry \
    --mount "type=volume,src=$target,dst=/target,volume-label=hyprlayer.per-checkout=1" \
    -e CARGO_TARGET_DIR=/target -e CARGO_PROFILE_RELEASE_LTO=off -e CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 \
    -w /src hyprlayer-e2e/builder:$TAG bash -c '
      . scripts/zig.sh && hl_zig /src \
      && cargo build --release --locked --quiet --package hyprlayer-server --bin hyprlayer-server \
      && cargo build --release --locked --quiet --package hyprlayer-e2e --bin goal_claude \
      && for b in hyprlayer-server goal_claude; do cp /target/release/$b /out/.$b.tmp && mv -f /out/.$b.tmp /out/$b; done'
  [ -z "$REMOTE" ] || rsync -a -e "$ROOT/scripts/remote-host-ssh/ssh -p 22" \
    "$DEST:$out/hyprlayer-server" "$DEST:$out/goal_claude" "$OUT/"
  # The CLI release the E2E tier pins; a git import runs `thoughts init` through it.
  local cli
  cli=$(sed -n 's/^pub(crate) const CLI_VERSION: &str = "\(.*\)";$/\1/p' "$ROOT/crates/hyprlayer-e2e/src/cli_assets.rs")
  [ -n "$cli" ] || die "no CLI_VERSION in crates/hyprlayer-e2e/src/cli_assets.rs"
  [ -x "$OUT/hyprlayer-$cli" ] || { curl -fsSL -o "$OUT/hyprlayer-$cli" \
    "https://github.com/BrightBlock/hyprlayer-cli/releases/download/v$cli/hyprlayer-x86_64-unknown-linux-gnu" \
    && chmod +x "$OUT/hyprlayer-$cli"; }
  ln -sf "hyprlayer-$cli" "$OUT/hyprlayer"
  ls -lL "$OUT/hyprlayer-server" "$OUT/goal_claude" "$OUT/hyprlayer"
}

# On Hyprland, a rule per run sends only that run's window (class Hyprlayer-Debug-<suffix>) to a silent workspace.
hypr_rule() {
  [ -n "${HYPRLAND_INSTANCE_SIGNATURE:-}" ] && command -v hyprctl > /dev/null || return 0
  if [ "$2" = on ]; then
    hyprctl eval "hl.window_rule({ name = \"$1\", match = { class = \"^Hyprlayer-Debug-$1\$\" }, workspace = \"${HL_VERIFY_WORKSPACE:-2} silent\", no_initial_focus = true, render_unfocused = true })" > /dev/null
  else
    hyprctl eval "hl.window_rule({ name = \"$1\", enabled = false })" > /dev/null
  fi
}

run_env() {
  [ -f "${1:-}/run.env" ] || die "not a run dir: ${1:-}"
  # shellcheck disable=SC1091
  . "$1/run.env"
}
owner() { docker inspect -f "{{index .Config.Labels \"$LABEL.run\"}}" "$NAME" 2> /dev/null || true; }
load() {
  run_env "$1"
  [ "$(owner)" = "$R" ] || die "no container $NAME labelled for $R"
}

# Runs a script in the container as the server's user, from its home.
in_box() {
  if [ "$MODE" = socket ]; then
    docker exec --user "$(id -u):$(id -g)" -e HOME="$HHOME" -w "$HHOME" "$NAME" sh -c "$1"
  else
    docker exec --user e2e -w /home/e2e "$NAME" sh -c "$1"
  fi
}

# Socket mode: serve in the container and wait for the socket. XDG_RUNTIME_DIR is unset, so it lands in the data dir.
serve() {
  rm -f "$DATA/.server-socket"
  docker exec --detach --user "$(id -u):$(id -g)" -w "$HHOME" -e HOME="$HHOME" -e GIT_CONFIG_NOSYSTEM=1 \
    -e HYPRLAYER_APP_CONFIG_DIR="$CONF" -e HYPRLAYER_APP_DATA_DIR="$DATA" -e HYPRLAYER_APP_LOG_DIR="$LOGS" \
    "$NAME" /opt/hl/hyprlayer-server serve
  for _ in $(seq 1 120); do [ -S "$(cat "$DATA/.server-socket" 2> /dev/null)" ] && return; sleep 0.5; done
  die "the server in $NAME never listened; see $LOGS"
}

# --profile serves an existing profile dir laid out as an E2E sandbox (home, app-config, app-data, logs, tmp).
start() {
  local mode=${1:-} profile=''
  [ "${2:-}" != --profile ] || profile=$(cd "${3:?--profile needs a dir}" && pwd -P)
  MODE=$mode
  [ "$mode" = ssh ] || [ "$mode" = socket ] || die "start ssh|socket [--profile <dir>]"
  [ "$mode" = ssh ] || { [ "$(uname -s)" = Linux ] && [ -z "$REMOTE" ]; } || die "socket mode needs a local Docker on Linux: a Unix socket doesn't cross a VM or a network"
  [ -z "$profile" ] || [ -z "$REMOTE" ] || die "--profile mounts a local dir, which a remote Docker can't see"
  [ -z "$profile" ] || [ -d "$profile/app-data" ] || die "$profile has no app-data: not a sandbox"
  [ -z "$profile" ] || "$SKILL/real-login.sh" check --links-only "$profile" || exit 1
  [ -x "$OUT/hyprlayer-server" ] && [ -x "$OUT/goal_claude" ] && [ -x "$OUT/hyprlayer" ] || die "run container.sh build first"
  # Short, so the client's sockets under it bind.
  R=$(cd "$(mktemp -d /tmp/hlc-XXXXXX)" && pwd -P)
  touch "$R/audit.stamp"
  NAME=hl-verify-${R##*-}
  EV=$ROOT/target/verify/$NAME
  mkdir -p "$R/ssh" "$R/tmp" "$R/cache" "$R/client/config" "$R/client/data" "$EV"
  # A mounted dir sits at the same path on both sides, so .server-socket and stored paths mean the same.
  local mount=()
  if [ -n "$profile" ]; then
    CONF=$profile/app-config DATA=$profile/app-data LOGS=$profile/logs HHOME=$profile/home
    mount=(--volume "$profile:$profile")
  elif [ "$mode" = socket ]; then
    CONF=$R/srv/config DATA=$R/srv/data LOGS=$R/srv/logs HHOME=$R/srv/home
    mkdir -p "$CONF" "$DATA" "$LOGS" "$R/srv/bin" "$HHOME"
    mount=(--volume "$R/srv:$R/srv")
  else
    CONF=/home/e2e/.config/ai.brightblock.hyprlayer DATA=/home/e2e/.local/share/ai.brightblock.hyprlayer LOGS='' HHOME=/home/e2e
  fi
  # The test host's firewall drops published ports, so a remote container's sshd is reached through an ssh hop.
  local proxy=''
  [ -z "$REMOTE" ] || proxy="ProxyCommand $ROOT/scripts/remote-host-ssh/ssh -p 22 -W 127.0.0.1:%p $DEST"
  # PermitUserEnvironment lets --profile point the relay's server at the mounted profile.
  docker run --detach --rm --label "$LABEL=1" --label "$LABEL.run=$R" --name "$NAME" \
    --platform $PLATFORM --publish 127.0.0.1::22 ${mount[@]+"${mount[@]}"} "$IMAGE" \
    sh -c 'exec /usr/sbin/sshd -D -e -o PermitUserEnvironment=yes' > /dev/null
  PORT=$(docker port "$NAME" 22/tcp | head -1 | sed 's/.*://')
  cat > "$R/run.env" << EOF
NAME=$NAME
MODE=$mode
R=$R
EV=$EV
PROFILE=$profile
CONF=$CONF
DATA=$DATA
LOGS=$LOGS
HHOME=$HHOME
PORT=$PORT
VERSION=$VERSION
EOF

  ssh-keygen -t ed25519 -N '' -q -C "$NAME" -f "$R/ssh/id_ed25519"
  # -F and IdentityAgent none: ~/.ssh/config, known_hosts and the user's agent never take part.
  cat > "$R/ssh/config" << EOF
Host $NAME
  HostName 127.0.0.1
  $proxy
  Port $PORT
  User e2e
  IdentityFile $R/ssh/id_ed25519
  IdentitiesOnly yes
  IdentityAgent none
  StrictHostKeyChecking accept-new
  UserKnownHostsFile $R/ssh/known_hosts
  BatchMode yes
  LogLevel ERROR
  ConnectTimeout 10
EOF
  printf '#!/bin/sh\nexec /usr/bin/ssh -F "%s" "$@"\n' "$R/ssh/config" > "$R/ssh/ssh"
  chmod +x "$R/ssh/ssh"
  docker exec -i --user e2e "$NAME" sh -c 'mkdir -p ~/.ssh && chmod 700 ~/.ssh && cat > ~/.ssh/authorized_keys && chmod 600 ~/.ssh/authorized_keys' < "$R/ssh/id_ed25519.pub"
  docker cp -q "$OUT/hyprlayer-server" "$NAME:/tmp/hyprlayer-server"
  docker cp -q "$OUT/goal_claude" "$NAME:/tmp/claude"
  docker cp -qL "$OUT/hyprlayer" "$NAME:/tmp/hyprlayer"
  docker exec "$NAME" sh -c 'install -D -m 755 /tmp/hyprlayer-server /opt/hl/hyprlayer-server && install -m 755 /tmp/hyprlayer /usr/local/bin/hyprlayer'


  if [ "$mode" = socket ]; then
    if [ -z "$profile" ]; then
      cp "$OUT/goal_claude" "$R/srv/bin/claude"
      printf '{"binaryOverrides":{"claude":"%s/bin/claude"}}\n' "$R/srv" > "$CONF/settings.json"
    fi
    serve
  else
    in_box "install -D -m 755 /opt/hl/hyprlayer-server ~/.hyprlayer/server/$VERSION/hyprlayer-server"
    if [ -z "$profile" ]; then
      in_box "install -D -m 755 /tmp/claude ~/bin/claude && mkdir -p $CONF \
        && printf '{\"binaryOverrides\":{\"claude\":\"/home/e2e/bin/claude\"}}\n' > $CONF/settings.json"
    else
      # The mount reads as root-owned, so git and libgit2 need safe.directory to open its repos.
      in_box "mkdir -m 700 -p ~/run && printf '%s\n' HYPRLAYER_APP_CONFIG_DIR=$CONF HYPRLAYER_APP_DATA_DIR=$DATA \
        HYPRLAYER_APP_LOG_DIR=$LOGS TMPDIR=$profile/tmp GIT_CONFIG_NOSYSTEM=1 XDG_RUNTIME_DIR=/home/e2e/run > ~/.ssh/environment \
        && printf '[include]\n\tpath = %s/.gitconfig\n[safe]\n\tdirectory = *\n' $HHOME > ~/.gitconfig"
    fi
    printf '{"hosts":[{"destination":"%s","label":"%s"}],"active":"%s"}\n' "$NAME" "$NAME" "$NAME" > "$R/client/config/hosts.json"
    # A staged copy, so the client compares the host's bytes with its own (provision::inspect).
    local cache=$R/client/data/server-cache/$VERSION
    mkdir -p "$cache" && cp "$OUT/hyprlayer-server" "$cache/hyprlayer-server-x86_64-unknown-linux-gnu"
    for _ in $(seq 1 60); do "$R/ssh/ssh" "$NAME" true 2> /dev/null && break; sleep 0.5; done
    "$R/ssh/ssh" "$NAME" true || die "sshd in $NAME never accepted the key"
  fi
  # A fresh profile gets the CLI config a launch needs; it lands in the container.
  if [ -z "$profile" ]; then
    rpc "$R" init_thoughts_repo "{\"user\":\"verify\",\"source\":{\"Create\":{\"path\":\"$HHOME/thoughts\"}}}" \
      | grep -q '"ok"' || die "onboarding the server in $NAME failed"
  fi
  hypr_rule "$NAME" on
  echo "run: $R"
  attach "$R"
}

attach() {
  load "$1"
  local client=(--identifier "ai.brightblock.hyprlayer.$NAME" --profile-dir "$R/client")
  # TMPDIR holds the drive and ssh control sockets; XDG_CACHE_HOME holds Mesa's shader cache on Linux.
  local env="TMPDIR=$R/tmp XDG_CACHE_HOME=$R/cache"
  echo "attach the client:"
  if [ "$MODE" = socket ]; then
    echo "  $env target/debug/hyprlayer-native ${client[*]} --attach $DATA 2> $R/client.log & echo \$! > $R/client.pid"
  else
    echo "  $env HYPRLAYER_SSH=$R/ssh/ssh target/debug/hyprlayer-native ${client[*]} 2> $R/client.log & echo \$! > $R/client.pid"
  fi
  echo "drive socket: \$(cat $R/client/data/native-drive-socket)"
  [ -z "${HYPRLAND_INSTANCE_SIGNATURE:-}" ] || echo "Hyprland: the window (class Hyprlayer-Debug-$NAME) goes to the silent workspace $NAME; stop removes the rule."
}

rpc() {
  load "$1"
  local to
  if [ "$MODE" = socket ]; then
    to=$(cat "$DATA/.server-socket")
  else
    to=$(printf '["%s","%s","\\"$HOME/.hyprlayer/server/%s/hyprlayer-server\\" relay"]' "$R/ssh/ssh" "$NAME" "$VERSION")
  fi
  printf '%s' "${3:-"{}"}" > "$R/tmp/args.json"
  node "$SKILL/windows/rpc.cjs" "$to" "$2" "$R/tmp/args.json"
}

# The app settings through the server: get_app_settings, the jq filter, set_app_settings. Prints what it saved.
settings() {
  load "$1"
  local got
  got=$(RPC_FULL=1 rpc "$R" get_app_settings | sed -n 's/^get_app_settings -> //p')
  [ -n "$got" ] || die "get_app_settings answered nothing"
  jq -ce ".ok.get_app_settings | {settings: ($2)}" <<< "$got" > "$R/tmp/settings.json" || die "the filter failed on: $got"
  RPC_FULL=1 rpc "$R" set_app_settings "$(cat "$R/tmp/settings.json")" | sed -n 's/^set_app_settings -> //p' | jq -c ".ok.set_app_settings // ."
}

# Installs an E2E PTY stub (crates/hyprlayer-e2e/src/agent_stub.rs) as <HHOME>/engines/<name>; it logs to
# <HHOME>/agent-control/<terminal id>/. Point an engine at the printed path with `settings`.
stub() {
  load "$1"
  local name=${2:-} const
  case "$name" in
    pty-claude) const=PTY_CLAUDE ;;
    pty-codex) const=PTY_CODEX ;;
    screen-tui) const=SCREEN_TUI ;;
    *) die "stub <run> pty-claude|pty-codex|screen-tui" ;;
  esac
  awk -v c="$const" 'index($0, "pub const " c ": &str = r#\"") == 1 {f=1; sub(/^.*r#"/, ""); print; next} f && /^"#;/ {exit} f' \
    "$ROOT/crates/hyprlayer-e2e/src/agent_stub.rs" > "$R/tmp/$name"
  sh -n "$R/tmp/$name" && [ -s "$R/tmp/$name" ] || die "could not extract $const"
  local user=e2e
  [ "$MODE" != socket ] || user="$(id -u):$(id -g)"
  docker exec -i --user "$user" -w "$HHOME" "$NAME" sh -c \
    "mkdir -p engines agent-control && cat > engines/$name && chmod 755 engines/$name" < "$R/tmp/$name"
  echo "$HHOME/engines/$name"
}

drive() {
  load "$1"
  shift
  python3 -I - "$R/client/data/native-drive-socket" "$@" << 'EOF'
import socket, sys
s = socket.socket(socket.AF_UNIX); s.settimeout(30)
s.connect(open(sys.argv[1]).read().strip())
f = s.makefile("rw")
for op in sys.argv[2:]:
    f.write(op + "\n"); f.flush(); print(f.readline().strip())
EOF
}

# Every path under ~ changed since start, outside the run dir. Metadata only; never opens a file. stop runs it last.
audit() {
  local prune=(node_modules target)
  local tcc=(Desktop Documents Downloads Pictures Movies Music .Trash Library/Mobile\ Documents Library/Containers
    "Library/Group Containers" "Library/Daemon Containers" Library/Mail Library/Messages Library/Safari Library/Calendars
    Library/Reminders Library/Photos Library/Cookies Library/HomeKit Library/Accounts Library/Suggestions Library/Biome
    Library/IdentityServices Library/Metadata Library/Trial Library/Sharing Library/Shortcuts Library/PersonalizationPortrait
    Library/DuetExpertCenter Library/IntelligencePlatform Library/Autosave\ Information Library/Application\ Support/AddressBook
    Library/Application\ Support/CallHistoryDB Library/Application\ Support/com.apple.TCC Library/Application\ Support/MobileSync
    Library/Application\ Support/Knowledge Library/Application\ Support/FileProvider Library/CloudStorage)
  local expr=() p
  for p in "${prune[@]}"; do expr+=(-name "$p" -o); done
  # Protected folders would raise a TCC prompt on the user's screen.
  [ "$(uname -s)" = Darwin ] && for p in "${tcc[@]}"; do expr+=(-path "$HOME/$p" -o); done
  expr+=(-path "$R")
  local list
  list=$EV/audit-$(date +%H%M%S).txt
  {
    echo "# changed under $HOME since $(date -r "$R/audit.stamp" '+%F %T'), pruned: ${prune[*]}$([ "$(uname -s)" = Darwin ] && echo ", the TCC-protected folders")"
    find "$HOME" \( "${expr[@]}" \) -prune -o -newer "$R/audit.stamp" -print 2> /dev/null | sort
  } > "$list"
  echo "$(($(wc -l < "$list") - 1)) changed paths in $list; other processes' writes are expected there, attribute each."
  echo "# naming this run ($NAME), or ~/.ssh, ~/.hyprlayer, Saved Application State, Mesa's shader caches; each must be zero:"
  grep -cF "$NAME" "$list" || true
  grep -cE "^$HOME/(\.ssh|\.hyprlayer)(/|$)|Saved Application State/.*[Hh]yprlayer|^$HOME/\.cache/(mesa_shader_cache|radv_builtin_shaders)" "$list" || true
}

stop() {
  run_env "$1"
  local live
  live=$(owner)
  [ -z "$live" ] || [ "$live" = "$R" ] || die "$NAME is labelled for $live, not $R"
  if [ -f "$R/client.pid" ] && kill -0 "$(cat "$R/client.pid")" 2> /dev/null; then
    die "the client (pid $(cat "$R/client.pid")) still runs: send it {\"op\":\"quit\"} first"
  fi
  if [ -n "$LOGS" ]; then
    cp -R "$LOGS" "$EV/server-logs"
  elif [ -n "$live" ]; then
    in_box "\"\$HOME/.hyprlayer/server/$VERSION/hyprlayer-server\" logs" > "$EV/server.log" 2>&1 || true
  fi
  cp "$R/client.log" "$EV/" 2> /dev/null || true
  [ -z "$live" ] || docker rm --force "$NAME" > /dev/null
  hypr_rule "$NAME" off
  echo "removed $NAME"
  audit
  rm -rf "$R"
  echo "removed $R; evidence in $EV"
}

cmd=${1:-}
shift || true
case "$cmd" in
  build) build ;;
  start) start "$@" ;;
  attach) attach "$@" ;;
  sh) load "$1"; in_box "$2" ;;
  serve) load "$1"; [ "$MODE" = socket ] || die "an ssh-mode server is started by the next relay"; serve ;;
  rpc) rpc "$@" ;;
  settings) settings "$@" ;;
  stub) stub "$@" ;;
  drive) drive "$@" ;;
  audit) load "$1"; audit ;;
  stop) stop "$@" ;;
  *) sed -n 3p "$0" >&2; exit 2 ;;
esac
