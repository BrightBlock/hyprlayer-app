---
name: verify-skill-installs
description: Model-check skill install, update (replace), remove, restore and the text-file link repair against crashes, failed steps and other people's files with klaw (ADR-0010). Use before merging any change to skill_sources/install.rs (commit, replace, remove, adopt_into_store, the undo structs), skill_sources/layout.rs (link_state, owned, link_skill, relink, sweep_swaps, swaps_dir, sweep_store, lock_state), skill_sources/lock.rs's write, skill_sources/repair.rs (find, link_stubs, symlink_over, Committed), skill_sources/swaps.rs (begin, settle, sweep), or SkillService::restore, restore_locked, restore_entry, install, remove, repair_links, EndRepair or repair_now, and whenever a skill is reported stuck installed, impossible to remove, or out of step with its lock.
---

# Verify skill installs

`SkillInstalls` (`crates/hyprlayer-verify/src/models/skill_installs.rs`) is a model of one skill folder in one scope: its store dir,
its two link paths (`.claude/skills/<f>` and `.agents/skills/<f>`) and its lock
entry, as install, update, remove and restore change them. Every filesystem step
can fail, which runs that operation's undo, or be cut off by a crash, after which
nothing runs. Between operations, someone else may delete the store or a link, or
put their own entry at a free link path. Operations never overlap, because each
holds the per-scope mutex (`skill_locks.lock(&key)` in `runtime/skills.rs`).
klaw checks every order of those steps up to the bounds in the two configs of `checks()`:
`unix` (links are always symlinks) and `windows`
(a link may fall back to a copy of the store).

## The rules

| Rule | In one sentence | The harm when it breaks |
|---|---|---|
| `ForeignUntouched` | An entry someone else put at a link path is never deleted or replaced. | The app deletes a person's own skill. |
| `AppEntriesOwned` | Between operations, every entry the app made at a link path is one the ownership predicate still claims. | A skill the harness still loads that the app can no longer remove, update or restore. |
| `FinishedOpsConsistent` | A finished install, update or restore leaves the store's content equal to the lock's and every link resolving to it (a committed link may stay as the person left it, a text file where Windows refused the symlink, or still set aside where a held file stopped the sweep). | The lock (committed, in project scope) says one version while the checkout runs another. |
| `RemoveLeavesNothing` | A finished remove leaves no store, no lock entry and only other people's entries at the link paths. | A remove leaves the skill behind. |
| `LeftoversSwept` | An operation, finished or failed, leaves no `.tmp-` or `.old-` dirs from earlier crashes and no stub set aside, and a launch's repair leaves none beside the links, unless a held file stopped its sweep (the records stay for the next one) or the journal couldn't record the swaps (they stay where they are). | Disk leak; in project scope, untracked dirs inside the checkout that can get committed. |
| `LookalikesKept` | A file of the person's beside the links, named like a swap's leftover, is never removed. | The app deletes the person's own file. |
| `LaunchesRepaired` | A launch that skipped its repair because an operation held the mutex is covered by the repair that operation runs when it ends, also when it fails or had nothing to do. On unix, a repair that reports no failure leaves no stub. | An agent launched during Remove (or another operation) keeps loading text stubs. |
| `RepairRecorded` | A repair cannot start moving or replacing a stub without a published manifest. | A crash can leave an unrecorded repair swap. |
| `StubKept` | Between operations, a committed link path is empty only because the person or Remove deleted it, or while a crash's set-aside stub waits for the next sweep. | A committed skill vanishes from a checkout and `git status` shows it deleted. |
| `EditsKept` | A committed stub the person edited is never replaced. | The app overwrites the person's change to a tracked file. |
| `DeletionsKept` | A committed link the person or Remove deleted, or replaced with their own entry, is made again only by the person's own install. | A link the person deleted comes back, and `git status` changes under them. |
| `TypeOK` | The variables stay in their domains. | None, it only guards the model. |

## Run it

From the repo root:

```sh
.claude/skills/verify-skill-installs/check.sh
```

It builds `crates/hyprlayer-verify` and checks the area `skill-installs` with klaw, a
model checker in Rust, on this machine; it needs only cargo. It prints `PASS` or
`FAIL` per rule and the distinct states of each config, compares the lines with
`expected.txt`, and exits non-zero when they differ. Once built it
takes about 0.5 s on 4 threads: 457,153 distinct states for `unix` and 1,589,304 for `windows`.
A third config, `by_name`, sweeps every file named like a leftover, as the code did before
finding 4. It must keep failing `LookalikesKept`: it proves that rule still catches the bug.
`HYPRLAYER_VERIFY_THREADS` sets the threads (default: half of the machine's).

The shortest path to each broken rule goes to `target/verify/skill-installs/<platform>.<Rule>.txt`
(`--out DIR` puts it elsewhere), in plain words with the full state under each step.
A break `expected.txt` doesn't list is printed too. `--only TEXT` checks only the
configs whose name contains TEXT and compares nothing; `--configs` prints each
config's constants and rules. For a new action, add its words to `say` in the model.

Those counts leave out values nothing reads again (`without_dead_values`: the last
operation's locals once it is over). `--every-value` keeps them: 87,929,140 states for
`windows`, about 40 s. After changing `without_dead_values`, or letting a step read a value at
a new point, run with `--audit 2000000`: it proves on that many states that the dropped values
change nothing (about 90 s).

## Known findings (the baseline in `expected.txt`)

`RemoveLeavesNothing` fails on Windows (finding 6), and `by_name` fails on purpose. Every other
rule passes. The findings below are product bugs, not modeling errors; the fixed ones are kept
for the record. Each path was walked against the code; none was replayed on a real filesystem.

1. **Fixed: a crash mid-update left new content under the old lock, and restore called it fine.**
   `replace` moves the new store in before it writes the lock, so a crash in between
   leaves the store at the new commit and `skills.lock` at the old one. `lock_state`
   and `restore_entry` now compare the store's `content_hash` with the lock's `hash`
   (`Layout::store_matches`), and a store that differs is refetched at the locked
   commit like a missing one: `adopt_into_store` sets the stale store aside, renames
   the fetched copy in, and removes the old one (or renames it back on failure).
   `FinishedOpsConsistent` passes on unix; on Windows it passed only once finding 3 was fixed.
2. **Fixed: store-side leftovers were never swept.**
   A crash leaves `.tmp-<token>-*` (fresh install, update or adopt) or
   `.old-<token>-*` (update or restore) inside the store dir, and `skills.lock.tmp-*`
   beside the lock. Install, update, remove and restore now call `Layout::sweep_store`
   under the scope mutex before they start; it removes only names with exactly those
   prefixes. Leftovers beside a link are `Layout::sweep_swaps`' job, which the same four
   run just before it: it removes only what a recorded swap names (finding 4). Without
   it the Windows model still fails, through a crashed copy refresh's
   `.<folder>.tmp-<id>`/`.old-<id>` left beside a link and then a finished remove or
   restore. `sweep_staging` is unchanged. `LeftoversSwept` passes
   on both platforms. The model has no `skills.lock.tmp-*` (the lock write is one
   atomic action), so that part of the sweep is checked only by reading the code.
3. **Fixed: a crashed copy-fallback link was disowned forever (Windows).**
   `link_state` claimed a copy only while the lock had an entry whose hash matched it,
   so a crash after the copy but before `lock::write` (a fresh install), or after
   `refresh_copy` but before the lock moved (an update), left a copy that read as
   `Foreign`: remove left it, restore skipped it, install refused the name, and the
   harness still loaded it. Every copy now carries `COPY_MARKER` (`.hyprlayer-copy`),
   holding the content hash of the rest of the copy, written into the tmp copy before
   it is renamed into place (`copy_dir`, `link_skill`'s last resort after a symlink and,
   in the global scope, a junction; and `refresh_copy`). A copy whose marker matches its
   content but whose content isn't the lock's is `LinkState::Stale`: owned, so remove
   takes it and install refuses the name, `lock_state` calls it `Broken`, restore
   replaces it, and update refreshes it. Line endings alone don't make it stale: a marked
   copy of a store checked out with CRLF is `Healthy` while it equals the store and the
   store matches the lock (`copies_store`). A folder without the marker is claimed only if
   its content, as it is or as git would commit it, has the lock's hash, so a person's own
   folder stays `Foreign`; an edited copy no longer matches its marker and turns `Foreign`
   too, unless the edit gives it the lock's content. The copy's tmp sits beside the link
   under a recorded swap (finding 4), and install, like update, remove and restore, runs
   `sweep_swaps` before it starts. Where the journal can't be written the copy goes ahead
   unrecorded, and a crash then leaves its tmp. `AppEntriesOwned` and
   `FinishedOpsConsistent` pass on both platforms.

4. **Fixed: the link-side sweep took the person's files, and a held file lost a stub.**
   `Layout::sweep_leftovers` removed every `.<folder>.tmp-*` and `.<folder>.old-*` beside the
   links of a locked folder, whoever made them. Every write beside a link is now a swap recorded
   first (`swaps::begin`), and `Layout::sweep_swaps` acts only on recorded ids (`LookalikesKept`).
   The repair's sweep dropped a record even when its put-back failed, leaving the committed link
   path empty for good, and removed the tmp link first so a retry could no longer tell a stub to put
   back; a record now stays, with its tmp link, until nothing it names is left (`sweep`'s two
   `Held` cases; with the record dropped, `StubKept` fails on Windows). Remove ran no repair at its end, so
   a launch it made skip went unrepaired; it now runs one (`LaunchesRepaired`).

5. **Fixed: the journal could sit in the working tree, and an unwritable one failed updates.**
   Where git2 couldn't open a checkout, the journal fell back to `.agents/hyprlayer/skills/.hyprlayer-swaps`,
   a path a repo can commit as a symlink, and the sweep removed every entry there it couldn't parse.
   A project's journal is now only `<gitdir>/hyprlayer-links/`, a journal that isn't a plain directory
   is never read or written, and the sweep touches only uuid-named records and their exact
   `.tmp-<id>`/`.old-<id>` paths, recovering a record that doesn't parse by its id. Records are
   written to `<id>.part`, synced and renamed in, so a crash leaves a whole record or none. An update
   whose journal can't be written goes ahead unrecorded, and a repair that can't record its swap leaves
   the stub and reports the failure (`journal: false`: `Sweep::Unrecorded` and
   `RepairUnrecorded`; without the `!self.journal` case in `leftovers_are_swept`, that rule fails on Windows).

6. **Open: a remove can put a committed stub back (Windows).**
   A crash in the middle of a repair's swap leaves a committed stub set aside, with its link path empty.
   The person then removes the skill. `remove`'s own `sweep_swaps` (runtime/skills.rs:814) can't put the
   stub back because another process holds the file, so `Swap::clear` returns and the record stays
   (swaps.rs:331). `install::remove` sees no link there, so nothing to remove (install.rs:434), and deletes
   the store and the lock entry. The remove then ends in `repair_now`, whose `sweep_swaps`
   (runtime/skills.rs:884) finds the file free and renames the stub back. Remove reports success, but a text
   file that points at a store that is gone sits at the link path. `link_state` takes it for the app's, so
   an install of that name is refused as already installed until a second remove takes it. The model finds
   this since the repair that ends an operation sweeps again, as the code does. It is the only path: with
   `RemoveStart` never starting on a held stub, the rule passes.

When one is fixed in the code, change the model to match, run `check.sh`, and flip
that rule's lines in `expected.txt` to `PASS`.

## Does a change touch the verified code?

Run this from the repo root:

```sh
git diff --stat f3de2861d23e1671af4b5c23021049bd8b4fe085 -- \
  crates/hyprlayer-core/src/skill_sources/install.rs \
  crates/hyprlayer-core/src/skill_sources/layout.rs \
  crates/hyprlayer-core/src/skill_sources/lock.rs \
  crates/hyprlayer-core/src/skill_sources/repair.rs \
  crates/hyprlayer-core/src/runtime/skills.rs
```

Anything listed means: read the diff against the table. Some changes do not move
the model: previews, fetching, hashing rules, skills.sh search, frontmatter, and
the listing's presentation. These do move it: the order of filesystem steps, what
an undo puts back, the ownership predicate, what restore or relink repairs, what
gets swept, and which calls hold the scope mutex.

| Model action | Code (line numbers at `e74a55c8a`) |
|---|---|
| `is_owned`, `state` (a copy is `Healthy` or `Stale`, never `Foreign`) | `layout::owned` / `link_state`, layout.rs:56/86; the marker check, `COPY_MARKER` / `mark_copy`, layout.rs:79/81 |
| `Making` | `Layout::link_skill`, layout.rs:471 (symlink; on Windows junction or copy; the copy is `Layout::copy_dir`, layout.rs:503: tmp beside, `mark_copy`, rename) |
| sweep at each start (`begin` clears `store_junk`, `sweep` the link side), and `RepairSweep` | `Layout::sweep_store` in `SkillService::restore`/`install`/`remove` under the mutex; `Layout::sweep_swaps` (`swaps::sweep` over the scope's journal: `<gitdir>/hyprlayer-links/` for a project git2 opens, none for one it can't, `<store>/.hyprlayer-swaps/` for the global scope) there and in `repair_now` |
| `InstallStart` … `InstallLock`, then the repair (`Ending::Installed`) | `install::commit`: the precheck, `remove_dir_all(store_dir)`, tmp copy, rename, links, `lock::write`; then `EndRepair` in `SkillService::install` |
| `InstallUndo`, then the repair (`Ending::Failed`) | `Undo::run`, install.rs:220; then `EndRepair` |
| `RepairSweep`: every operation ends in the repair, whether it finished, failed, or had nothing to do | `EndRepair::finish` in `SkillService::restore`/`install`/`remove` (runtime/skills.rs:526/791/819), or its `Drop` (929) when the caller goes away; both run `repair_now` (883), which sweeps the journal first |
| `ReplaceStart` … `ReplaceClean` | `install::replace` (after `SkillService::install`'s `sweep_swaps`): set the store aside, tmp copy and rename, per-link `refresh_copy` (a recorded copy swap: tmp copy, `mark_copy`, set aside, rename)/`set_aside` (a recorded copy swap)/`Layout::link_skill`, a tracked absent or text-file link reported `skipped` with its hint, `lock::write`, `remove_any` and `Swap::settle` |
| `ReplaceUndo`, then the repair (`Ending::Failed`; each set-aside link comes back as it was, recorded in `swapped`) | `ReplaceUndo::run`, install.rs:466 |
| `RemoveStart` … `RemoveLock`, then the repair (`Ending::Removed`; `RemoveFails` runs it too, as `Ending::Failed`) | `install::remove` (links, store, lock; no undo), then `EndRepair` in `SkillService::remove` |
| `LaunchSkipped` | `SkillService::repair_links`' `try_lock` failing while an operation holds the scope mutex |
| `init`'s `Link::Text`, `committed` | a committed skill checked out with `core.symlinks=false`: its store and lock arrive with it, each link a text file the index tracks (`repair::committed`) |
| `Damage`'s `EditStub`, `DeleteLink`, `PutOwnEntry` | the person edits a committed stub, deletes a committed link, or puts their own entry there |
| `Sweep` (`put_stubs_back`, or `stuck` on a held file) | `swaps::sweep`: for each recorded link swap, its `.<f>.old-<id>` stub goes back only while its `.<f>.tmp-<id>` link is there and the link path is free, else is removed, and the tmp link goes only once the stub is back; a copy swap's tmp and old go; `Swap::settle` drops the record only once neither is left, so a failed step is retried by the next sweep; a record that doesn't parse is recovered by its id. Called by every repair and at the start of install, update, remove and restore; nothing unrecorded is touched, and with no journal (`journal: false`) nothing at all |
| `RepairStart`, `RepairPublish`, `RepairUnrecorded`, then the per-stub steps (`RepairTmp`, or `RepairRefused` where Windows refuses the symlink, `RepairAside`, `RepairIn`, `RepairDrop`) | `repair_now` sweeps the journal and finds untouched stubs. `swaps::begin_links` publishes the complete manifest before `repair::symlink_over` makes any temp link. A failure publishing the manifest leaves each stub in place. On Windows, the stub goes beside the temp link and returns if the move fails. `LinkBatch::settle` and the sweep keep the manifest while any recorded stub or temp link remains. The launch uses `try_lock`, and `EndRepair` runs after each skill operation. |
| `RestoreStart` … `RestoreRelink`, then the repair (`Ending::Restored`) | `SkillService::restore`: `sweep_swaps`, `sweep_store`, then per entry `restore_entry`: `Layout::store_matches` → `adopt_into_store` (install.rs: tmp copy, set a stale store aside, rename, `remove_any`) → `Layout::relink`, which leaves a tracked link path that is absent or a text file (`Committed::holds`); then `EndRepair`, whose refused folders are reported `Skipped` |
| `ReplaceLink`'s committed guard, `ReplaceClean` then the repair (`Ending::Replaced`) | `install::replace` leaves a tracked absent or text-file link (`Committed::holds`); `EndRepair` in `SkillService::install` runs the repair after a project-scope one |
| atomic lock write | `lock::write`, lock.rs:83 (tmp + rename) |
| one operation at a time | `skill_locks.lock(&key)` in `restore`/`install`/`remove`, and `skill_locks.try_lock(&key)` in `repair_links` (runtime/skills.rs) |

Granularity: each action is one filesystem call (a rename, a symlink, a copy into
a fresh tmp, a `remove_dir_all`, the lock's tmp-and-rename) or a read-only check.
An undo is one action. That is coarser than the code, where each undo step is a
separate `let _ =` call; see the next section.

What the values mean, where the names don't say it:

- `committed`: link paths the index tracks. `aside`: Windows stubs set aside by a swap
  recorded in the git dir. `purged`: committed links the person or Remove deleted.
  `edited`: committed stubs the person changed.
- `stuck`: this operation's sweep met a held file and kept its records. `owed`: a launch
  skipped its repair while an operation held the mutex. `lookalike`: a file of the person's
  beside the links, named like a swap's leftover. `journal`: the scope's swaps can be
  recorded. A record is written whole and renamed in, so a crash leaves a complete one or none.
- `repair_ends` is what the running repair ends (`Ending::Launched`: a launch's own). It is `None` once a
  repair step has failed, which the operation reports, so nothing counts as ended well.
- `owed` is cleared when a repair starts, which then looks at every stub. A crash clears it too: nothing
  runs after a kill, and the next launch or operation repairs first.
- `Crash`: no undo runs. A committed link path an update left empty reads as the person's
  deletion from then on, because nothing can tell the two apart.
## Bounds and what the model leaves out

- One folder, two versions (`A`, `B`), both link targets, at most 1 crash, 2 failed
  steps and 2 outside changes per behavior, so the repair can fail after the operation it ends did.
- The model is of a project's skills. In the global scope `EndRepair` has no checkout, and repairs nothing.
- Left out: two link targets that share one physical dir (`link_paths` dedup);
  which text files repair takes (`find`'s index, blob and path checks: here every `Link::Text`
  is an untouched committed stub, and every `EditedText` one is rejected); a text file that isn't
  committed; an edit racing the repair's last read (a window of microseconds); a split index
  (repair and Restore then leave every text link, with a warning);
  the junction step (it behaves like a symlink here); the copy fallback's tmp,
  marker write and rename (one step here, so no leftover of its own); a copy
  someone edited (its marker stops matching and it reads as foreign); an undo that
  itself fails or is cut off part-way; power loss (no fsync anywhere); restore's
  `NeedsApproval` (a locked commit whose content no longer matches its hash);
  unknown `source` entries; a lock key that is not a valid skill folder name
  (`lock::read` drops it and `SkillService::remove` refuses it before any
  filesystem step, so it never reaches the modeled folder); two processes on one checkout (the mutex is
  in-process; `swaps::sweep` skips a record another live process has locked); and git switching branches under the files.
- A PASS covers these bounds only.

## Real bug or modeling error?

Walk the path (`target/verify/skill-installs/<platform>.<Rule>.txt`) through
the code, one action at a time. If every step can happen, it is a bug: report it
in the code's words, and do not weaken the rule or the model. If a step cannot
happen, the model is wrong. For example, an operation must start with fresh locals,
the way a new call does. Fix the action, re-run, and say what you changed.

## When a change is intended

1. Change the actions that mirror the changed code, keeping one action per
   filesystem call, and update the table.
2. Prove the rule you touched can still fail. Break that path in the model on
   purpose (for `ForeignUntouched`, have `remove_start` take every non-empty link
   path instead of the owned ones; for `LaunchesRepaired`, have an undo go straight to `Pc::Idle`; for
   `LookalikesKept`, have `clear_beside_links` take the lookalike) and see `check.sh` report it, then undo the
   break.
3. Run `check.sh`. Update `expected.txt` only for verdicts the change was meant to
   move, and say so in the PR.
4. Move the sync commit (in the `git diff` above and the line below) forward only
   after you have read the covered code at the new commit and confirmed the model
   describes it.

Last confirmed against: `f3de2861d23e1671af4b5c23021049bd8b4fe085`.
