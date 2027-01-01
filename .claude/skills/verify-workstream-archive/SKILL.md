---
name: verify-workstream-archive
description: Model-check that archiving a workstream lets go of everything the app holds open in the worktree before it moves it, that the move survives a transient outside holder, and that no delete in a worktree reaches files behind a link, with klaw. Use before merging any change to WorkstreamService's archive_inner, archive_auto or stop_for_archive, archive_on_merge.rs's workstream_busy_for_sessions or check_checkout_local, worktree/manager.rs's move_worktree, clean_ignored, prune_listed, hold_root, take_out_links, ensure_git_removes or remove, hook.rs's remove_claude_layout, index/watcher.rs's WatchHandle, terminal/mod.rs's PtySession kill or released, process/job.rs, process/mod.rs's SupervisedChild::wait, the terminal or script registries' teardown, or anything new that opens files or runs processes inside a worktree. Also use whenever an archive fails with "Permission denied" (usually on Windows).
---

# Verify workstream archive

Windows refuses to rename a directory while any handle inside it is open, and
`git worktree move` is a rename. `ArchiveMove` (`crates/hyprlayer-verify/src/models/workstream_archive/archive_move.rs`)
models one archive: every app
holder of the worktree goes `held → releasing → free`, an outside holder (Defender,
the search indexer) may open the tree for a while, and the move retries with backoff.
The config `v0_9_0` (`Design::AsksWithoutWaiting`) is the code as shipped in v0.9.0, which asked holders to
let go without waiting. `fixed` (`Design::WaitsUntilReleased`) is the code now.
`fixed_refused` is the code now when the move does fail: an outside holder outlasts every retry, or git
fails for a reason that isn't retried. It leaves out `NeverRolledBack`, which can't hold there, and is what
puts `RollbackRearms` to the test on the current design. `fixed_unwatchable` is the same, where the watch can't
be opened again either.

Git on Windows takes a junction for a folder, so a delete git runs can empty the folder
behind it. `LinkDeletes` (`link_deletes.rs` beside it) models the two routes that delete inside a worktree: archive's
prune of ignored files, and the removal of a whole worktree (a create rolled back, claude's
own worktree). A link stands outside every ignored folder or inside one, git's delete follows
any set of them (its version decides), another process may swap a folder for a link during a
prune, a link may refuse to go, git may refuse a locked worktree, and the server may die and
try again.
The config `git_deletes` (`Design::GitDeletesEverything`) is the code as shipped through server 0.10.4,
`app_deletes` (`Design::AppDeletes`) is the code now, `unheld`
(`Design::AppDeletesWithoutHolding`) is the code now
without the open handle on each folder, and `unchecked`
(`Design::AppDeletesWithoutAskingGit`) is the code now without
asking first whether git would refuse the worktree.

`AutoRecheck` (`auto_recheck.rs` beside it) models automatic archive-on-merge in `archive_inner`:
after the archive script finishes and while holding `workstream_locks.lock_pair`, it acquires
every session's `op_lock` via `try_lock_owned`, rechecks busy state and clean-and-merged checkout,
holds `op_lock` through `end_quietly_and_await_exit`, then releases `op_lock` while keeping
`workstream_locks` through `git worktree move` and `db.archive_workstream`. `auto_recheck`
(`Design::RechecksWithTryLock`) is the code now; `auto_no_recheck` skips the post-script recheck
(failing `NoWorkCutOff` and `NoDirtyArchive`), `auto_blocking_lock` blocks on `op_lock` under
`workstream_locks` (failing `NoDeadlock` against a sender holding `op_lock` and waiting in
`hold_unarchived`), `auto_no_op_lock` rechecks without holding `op_lock` through harness shutdown
(failing `NoWorkCutOff`), and `auto_loses_intent` clears the pending row before the archive runs
(failing `IntentSurvives` on shutdown mid-script).

## The rules

| Rule | In one sentence | The harm when it breaks |
|---|---|---|
| `NoAppHolderAtMove` | A move is never refused because of something the app itself still holds open. | "was not archived: … Permission denied", after the agents were already stopped. |
| `NeverRolledBack` | With the app's holders gone and outside holders transient, the archive succeeds. | The same error from an indexer or virus scanner touching the tree. |
| `RollbackRearms` | A rolled-back archive leaves the workstream watched again. | The workstream stays active but stops showing file changes. `fixed_unwatchable` fails it (see below). |
| `OutsideFilesStay` | No delete reaches a file outside the worktree. | An archive or a failed create deletes files from the thoughts repo or a shared folder. |
| `GitMeetsNoLink` | Git never deletes in a worktree that still holds a link. | The same, on Git for Windows before 2.54; on later ones the folder stays behind. |
| `PruneKeepsLinks` | A link outside every ignored folder is still there after a prune. | A restored workstream has lost its links. |
| `RefusedKeepsLinks` | A worktree git refuses to remove keeps its links. | A locked worktree, claude's own among them, stays behind without its links. |
| `NoWorkCutOff` | Automatic archive never stops a harness while a session has active work. | A message sent while the archive script runs is lost when the harness is killed. |
| `NoDirtyArchive` | Automatic archive never archives a worktree that became dirty or unmerged before teardown starts. | Local edits made during the archive script are archived away automatically. |
| `NoDeadlock` | Automatic archive and a session send never deadlock on `workstream_locks` vs `op_lock`. | The server hangs when a send races an automatic archive. |
| `IntentSurvives` | A deferred or shutdown-interrupted auto-archive keeps its persisted pending row. | A restart or busy deferral drops the merge archive permanently. |
| `TypeOK` | The variables stay in their domains. | None, it only guards the model. |

## Run it

```sh
.claude/skills/verify-workstream-archive/check.sh
```

It builds `crates/hyprlayer-verify` and checks the area `workstream-archive` with klaw, a
model checker in Rust, on this machine; it needs only cargo. It prints `PASS` or
`FAIL` per rule and the distinct states of each config, compares the lines with
`expected.txt`, and exits non-zero when they differ. Once built it
takes about 0.01 s on 4 threads. Distinct states: `fixed` 179, `v0_9_0` 3,153, `fixed_refused` 229, `app_deletes` 12,164,
`git_deletes` 2,496, `unchecked` 12,296, `unheld` 20,820, `auto_recheck` 85.
`HYPRLAYER_VERIFY_THREADS` sets the threads (default: half of the machine's).

The shortest path to each broken rule goes to `target/verify/workstream-archive/<config>.<Rule>.txt`
(`--out DIR` puts it elsewhere), in plain words with the full state under each step.
A break `expected.txt` doesn't list is printed too. `--only TEXT` checks only the
configs whose name contains TEXT and compares nothing; `--configs` prints each
config's constants and rules. For a new action, add its words to `say` in the model.

**Open: a watch that can't be reopened stays off.** `fixed_unwatchable` fails `RollbackRearms`: when
`open_worktree_watch` fails after a rolled-back move, `archive_inner` only logs "stays off"
(workstreams.rs:2486). The disarm left the workstream's key in `worktree_watch` with no handle, and `watch`
skips a key it already has (workstreams.rs:774), so nothing opens it until a client stops watching that
workstream and then watches it again.

`v0_9_0` must keep failing `NoAppHolderAtMove` and `NeverRolledBack`, `git_deletes` its three
link rules, `unheld` `OutsideFilesStay`, and `unchecked` `RefusedKeepsLinks`: they prove the
rules still catch the bugs.

## Holders

`APP_HOLDERS` in `archive_move.rs` lists everything the app keeps open in a worktree. A new
one goes in it (and in `Holder`) and in this table, with how archive confirms it is gone.

| Holder | Released by | Confirmed by |
|---|---|---|
| `watch` | `WatchHandle::release`, index/watcher.rs:34 | `configure` after the unwatches; notify's Windows thread answers it only after closing their handles (watcher.rs:44) |
| `terminal` | `TerminalRegistry::remove_for_workstream` (runtime/terminal_registry.rs:111) → `PtySession::kill_all` (terminal/mod.rs:832) ends the terminal's job | `PtySession::released` (terminal/mod.rs:908): the job has no processes; awaited in `stop_for_archive` (workstreams.rs:2630) |
| `script` | `ScriptRegistry::clear_workstream` (runtime/script_registry.rs:153), a `PtySession` | as `terminal` |
| `archive_script` | what the Archive script left running: `Run::drive` ends its job once the script exits (`ends_with_child`, runtime/scripts.rs) | `end_tree` (process/mod.rs): the job has no processes, before the run returns and the archive goes on |
| `harness` | `end_quietly_and_await_exit` (workstreams.rs:2614) | `SupervisedChild::wait` (process/mod.rs:1069) returns only once the harness's job is empty, before the session leaves the registry |

| Model action | Code |
|---|---|
| `Start` | `stop_for_archive`, workstreams.rs:2588 (called at 2409), then the watch release at workstreams.rs:2466 |
| `Released(h)` | the OS closing the handles: a job emptying, notify's thread closing a directory handle |
| `Stopped` | the waits above |
| `Move` with retries | `move_worktree`, worktree/manager.rs:823; `MOVE_RETRY_BACKOFFS` (manager.rs:17) |
| `Rearmed`, `RearmFails` | `open_worktree_watch`, then `watch.insert`, on a failed move, workstreams.rs:2486 |
| `MoveFails` | `move_worktree` returning an error other than "Permission denied", worktree/manager.rs:847 |
| `Look`, `Prune` | `prune_listed`, `prune` and `hold`, worktree/manager.rs:682, 711 and 787; git only lists (`clean_ignored`, manager.rs:549), with the worktree's own folder held (`hold_root`, manager.rs:761) |
| `Refuse` | `ensure_git_removes`, manager.rs:654 |
| `TakeOut`, `Remove` | `take_out_links` (manager.rs:633), then `git worktree remove`: `WorktreeManager::remove` (manager.rs:421) and `remove_claude_layout` (hook.rs:306) |
| `StartAuto`, `ScriptDone`, `RecheckAndLock`, `EndHarness`, `CommitArchive` | `archive_auto` / `archive_inner` auto mode (`workstreams.rs`), `workstream_busy_for_sessions` and `check_checkout_local` (`archive_on_merge.rs`) |

What the steps assume, where the names don't say it:

- `Released` is asked and confirmed apart: a holder is only free once its OS handles are closed.
  The backoff before a retry is assumed long enough for a transient outside holder to close, so a
  move refused while one was open waits for `ExternalCloses`. The bounds are 3 retries and 2 outside opens.
- `git_follows` stands for the git version: which places its delete walks through. `locked` is a
  worktree git refuses to remove. `stuck` is a link that can't be removed.
- `Prune` empties a folder that was seen as one, unlinks a link inside an ignored folder and leaves one
  outside. A link that can't be removed stays there and the prune goes on; in `TakeOut` it ends the removal.
- `Swap` is another process putting a link where a folder was. An open handle that shares no delete stops it.
- `Crash` is the server dying halfway, at most twice; the next try starts over on what is left.
- Final states have no step out, and the models don't treat that as a deadlock.

## What it leaves out

- A Lead's `commit_workstream` runs git and its hooks in the worktree only while it
  holds the workstream's lock (`commit_lead_worktree`, `hold_unarchived`), which
  `archive_inner` takes too, so no commit is running at the move.
- The look at the notes links (`look_after_all_notes`, runtime/notes.rs) writes in a
  worktree only while it holds that same lock. Before it takes the lock it opens the
  worktree's `.git` file and lists `thoughts/` for a moment, which the move's retries cover.
- Waits are bounded (5 s per terminal set and per harness tree). A process that
  outlives its bound reaches the move, which then retries and may roll back.
- A process a terminal started with `CREATE_BREAKAWAY_FROM_JOB` leaves the job on
  purpose, and a grandchild spawned before the job is joined (the first instant of a
  shell) escapes it.
- OpenCode sessions share one server (cwd home) that is not stopped per workstream,
  so a watcher or tool process it keeps in the worktree is not a holder here. Add it
  if a trace ever names it.
- A process that makes a link in a worktree, or locks it, between `take_out_links` and git's
  delete. Both callers remove a worktree nothing runs in.
- An external editor writing to the worktree after `AutoRecheck`'s post-script recheck has already
  passed and teardown/move has started (external tools do not take the server's locks).
- Terminal agents and plain terminals in an automatic archive. The recheck reads them as busy or not
  (`workstream_busy_for_sessions`), but holds no lock on them, so a message or command that reaches one between the
  recheck and its kill is cut off. `AutoRecheck` has chat sessions only.
- A worktree folder that is itself a link. `hold_root` refuses it, so neither route deletes there.
- Deletes that never go through git: `remove_dir_all` (purge, a husk, the original after a
  move to another drive) takes a link away without following it.
- The model proves the order of steps, not Windows itself. Prove a change on a real
  Windows machine with a live verify-hyprlayer check: archive a workstream while a
  terminal is still running in its worktree, and see the worktree move. It proves
  nothing on macOS and Linux, which allow the rename.

## Staying in sync

A change to any of these files since the sync commit may move the model:

```sh
cargo xtask verify diff workstream-archive 6a4d09c34ffb5173294a34c6acb40f27ae031641
```

## When a change is intended

1. Change the matching action and the tables.
2. Break the fixed design on purpose (for example, leave `Holder::Watch` out of `Stopped`'s
   wait, which fails `NoAppHolderAtMove` and `NeverRolledBack`, or let `Remove` run with a link left,
   which fails `GitMeetsNoLink` and `OutsideFilesStay`) and see `check.sh` report it, then undo the break.
3. Run `check.sh`, and update `expected.txt` only for verdicts the change meant to move.

Last confirmed against: `6a4d09c34ffb5173294a34c6acb40f27ae031641`.
