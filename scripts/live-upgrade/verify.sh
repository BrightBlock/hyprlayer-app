#!/usr/bin/env bash
# Snapshots a test machine at a named point in a scenario and judges it; docs/LIVE-UPGRADE.md orders the steps.
#   verify.sh <mac|win> <step>      step: s1.before s1.after s2.before s2.after s3.after s6.after s5.after
#                                         s4.before s4.after
# Results land in $HL_LIVE_ROOT/results/<platform>/<step>/; report.mjs sums them per scenario.
set -euo pipefail
. "$(dirname "$0")/lib.sh"

platform=${1:?mac or win}
step=${2:?step}
results="$LIVE_RESULTS/$platform"
server_of() { git -C "$LIVE_REPO" show "$1:crates/hyprlayer-server/Cargo.toml" | sed -nE 's/^version = "(.*)"$/\1/p' | head -n1; }
old_server="$(server_of v0.9.3)"
bridge_server="$(server_of "$LIVE_BRIDGE_REF")"
gpui_server="$(server_of "$LIVE_GPUI_REF")"

version= client= server= extra=()
since() { extra+=(--logs-since "$results/$1"); }
case $step in
  s1.before) version=$LIVE_V093 client=tauri server=$old_server ;;
  s1.after) version=$LIVE_V094 client=tauri server=$bridge_server; since s1.before
    extra+=(--server-since "$results/s1.before" --server-relation new --swap-from "$old_server") ;;
  s2.before) version=$LIVE_V094 client=tauri server=$bridge_server ;;
  s2.after) version=$LIVE_RC1 client=gpui server=$gpui_server; since s2.before
    extra+=(--channel rc --server-since "$results/s2.before" --server-relation same) ;;
  s3.after) version=$LIVE_RC2 client=gpui server=$gpui_server; since s2.after
    extra+=(--channel rc --server-since "$results/s2.after" --server-relation same) ;;
  s6.after) version=$LIVE_RC2 client=gpui server=$gpui_server; since s3.after
    extra+=(--channel stable --server-since "$results/s3.after" --server-relation same) ;;
  s5.after) version=$LIVE_V094 client=tauri server=$bridge_server; since s6.after ;;
  s4.before) version=$LIVE_V094 client=tauri server=$bridge_server ;;
  s4.after) version=$LIVE_STABLE client=gpui server=$gpui_server; since s4.before
    extra+=(--server-since "$results/s4.before" --server-relation same) ;;
  *) die "unknown step $step" ;;
esac

out="$results/$step"
rm -rf "$out"
"$LIVE_DIR/$platform.sh" collect "$out"
node "$LIVE_DIR/check.mjs" "$out" --expected "$LIVE_ROOT/seed/$platform/expected.json" \
  --version "$version" --client "$client" --server "$server" "${extra[@]}" | tee "$out/check.txt"
