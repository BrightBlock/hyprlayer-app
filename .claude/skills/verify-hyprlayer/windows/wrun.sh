# Source with N=<task and dir name> and W=<local scratch dir>. Needs HL_WINDOWS_HOST (scripts/hosts.sh).
: "${N:?}" "${W:?}"; . "$(dirname "${BASH_SOURCE[0]}")/../../../../scripts/hosts.sh"; hl_need HL_WINDOWS_HOST || return 1; WH=$HL_WINDOWS_HOST
H=$(ssh "$WH" 'echo %USERPROFILE%' | tr -d '\r'); [[ $H == ?:\\* ]] || { echo "no USERPROFILE from $WH: '$H'"; return 1; }
B="$H\\$N"; R="$B\\run"
# wrun <cmd.txt lines...>: runs hlwin.exe in the user's session via the task, prints out.txt; fails on ERROR or REFUSED.
wrun() { printf '%s\r\n' "$@" > $W/cmd.txt; scp -q $W/cmd.txt $WH:$N/cmd.txt || return 1
  timeout 20 ssh "$WH" "del /q $B\\done.txt $B\\out.txt 2>nul & schtasks /Run /TN $N" >/dev/null || return 1
  for i in $(seq 1 40); do python3 -c 'import time; time.sleep(1)'; out=$(timeout 10 ssh "$WH" "type $B\\done.txt >nul 2>&1 && type $B\\out.txt" 2>/dev/null) && [ -n "$out" ] && { printf '%s\n' "$out"; ! grep -q '^ERROR' <<< "$out"; return; }; done; echo "no answer"; return 1; }
# ps1 <local script> [args...]: copies it into the run's dir and runs it with -File, never -Command.
ps1() { scp -q "$1" "$WH:$N/$(basename $1)" && ssh "$WH" "powershell -NoProfile -ExecutionPolicy Bypass -File $B\\$(basename $1)" "${@:2}"; }
# bps1 <script in $B> [args...]: runs a script setup already copied, with -File; stdin passes through.
bps1() { ssh "$WH" "powershell -NoProfile -ExecutionPolicy Bypass -File $B\\$1" "${@:2}"; }
# rpc <command> [json args]: one raw RPC to the run's server.
rpc() { local j='{}'; [ -n "$2" ] && j=$2; printf '%s' "$j" | bps1 rpc.ps1 -Cmd "$1"; }
# idle_ok: all six samples at least 2 min without input, with explorer in the foreground; else the user is active.
idle_ok() { local o; o=$(wrun idle) || return 1; printf '%s\n' "$o"
  awk '/^sample / {n++; if ($4 < 120000 || $7 !~ /^explorer/) bad=1} END {exit bad || n != 6}' <<< "$o" || { echo "user active; stopping"; return 1; }; }
