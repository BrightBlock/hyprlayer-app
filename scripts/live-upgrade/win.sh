#!/usr/bin/env bash
# Drives the Windows test machine. Verbs marked * change what is on screen: announce each first.
#   win.sh clean                 remove the app and its data
#  *win.sh install <variant> [0] run the setup as the first install (passive: progress, no prompts); 0 doesn't wait
#  *win.sh launch                start the app in the desktop session, pointed at staging
#  *win.sh quit                  close the app (its server stays, as when a user closes the window)
#   win.sh stop-server           stop the server, before editing the profile
#   win.sh shot <png>            screenshot
#   win.sh list                  the app window's elements
#  *win.sh click <name regex>    click an element
#  *win.sh clickat <x> <y>       click screen pixels
#  *win.sh type <text>           type text and Enter into what has focus
#   win.sh agent-build           build the slow claude stand-in on the machine, clearing its log
#   win.sh agents                app, server and stand-in processes, and its turns
#   win.sh collect <dir>         snapshot the install, profile, processes and logs
set -euo pipefail
. "$(dirname "$0")/lib.sh"

DIR='C:\hl-live'
prepare() {
  win_ssh 'cmd /c "if not exist C:\hl-live mkdir C:\hl-live"' >/dev/null
  win_scp "$LIVE_DIR/win/ui.ps1" hl-live-win:C:/hl-live/ui.ps1
}
task() { win_ps "$LIVE_DIR/win/task.ps1" "Kind=$1" "Exe=$2" "Arguments=${3:-}" "Wait=${4:-0}"; }
# ui <verb> <result file name> [a] [b]: runs ui.ps1 in the desktop session without a console window.
ui() {
  local verb=$1 file=$2 a=${3:-} b=${4:-}
  prepare
  win_ssh "cmd /c \"del /q C:\\hl-live\\$file C:\\hl-live\\$file.error 2>nul & ver>nul\""
  task ui conhost.exe "--headless powershell.exe -NoProfile -ExecutionPolicy Bypass -File $DIR\\ui.ps1 $verb $DIR\\$file \"$a\" \"$b\"" 1 >/dev/null
  if win_ssh "cmd /c \"if exist C:\\hl-live\\$file.error (exit 0) else (exit 1)\""; then
    die "$(win_ssh "cmd /c type C:\\hl-live\\$file.error")"
  fi
}

case ${1:-} in
  clean) win_ps "$LIVE_DIR/win/clean.ps1" ;;
  install)
    setup=("$LIVE_ARTIFACTS/win/${2:?variant}"/*-setup.exe)
    [[ -f ${setup[0]} ]] || die "no setup for $2"
    prepare
    win_scp "${setup[0]}" hl-live-win:C:/hl-live/
    task install "$DIR\\$(basename "${setup[0]}")" /P "${3:-1}"
    ;;
  launch)
    win_ps /dev/stdin "Base=$LIVE_BASE/" "Scratch=${HL_LIVE_CONFIG_DIR:-}" <<'EOF'
[Environment]::SetEnvironmentVariable('HYPRLAYER_UPDATE_BASE', $Base, 'User')
$now = [Environment]::GetEnvironmentVariable('CLAUDE_CONFIG_DIR', 'User')
if ($Scratch) { [Environment]::SetEnvironmentVariable('CLAUDE_CONFIG_DIR', 'C:\hl-live\claude-config', 'User') }
elseif ($now -like 'C:\hl-live\*') { [Environment]::SetEnvironmentVariable('CLAUDE_CONFIG_DIR', $null, 'User') }
EOF
    # Through the shell and its Start menu shortcut, as a person opens it.
    task launch explorer.exe "\"$(win_ssh 'cmd /c echo %APPDATA%' | tr -d '\r"')\\Microsoft\\Windows\\Start Menu\\Programs\\Hyprlayer.lnk\""
    ;;
  quit) ui close ui.txt ;;
  stop-server)
    win_ps /dev/stdin <<'EOF'
$ids = @(Get-CimInstance Win32_Process | Where-Object { $_.ExecutablePath -like "$env:LOCALAPPDATA\Hyprlayer\hyprlayer-server*" } | ForEach-Object { $_.ProcessId })
if ($ids) { Stop-Process -Id $ids -Force; Wait-Process -Id $ids -Timeout 20 -ErrorAction SilentlyContinue }
"stopped $($ids -join ' ')"
EOF
    ;;
  shot)
    ui shot shot.png
    mkdir -p "$(dirname "${2:?png}")"
    win_scp hl-live-win:C:/hl-live/shot.png "$2"
    echo "$2"
    ;;
  list) ui list ui.txt && win_ssh 'cmd /c type C:\hl-live\ui.txt' ;;
  click) ui click ui.txt "${2:?name regex}" && win_ssh 'cmd /c type C:\hl-live\ui.txt' ;;
  clickat) ui clickat ui.txt "${2:?x}" "${3:?y}" && win_ssh 'cmd /c type C:\hl-live\ui.txt' ;;
  type) ui type ui.txt "${2:?text}" && win_ssh 'cmd /c type C:\hl-live\ui.txt' ;;
  agent-build)
    prepare
    win_scp "$LIVE_DIR/win/fake-claude.cs" hl-live-win:C:/hl-live/fake-claude.cs
    win_ssh 'cmd /c "del /q C:\hl-live\fake-claude.log C:\hl-live\fake-claude-*.history 2>nul & C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe /nologo /r:System.Web.Extensions.dll /out:C:\hl-live\fake-claude.exe C:\hl-live\fake-claude.cs"'
    ;;
  agents) win_ps "$LIVE_DIR/win/agent-status.ps1" ;;
  collect)
    out=${2:?dir}
    win_ps "$LIVE_DIR/win/collect.ps1"
    mkdir -p "$out"
    win_scp hl-live-win:C:/hl-live/snapshot.zip "$out/snapshot.zip"
    unzip -o -q "$out/snapshot.zip" -d "$out" 2>/dev/null || [[ $? == 1 ]]
    rm "$out/snapshot.zip"
    ;;
  *) sed -n '2,16p' "$0" >&2; exit 2 ;;
esac
