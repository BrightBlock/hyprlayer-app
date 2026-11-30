# Source with N=<task and dir name> and W=<local scratch dir>. Needs the `nexus-win` ssh alias.
: "${N:?}" "${W:?}"; B="C:\\Users\\jon\\$N"; R="$B\\run"
# wrun <cmd.txt lines...>: runs hlwin.exe in the user's session via the task, prints out.txt; fails on ERROR or REFUSED.
wrun() { printf '%s\r\n' "$@" > $W/cmd.txt; scp -q $W/cmd.txt nexus-win:$N/cmd.txt || return 1
  timeout 20 ssh nexus-win "del /q $B\\done.txt $B\\out.txt 2>nul & schtasks /Run /TN $N" >/dev/null || return 1
  for i in $(seq 1 40); do python3 -c 'import time; time.sleep(1)'; out=$(timeout 10 ssh nexus-win "type $B\\done.txt >nul 2>&1 && type $B\\out.txt" 2>/dev/null) && [ -n "$out" ] && { printf '%s\n' "$out"; ! grep -q '^ERROR' <<< "$out"; return; }; done; echo "no answer"; return 1; }
# ps1 <local script> [args...]: copies it into the run's dir and runs it with -File, never -Command.
ps1() { scp -q "$1" "nexus-win:$N/$(basename $1)" && ssh nexus-win "powershell -NoProfile -ExecutionPolicy Bypass -File $B\\$(basename $1)" "${@:2}"; }
# idle_ok: every sample at least 2 min without input, with explorer in the foreground; else the user is active.
idle_ok() { local o; o=$(wrun idle) || return 1; printf '%s\n' "$o"
  awk '/idle_ms/ {n++; if ($2 < 120000 || $5 !~ /^explorer/) bad=1} END {exit bad || !n}' <<< "$o" || { echo "user active; stopping"; return 1; }; }
