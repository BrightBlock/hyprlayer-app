#!/usr/bin/env bash
# Alternating Tauri and GPUI runs on this Linux host: for n in 1..N, one Tauri run then one GPUI run,
# each started only once the host is idle (1-min load under 1 and no cargo or rustc for 60 s).
# Env: PERF_RUNS (default 7), PERF_FIRST, PERF_SCENARIO (default baseline.json), PERF_OUT.
# Both reports land beside each other: <out>/tauri/<n>, <out>/gpui/<n>.
set -uo pipefail
DIR="$(cd "$(dirname "$0")" && pwd)"
RUNS="${PERF_RUNS:-7}"
FIRST="${PERF_FIRST:-1}"

wait_quiet() {
  local quiet=0 load busy
  while [ "$quiet" -lt 12 ]; do
    load=$(cut -d' ' -f1 /proc/loadavg)
    busy=$(pgrep -x 'cargo|rustc|cargo-nextest' | wc -l)
    if awk "BEGIN{exit !($load < 1.0)}" && [ "$busy" -eq 0 ]; then quiet=$((quiet + 1)); else quiet=0; fi
    sleep 5
  done
}

for n in $(seq "$FIRST" "$RUNS"); do
  for client in tauri gpui; do
    wait_quiet
    echo "[alternate] run $n $client at $(date +%T), load $(cut -d' ' -f1-3 /proc/loadavg)"
    PERF_CLIENT="$client" PERF_FIRST="$n" PERF_RUNS="$n" "$DIR/run-linux.sh" || echo "[alternate] run $n $client failed"
  done
done
