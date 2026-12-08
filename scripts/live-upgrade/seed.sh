#!/usr/bin/env bash
# Gives the installed (never yet launched) app the profile of someone who has been using it.
#   seed.sh <mac|win> profile    projects, workstreams, sessions, settings, hosts and account
#   seed.sh <mac|win> lead       adds the Lead's harness choices; run on 0.9.4, app and server stopped
set -euo pipefail
. "$(dirname "$0")/lib.sh"

platform=${1:?mac or win}
mode=${2:?profile or lead}
local_dir="$LIVE_ROOT/seed/$platform"
mkdir -p "$local_dir"

if [[ $platform == mac ]]; then
  home="$(mac_ssh 'echo $HOME')/$LIVE_MAC_HOME"
  repo="$home/hl-seed/repo"
  worktree="$home/hl-seed/seed-branch"
  separator=/
  remote_config="$LIVE_MAC_HOME/Library/Application Support/ai.brightblock.hyprlayer"
  pull() { mac_scp "hl-live-mac:$remote_config/$1" "$local_dir/"; }
  push() { mac_scp "$local_dir/$1" "hl-live-mac:$remote_config/$1"; }
else
  repo='C:\hl-live\seed\repo'
  worktree='C:\hl-live\seed\seed-branch'
  separator='\'
  remote_config="$(win_ssh 'cmd /c echo %APPDATA%' | tr -d '\r"' | tr '\\' /)/ai.brightblock.hyprlayer"
  pull() { win_scp "hl-live-win:$remote_config/$1" "$local_dir/"; }
  push() { win_scp "$local_dir/$1" "hl-live-win:$remote_config/$1"; }
fi

if [[ $mode == lead ]]; then
  pull settings.json
  node "$LIVE_DIR/seed.mjs" lead "$local_dir" "$repo"
  push settings.json
  say "added the Lead choices"
  exit
fi

rm -rf "${local_dir:?}"/*
node "$LIVE_DIR/seed.mjs" files "$local_dir"
if [[ $platform == mac ]]; then
  # A person with the app also has the CLI configured; without this the app opens onboarding.
  cli="$LIVE_MAC_HOME/Library/Application Support/hyprlayer"
  mac_ssh "mkdir -p \"$cli\" \"$remote_config\" $LIVE_MAC_HOME/hl-seed $LIVE_MAC_HOME/thoughts"
  mac_scp "$LIVE_DIR/seed-cli-config.json" "hl-live-mac:$cli/config.json"
  push runtime-migrations.json
  mac_ssh "cd $LIVE_MAC_HOME/hl-seed && rm -rf repo seed-branch && git init -q -b main repo && cd repo &&
    echo seed > README.md && git add README.md &&
    git -c user.name=seed -c user.email=seed@example.invalid commit -qm seed && git worktree add -q -b seed-branch ../seed-branch"
  mac_ssh "zsh -lc 'bash $LIVE_MAC_WORK/harness/driver.sh init-profile'"
else
  win_ps /dev/stdin <<'EOF'
New-Item -ItemType Directory -Force "$env:APPDATA\ai.brightblock.hyprlayer", C:\hl-live\seed | Out-Null
Remove-Item C:\hl-live\seed\repo, C:\hl-live\seed\seed-branch -Recurse -Force -ErrorAction SilentlyContinue
$ErrorActionPreference = 'Continue'
git init -q -b main C:\hl-live\seed\repo
Set-Content C:\hl-live\seed\repo\README.md seed
git -C C:\hl-live\seed\repo add README.md
git -C C:\hl-live\seed\repo -c user.name=seed -c user.email=seed@example.invalid commit -qm seed
git -C C:\hl-live\seed\repo worktree add -q -b seed-branch C:\hl-live\seed\seed-branch
EOF
  push runtime-migrations.json
  win_ps "$LIVE_DIR/win/init-profile.ps1"
fi
for file in hyprlayer.db settings.json; do pull "$file"; done
for suffix in -wal -shm; do pull "hyprlayer.db$suffix" 2>/dev/null || true; done
node "$LIVE_DIR/seed.mjs" profile "$local_dir" "$repo" "$worktree" "$separator"
if [[ $platform == mac ]]; then
  mac_ssh "rm -f \"$remote_config/hyprlayer.db-wal\" \"$remote_config/hyprlayer.db-shm\""
else
  win_ps /dev/stdin <<'EOF'
Remove-Item "$env:APPDATA\ai.brightblock.hyprlayer\hyprlayer.db-wal", "$env:APPDATA\ai.brightblock.hyprlayer\hyprlayer.db-shm" -ErrorAction SilentlyContinue
EOF
fi
for file in hyprlayer.db settings.json hosts.json account.json; do push "$file"; done
say "seeded $platform; expectations in $local_dir/expected.json"
