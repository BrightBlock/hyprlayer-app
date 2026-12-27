#!/usr/bin/env bash
# Removes per-checkout cargo target volumes (labelled hyprlayer.per-checkout at creation) older than a day, except $1.
# HYPRLAYER_SWEEP=list only names them, and =off does nothing.
# Best effort: Docker refuses to remove a volume a container still uses, and a live checkout pays one cold build a day.
set -uo pipefail
[[ ${HYPRLAYER_SWEEP-} == off ]] && exit 0
command -v docker >/dev/null || exit 0
names=$(docker volume ls -q --filter label=hyprlayer.per-checkout 2>/dev/null) || exit 0
old=$(for v in $names; do [[ $v == "${1-}" ]] || docker volume inspect --format '{{.Name}} {{.CreatedAt}}' "$v"; done |
  python3 -c '
import datetime, sys
cutoff = datetime.datetime.now(datetime.timezone.utc) - datetime.timedelta(days=1)
for line in sys.stdin:
    name, created = line.split()
    if datetime.datetime.fromisoformat(created.replace("Z", "+00:00")) < cutoff:
        print(name)')
for v in $old; do
  if [[ ${HYPRLAYER_SWEEP-} == list ]]; then echo "would remove target volume $v" >&2; continue; fi
  docker volume rm "$v" >/dev/null 2>&1 && echo "removed stale target volume $v" >&2
done
exit 0
