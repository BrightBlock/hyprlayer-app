#!/usr/bin/env bash
# Removes per-checkout cargo target volumes (labelled hyprlayer.per-checkout at creation) older than a week, except $1.
# Best effort: Docker refuses to remove a volume a container still uses, and a live checkout pays one cold build.
set -uo pipefail
keep=${1:?the volume this build uses}
names=$(docker volume ls -q --filter label=hyprlayer.per-checkout) || exit 0
old=$(for v in $names; do [[ $v == "$keep" ]] || docker volume inspect --format '{{.Name}} {{.CreatedAt}}' "$v"; done |
  python3 -c '
import datetime, sys
cutoff = datetime.datetime.now(datetime.timezone.utc) - datetime.timedelta(days=7)
for line in sys.stdin:
    name, created = line.split()
    if datetime.datetime.fromisoformat(created.replace("Z", "+00:00")) < cutoff:
        print(name)')
for v in $old; do docker volume rm "$v" >/dev/null 2>&1 && echo "removed stale target volume $v" >&2; done
exit 0
