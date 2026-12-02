# On the test host: removes everything under argv[1] that isn't in the NUL-separated list on stdin, except what the
# host builds there: the top-level target, src-tauri/binaries and .git, and node_modules beside a synced file.
import os
import sys

root = os.path.realpath(sys.argv[1])
keep = {p for p in sys.stdin.buffer.read().decode().split("\0") if p}
# An empty list means the file listing failed, not an empty tree.
if not keep:
    sys.exit("prune: no synced files listed; refusing to prune")
synced_dirs = {os.path.dirname(p) for p in keep} | {""}
built = {"target", "src-tauri/binaries", ".git"} | {os.path.join(d, "node_modules") for d in synced_dirs}
freed, dirs_seen = 0, []
for top, dirs, files in os.walk(root):
    rel = os.path.relpath(top, root)
    rel = "" if rel == "." else rel
    links = [d for d in dirs if os.path.islink(os.path.join(top, d))]
    dirs[:] = [d for d in dirs if d not in links and os.path.join(rel, d) not in built]
    dirs_seen += [os.path.join(top, d) for d in dirs]
    for name in files + links:
        if os.path.join(rel, name) not in keep:
            path = os.path.join(top, name)
            freed += os.lstat(path).st_size
            os.unlink(path)
for path in reversed(dirs_seen):
    try:
        os.rmdir(path)
    except OSError:
        pass
print(f"pruned {freed} bytes", file=sys.stderr)
