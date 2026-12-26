# ADR 0010: Installed skills live in app-owned stores reached by per-skill links

**Status:** proposed · 2026-10-05 · amended 2026-11-11 (the server's embedded orchestration plugin is per-launch, not an installed skill) · amended 2026-11-22 (copy-fallback links carry an ownership marker) · amended 2026-12-22 (committed links checked out as text files are repaired in place; Restore and updates leave them to that repair) · amended 2026-12-23 (every write beside a link is recorded, atomically and only in the git dir or the global store, and only recorded swaps are swept; Remove ends with the repair; per-case hints; any flagged index spelling keeps a link path) · amended 2026-12-24 (one manifest per repair; a live server's records are locked; entries behind a linked folder don't hold back the real one) · amended 2026-12-25 (a record the sweep can't open or lock is left alone; a skill that doesn't load through a junction is reported) · amended 2026-12-26 (a store or copy git checked out with CRLF line endings still matches its lock)

## Decision

The server installs a skill from a source (a GitHub link now, skills.sh later) into a
store the app owns, then links it into the folders the harnesses read. The CLI never
manages these stores.

| | Real copy | Links | Lock |
|---|---|---|---|
| Global | `<config>/skills/<f>/` | `<claude_config_dir>/skills/<f>` and `<home>/.agents/skills/<f>`, absolute | `<config>/skills.lock` (has `installedAt`) |
| Project | `<checkout>/.agents/hyprlayer/skills/<f>/` | `.claude/skills/<f>` → `../../.agents/hyprlayer/skills/<f>`, `.agents/skills/<f>` → `../hyprlayer/skills/<f>`, relative | `<checkout>/.agents/hyprlayer/skills.lock` (no `installedAt`) |

`<config>` is the directory of the CLI's `config.json`, derived as `AgentService::store_root`
does, so there is no new path field. Project scope is the project checkout the Workshop
scope picker names, never a workstream worktree (only the text-file repair below runs there); workstreams see the skill once it is
committed and merged. An install only changes the working tree and stages nothing.

**Folder name is the key.** `<f>` is the preview's `name` at first install. It is the lock
key and the remove/update key, and an update never changes it.

**Ownership.** A link path is owned in exactly three cases: it is a link whose target
`agents::link_targets_store` places under that scope's store; it is a real directory
(the copy fallback) whose folder name has a lock entry and whose content hash equals the
lock's (whatever line endings git checked it out with, see Trust and portability), or that
holds a `.hyprlayer-copy` marker equal to the content hash of the rest of it; or it is a small regular file whose trimmed content resolves to that skill's store
dir (a Windows checkout of a committed symlink). `installed` on a row, the collision test and `remove_skill` share this one
predicate. Listing and reading follow an owned text file to that store dir, and only when the dir
canonicalizes inside the store; they never repair it. Nothing else is ever deleted.

**The CLI boundary.** `<config>/skills/` and `.agents/hyprlayer/skills/` are app-owned. They
are never under `hyprlayer/agents/`: the CLI treats any link into `agents/` as its own
(`link_targets_store`, CLI `src/agents.rs:1326-1340`, and its farm reconciliation). A future
CLI must not widen either over these stores. The sibling store is not a `config.json`
write, so ADR-0002 needs no exception.

**Windows.** Global: `symlink_dir`, then a junction on OS error 1314, then a copy. Project:
`symlink_dir`, then a copy (a junction is absolute and useless checked in). The app builds
a copy in a tmp dir beside the link, writes its marker, and renames it into place, so a crash before the lock write still leaves a copy the app recognises. That tmp dir, like an
update's refreshed copy and every link it sets aside, is a swap recorded before it is written (see
below). A copy whose content differs from
the lock's is stale: remove takes it, restore replaces it, and an update refreshes it. A folder without
the marker is recognised only through the lock and hash.

**Locking.** Every install, remove, update and restore holds a per-scope async mutex for
its whole duration, keyed by the canonical path of `<config>/skills` or
`<checkout>/.agents/hyprlayer`. Previews and listing never take it.

**No new event.** A new `RuntimeEvent` kind disconnects desktops older than v0.8.6
(`client.rs:401-409`). Preview then install is the progress shape: preview stages the
network work under `<app_data_dir>/skill-staging/<token>/`, install commits from staging
and returns a step report. Tokens are single-use: install claims one by renaming its
directory and deletes it on every exit, so a failed install needs a fresh preview. Staging
older than an hour is swept at every preview.

**Not a store.** The `<app_data_dir>/agent-control/plugin/<version>/` dir is server-owned,
versioned and passed per launch; it is not a store, has no lock entry, and never links into
`~/.claude`.

## Updates and restore

A branch ref floats: `ls-remote` gives its tip and `update_available` is `tip != commit`. A
tag or SHA ref is pinned and never reports an update; only installing a different ref moves
it. An unreachable repo reports no `latest`. An update preview fetches the ref's tip, keeps
the installed folder name whatever the frontmatter says now, and carries a file-level change
summary. Its `preview.json` records `replaces: <scope>`, and installing that token takes the
replace branch: the store swaps in place, copy-fallback links are refreshed from the new
store (old kept until the end, undone in reverse on failure), missing links return, and the
lock's `commit`, `hash` and `installedAt` move. The lock's targets are authoritative.

Restore repairs from the lock. It refetches at the locked commit any store that is missing
or whose content hash differs from the lock's (an update cut off before its lock write). A
fetch that matches the lock's hash is moved in, with the stale store set aside until the move
lands; any other fetch returns for approval through the same replace branch. Missing,
dangling and text-file links are re-created (symlink, then copy); a foreign
entry at a link path is never touched. A link path the checkout's index tracks is left to the
repair below while it is absent or a text file, by Restore and by an update alike, and both run
the repair when they finish; where Windows refuses the symlink that skill is reported skipped,
never copied. An update's link step says `done` only for a link that is there when it returns: one it
left (a tracked link the person deleted or changed, someone else's entry) is `skipped` with why, and
one the repair failed to link is `failed` with the error. Entries with an unknown `source` are
skipped everywhere. `skillfish.json` is read-only: candidates come from the checkout's and
the home's file, and nothing ever writes it.

## Text-file links in a checkout

With `core.symlinks=false` (Git for Windows' default) git checks out a committed link as a
text file holding its target, and claude and codex skip it. The server repairs such a link,
under the project scope's mutex, when it creates a workstream worktree, restores one from the
archive, launches an agent (native, PTY or the legacy `agent_open`) in one, and at the end of a
project-scope install, update, remove or Restore, which runs it however the operation ends, a
failure included. A launch never waits for the mutex: while another skill operation holds it, the
launch skips the repair and logs that it did, and that operation's own repair covers it.

It repairs only a stub git itself wrote for an untouched committed link: an index entry under
`.claude/skills/` or `.agents/skills/` of mode `120000`, with neither skip-worktree nor
assume-unchanged set, whose blob is byte for byte the target the app writes
(`../../.agents/hyprlayer/skills/<f>` or `../hyprlayer/skills/<f>`), whose worktree file holds
exactly the blob's bytes, and where no symlink stands on any path component between the
checkout and the link or its store dir (checked per component, so a case-only spelling on a
case-insensitive volume still matches). A deleted link (its whole link dir included), a link the user replaced or edited, an
entry the user flagged, or a blob with any other bytes is left alone, and a project-scope Restore
reports that skill as skipped with a hint for its case: `git checkout -- <path>` for a deleted or
changed link, `git update-index --no-skip-worktree` (or `--no-assume-unchanged`) then that checkout
for a flagged entry, and for a blob that isn't the app's exact target (a trailing newline), that the
link must be committed again, since a checkout writes the same bytes back. Spellings of a link path that
differ only in case are one path where the volume ignores case (`.GIT` finds the checkout's `.git`),
whether or not the file or its folder is still there; on a case-sensitive volume they are separate
files, judged separately. Repair leaves a file when any index spelling of it is flagged, tracked as
a file, or holds other bytes. An entry under a folder that is itself a symlink or junction names no
file in the checkout, so it never holds back the file in the real folder, and its hint says the
folder isn't a plain one instead of naming a checkout, which would replace the person's link.
Restore and an update also leave a flagged entry, a tracked file or a deleted link that a
`.claude/skills` or `.agents/skills` link leads to elsewhere in the checkout (`shared/skills/<f>`), a deleted `skills` folder there included.
Where several entries hold a skill back, Restore gives each one's reason. A launch reads the index only when a
link dir holds a file with the exact text of a link the app writes and the target's folder name
resolves to that file. The index is read fresh each time. An index git2 can't read (a split or sparse index) leaves every link as it is, with a
warning in the log naming the extension.

Every write beside a link path is a recorded swap: the repair's, an update's copy refresh and the
links it sets aside, and Windows' copy fallback. A swap's record (`<id>`, holding the link's side,
folder and kind) is written whole to `<id>.part`, synced and renamed in before anything lands beside
the link. Text-file repair publishes one `<id>.links` manifest whose links share the manifest's swap ID
through the same write, sync and rename sequence, retrying publication if a concurrent sweep clears
the `.part` before its lock lands. The manifest precedes every swap in the batch,
and the sweep retains it while any of its temporary links or set-aside stubs remain. The server
holds a file lock on each record until its swap settles, and a sweep skips a record another process
has locked or that it can't open, so two servers never drop each other's; the OS releases the lock when
the server dies. Where a record opens for writing but the filesystem has no file locks, the sweep goes ahead; a record
that opens only for reading and won't lock (another OS user's on NFS) stays, since it may be live. A dead record
kept that way is swept once a server that can open it runs, its owner's for one. A project's records live only in its git dir (`<gitdir>/hyprlayer-links/`), never in the
working tree; a project git2 can't open (or that isn't a git checkout) keeps none and is never
swept, and the global scope's live in `<store>/.hyprlayer-swaps/`. A journal that isn't a plain
directory is neither read nor written. A record is dropped only once nothing it names is left; one
that doesn't parse is recovered by its
id, the only part of the `.<f>.tmp-<id>`/`.<f>.old-<id>` names it needs. A partially written manifest has no associated leftovers. The sweep removes the
partial file and leaves unrelated files alone. The repair records its swap there,
makes a symlink holding that target at `.<f>.tmp-<id>` beside the stub, reads the stub's bytes
again, and renames the symlink over it (on Windows the stub is first set aside at
`.<f>.old-<id>` and renamed back if the move fails). An edit landing in the microseconds between
that read and the rename is still replaced. Each repair, install, update, remove and Restore
first sweeps the recorded swaps: a set-aside stub goes back while its swap's tmp link is still
there and its link path is empty, and is dropped otherwise; a copy swap's tmp and set-aside entries
are removed. A put-back or removal that fails (a file another process holds on Windows) keeps the
swap's tmp link and record, and the next sweep tries again. Only recorded paths are touched, so a
file of the person's with a lookalike name is never taken for a leftover. A failing stub is
logged, a project-scope Restore reports its skill as failed with the error, and the rest are
still linked. Where the git dir can't be written, the stub stays. An update whose journal can't be written still
runs, unrecorded: a crash then leaves its leftovers beside the link, and nothing removes them.
Where `.claude/skills` and `.agents/skills` are one directory, the link is made in the one whose
whole path is plain (the path a committed link is tracked at), else in a real folder behind a link,
else in a symlink, and an update reports both targets by what the repair
did there. Windows resolves a relative link against the path it was opened by, so where `.claude\skills` is a junction
to `.agents\skills` the link there doesn't load through `.claude`: the skill is `Broken` and Restore reports it
skipped, asking for a symlink or a plain folder in the junction's place, since a target that loads both ways
wouldn't be the committed one. Git compares a symlink's target with the blob, so `git status` shows no change. The
repair runs no git and never writes the index, so it can't leave an `index.lock`, stage an
edit, or wait on a hook; plumbing such as `git diff-index --quiet HEAD` reports the links as
modified until a porcelain command (`git status`, `git diff`) refreshes their stat data. No
index bit is set, and merges, checkouts and sparse checkouts work as on any checkout. It never
makes a junction or a copy. Where Windows refuses the symlink (OS error 1314: no Developer Mode,
no elevation) the stub stays a text file, the server logs a warning, and a project-scope Restore
reports that skill as skipped with how to turn on Developer Mode. Undo: delete the symlink and
`git checkout --` the path; the next repair point links it again. A crash in an update's copy refresh at a tracked link path leaves it empty (its record only
drops the leftovers): `git checkout -- <path>` brings it back.

## Lockfile

```json
{ "skills": { "<f>": { "commit", "hash", "installedAt", "path", "ref", "repo", "source", "targets" } }, "version": 1 }
```

Keys are sorted; `installedAt` is global-only. `repo` is `owner/repo`, never a URL. `source`
is `github` or `skills.sh`; an unknown value is listed but never updated or restored, and an
unknown target is dropped. Writes are atomic under the scope lock, and an empty lock
deletes the file. A `version` above 1 is refused.

## Trust and portability

The preview lists every file and flags scripts, executables and `Bash` pre-approval. Only
regular files (`100644`/`100755`) are fetched, hashed and installed; symlinks and
submodules are never copied. The content hash is
`sha256(for each file in byte order of its "/"-joined path: path ‖ 0x00 ‖ u64 BE length ‖ bytes)`.
The mode bit is excluded so a Windows checkout and the lock agree. Every git run disables
prompts and user hooks, and sets `core.autocrlf=false`, `core.eol=lf` and no LFS smudge, so
bytes land exactly as committed on every host.

A person's own git may still check a committed store out with CRLF (`core.autocrlf=true`, Git for
Windows' default). A store or a link's copy whose bytes don't hash to the lock's is hashed once more
with the index's bytes for each file that git reports unchanged and that is its blob with only the
line endings turned to CRLF. The lock's hash is always over the bytes as fetched. So an edit, a
binary, or a conversion git didn't make still differs, and Restore leaves a matching store alone. A
copy made from such a store matches while its marker holds and it equals the store.

Caps: 500 files, checked on trees before any
blob moves, and 20 MiB, checked after the batched checkout.

## Test knobs

`HYPRLAYER_SKILLS_GIT_BASE` and `HYPRLAYER_SKILLS_API_URL` (the skills.sh base) are
injected-env overrides beside `CLAUDE_CONFIG_DIR`. They are read only through
`RuntimeEnvironment::var`, never the env overlay, and each warns once when set. The git base
accepts only `https://` and `file://`; the API base accepts `https://` or loopback `http://`.
Anything else is ignored. An overridden git base is returned as the preview's `fetchedFrom`.

skills.sh search is the unauthenticated `GET /api/search`; `/api/v1` needs a Vercel OIDC token
and is not used. A pick installs from its `owner/repo` through the same git path, so the git
base knob also redirects it.
