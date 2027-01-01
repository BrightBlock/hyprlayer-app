---
name: verify-pr-follow
description: Model-check, with klaw, how a workstream follows its pull request and when a merge archives it. A link, unlink, relink, rename, branch switch, restore or settings change may land between any two steps of the PR watcher, an app merge or a running archive. Use before merging any change to pr_watcher.rs's tick, store_lookup, record_while_cached, follow_pr, is_due or unsettle_if_the_cache_disagrees, WorkstreamService's attach_pr, detach_pr, merge_pr, note_pr_merged, lookup_and_store, record_shown, rename_branch or restore, store/workstreams.rs's record_pr_observation, follow_pr, replace_pending_archive or unarchive_workstream_at, or archive_on_merge.rs's schedule_pending, on_task_done and still_queued, and whenever a workstream is archived that shouldn't be, or stays after its pull request merged.
---

# Verify what a workstream follows

[`pr_follow.rs`](../../../crates/hyprlayer-verify/src/models/pr_follow.rs) models one workstream: its
row (the link, the branch, the recorded answer, the queued archive), the cached lookup, and everything
that changes them: a watcher tick in its real steps, a link, an unlink, a merge from the app, a branch rename or
switch, the setting, and the archive run with its second check. `verify-workstream-archive` covers what
happens from that check on: stopping agents and moving the worktree.

## The rules

| Rule | In one sentence | The harm when it breaks |
|---|---|---|
| `ArchivesOwnPr` | A workstream is archived only for the pull request it follows when the archive decides to go ahead. | You link another pull request while the archive script runs, and the workstream goes anyway. |
| `MergedBeforeStays` | A pull request that had already merged when the workstream started to follow it never archives the workstream. | Linking a merged pull request, or unlinking one, archives the workstream a second later. |
| `MergedLinkStays` | Linking a pull request that had already merged never archives the workstream. | The same, by the sequence that failed the v0.11.0-rc.2.4 gate. |
| `MergeNotLost` | When a pull request the app saw open merges while the setting is on, the workstream is queued for its archive. | A merged workstream stays until the server restarts. |
| `RowRecordsOwnPr` | The row never takes the answer for a pull request it doesn't follow. | The sidebar shows the pull request you just unlinked. |
| `CacheFollowsRow` | With no lookup under way, the cached answer is for what the row follows, unless the branch just changed. | The merge queue or Merge acts on the pull request you unlinked. |
| `OffEmptiesQueue` | Once the watcher has noticed the setting is off, no archive waits to run when it is turned on again. | Turning the setting on archives a workstream for an old merge. |
| `TypeOK` | The variables stay in their domains. | None, it only guards the model. |

## Run it

```sh
.claude/skills/verify-pr-follow/check.sh
```

It prints `PASS`/`FAIL` per config and rule and exits non-zero when they differ from `expected.txt`.
`now` is the code with two links and an unlink, `now_toggled` with one link, an archive by hand and the
setting flipped twice. They have 4 M and 24 M states and take about six seconds; every config together takes
about a minute on 6 threads.

`before` is the code as it was before this model (through #814). Each other config is the code now without one guard,
so it is the planted bug for the rules it fails, and it must keep failing them:

| Config | Without |
|---|---|
| `link_in_steps` | the link, the PR's state and the cache in one write |
| `unlink_keeps_cache` | an unlink forgetting the cached answer |
| `row_not_asked` | the check that the row still follows the ref, in the transaction that records |
| `tick_decides_fresh` | the row deciding whether a merge is new; the tick's old copy does |
| `first_look_queues` | the rule that the first answer for a ref never archives |
| `merge_notes_nothing` | the app writing the open PR on the row before it merges it |
| `merge_keeps_old_row` | the app reading the row again after the merge |
| `recheck_skips_queue` | the archive reading the queue again after its script |
| `retry_in_steps` | saving a failed archive's retry only over the same queued archive |
| `restore_keeps_record` | a restore starting over with its PR |
| `off_keeps_queue` | emptying the queue whenever it is found with the setting off |
| `settled_ignores_open` | the watcher asking again when the cache shows a settled PR open |
| `stage_marks_ref_seen` | `advance_workstream_stage` clearing `observed_ref` instead of writing the new branch on a move |

A broken rule's shortest path goes to `target/verify/pr-follow/<config>.<Rule>.txt`, in plain words.

## Which code each action stands for

| Action | Code |
|---|---|
| `TickBegins`, `TickReads` | `pr_watcher::tick`: `now`, then `list_active_workstreams`, `current_pr_ref` and `is_due` |
| `TickAsks` | `poll_all` |
| `TickStores` | `store_lookup`, which refuses a lookup asked before the cached one |
| `TickDecides` | `pending_for_poll`, which reads the setting |
| `TickRecords` | `record_while_cached` → `record_pr_observation`: the cache, the row and the write in one transaction |
| `SettingNoticed` | `MergeArchiver::sync_setting`, and `schedule_pending` when the setting is off |
| `LinkAsks`, `LinkSaves` | `attach_pr`: the lookup, then `follow_pr`, which writes the row and the cache under the database lock (`LinkCaches` and `LinkRecords` exist only in `before` and `link_in_steps`) |
| `Unlink` | `detach_pr` → `follow_pr` |
| `MergeStarts` … `MergeRecords` | `merge_pr`: lookup, `record_shown`, `gh pr merge`, the row again, `lookup_and_store`, `pending_for_observed_merge`, `record_seen`. The merge queue's `note_pr_merged` ends in the same write |
| `Rename`, `Switch` | `rename_branch`; `git switch` in the worktree, which only HEAD records |
| `Stage` | `advance_stage` → `advance_workstream_stage`, which clears the old observation and any queued archive when HEAD moved |
| `ArchiveStarts` | `schedule_pending` and `run_archive_task`'s first `check_checkout_local` |
| `ArchiveRechecks` | `archive_inner` after the script: `still_queued` and `check_checkout_local` |
| `ArchiveFails`, `RetrySaved` | `on_task_done` → `replace_pending_archive` |
| `ArchiveEnds`, `ArchiveByHand`, `Restore` | `archive_workstream`; `unarchive_workstream_at` and `forget_lookup` |

## Bounds and what the model leaves out

- One workstream, two pull requests (the branch's own and another), one app merge, one failed archive, one
  rename and one switch.
- A link that lands after `ArchiveRechecks`: the archive has started to stop agents and carries on, as one by hand does.
- A pull request opened and merged before the app first looked at its branch never archives. A changed branch is due
  on the next tick, so that window is a minute at most while GitHub answers. That is `first_look_queues`
  the other way round: the app can't tell it from one that merged long ago.
- `pr_status` from a client: it stores with `store_lookup` and records only an open PR, through the same guarded write.
- The rename's own gap between git and the row, and GitHub answers that fail (they record nothing).
- Busy agents, unfinished work in the worktree and the locks an archive holds: `AutoRecheck` in `verify-workstream-archive`.
- When the watcher asks: a tick may come at any time, so a slow cadence is not a broken rule.
- A PASS covers these bounds only.

## When a rule fails, or the code changes

1. Walk the path through the table above. If the code can take every step it is a bug in the product: report it, and never weaken
   the rule. If it can't, fix the action.
2. For a changed step, change its action and this table, then run `check.sh`. Every config but the two `now` ones must still fail
   what `expected.txt` lists.

```sh
cargo xtask verify diff pr-follow 56122d83b82da28a1f44f3524642ae896ba26941
```

Last confirmed against: `56122d83b82da28a1f44f3524642ae896ba26941` and the change that added `Stage` to this model.
