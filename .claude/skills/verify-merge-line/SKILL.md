---
name: verify-merge-line
description: Model-check the merge line with TLA+. It is the server's queue that tests finished pull requests together and merges them in order. Checks that nothing merges untested, twice, without the OK it needs or before the pull request it sits on, that one runner drives a line, and that no entry waits for ever. Use before merging any change to the merge line's runner, store, watcher or RPCs, and whenever an entry is reported stuck in line, merged without an OK, or merged twice.
---

# Verify the merge line

`MergeLine.tla` is one merge line: the pull requests of one project that merge into one target
branch. It has the line's rows, the runner that tests and merges the front of it, GitHub, the
people and agents who change things meanwhile, and server crashes.

The model matches the code at commit `f78ba0ce138b29704e3ce0268d83f6411d3f9a86`. To see what changed since:

```sh
git diff f78ba0ce138b29704e3ce0268d83f6411d3f9a86..HEAD -- crates/hyprlayer-core/src/merge_line crates/hyprlayer-core/src/runtime/merge_line \
  crates/hyprlayer-core/src/store/merge_lines.rs
```

## The rules

| Rule | In one sentence | The harm when it breaks |
|---|---|---|
| `TestedAsMerged` | A merge the line asks for gives a tree that a passing test covered. | The target holds a combination nobody checked. |
| `StopsAfterUntested` | If a merge did land in another tree, the line asks for no more until the target has passed the check, or a person starts it again. | One surprise becomes several. |
| `MergedOnce` | The line never asks for a pull request while an earlier request for it can still land. | A merge is repeated after a crash. |
| `OkWhereNeeded` | Outside bypass, or with somebody else's commits in the group, a merge is part of a group the user said OK to, with those heads and that final tree. | Something merges that the user didn't agree to. |
| `BaseFirst` | A stacked pull request is asked for only after the one below it has merged. | It merges into the branch below, or brings unreviewed work along. |
| `OneRunner` | At most one runner drives a line. | Two merge at once, each on a target the other just moved. |
| `RightOneOut` | An entry goes out as failing only if the ones before it pass without it and fail with it. | Good work is sent back, and the bad one stays. |
| `TakenOutStaysOut` | Once a take-out is accepted, the line doesn't merge that entry. | You stop a merge and it happens anyway. |
| `TargetTried` | The line isn't left empty with a target it made and the check never ran on. | The target breaks and nobody knows. |
| `NeverStuck` | Again and again the line reaches a point where nothing is left for the server to do. | An entry waits for ever. |
| `TypeOK` | The variables stay in their domains, and a group is always the front of the line. | None, it only guards the model. |

`NeverStuck` is a liveness rule, checked under fairness: the runner, GitHub and the watcher each
get their turn. A stopped line, a group that needs the OK and an entry waiting for its fix all count
as waiting for a person or an agent. Pushes, crashes and lost requests are limited, so it doesn't
cover a GitHub that never answers.

## Run it

From the repo root:

```sh
.claude/skills/verify-merge-line/check.sh
```

It runs TLC on the Linux test host through [`tlc.sh`](../tlc.sh) (`TLC_HOST=local` runs it here) and
compares `<PASS|FAIL> <design>-<actors> <rule>` lines with `expected.txt`. The whole set takes about
a minute. `check.sh 'current-*'` runs only the configs that match and compares nothing.
`OUT=dir` keeps the logs.

Each config is `MergeLine-<design>-<actors>.cfg`. The `current` design must pass every rule, with
one exception: the finding below.

| Config | What happens in it |
|---|---|
| `current-find` | four entries; a bad one, a bad pair, a conflict, a refusal or a broken target |
| `current-people` | three entries; two of: take out, move, archive, change the mode, start again, remove the project |
| `current-github` | three entries; one push to a pull request, by its agent or by a stranger, and one push to the target, close or merge by hand |
| `current-stack` | three stacked on each other, where one may conflict once the one below is squashed, with one act, one push and one change at GitHub |
| `current-crash` | two stacked; two crashes, a lost request, a push and a change at GitHub |
| `current-race` | the target may also move between the last look and the merge, and that push may break it |
| `current-live_*` | `NeverStuck`, with two entries, or three in a stack |

Every other design breaks one step, and must keep failing its rule:

| Design | The step it breaks | Rule that fails |
|---|---|---|
| `no_look` | doesn't look at the target again before merging | `TestedAsMerged` |
| `no_pin` | leaves out `--match-head-commit` | `TestedAsMerged` |
| `no_retarget` | leaves a stacked pull request on the branch below | `TestedAsMerged` |
| `no_verify` | doesn't check the merge commit's tree | `StopsAfterUntested` |
| `no_settle` | after a crash, doesn't wait for the old request to end | `MergedOnce` |
| `blind_ok` | takes an OK for whatever group is there now | `OkWhereNeeded` |
| `free_order` | allows any order | `BaseFirst` |
| `no_lock` | doesn't lock the checkout | `OneRunner` |
| `blame_last` | sends out the last entry of a failing group | `RightOneOut` |
| `save_blind` | saves a merge without reading the group again | `TakenOutStaysOut` |
| `void_named` | keeps a group when an entry stacked on the one taken out was in it | `TakenOutStaysOut` |
| `any_push` | in bypass, merges a stranger's commits without the OK | `OkWhereNeeded` |
| `no_last_run` | lets go of an empty line whose last group was cut short | `TargetTried` |
| `no_unblock` | brings a refused entry back only when its head changes | `NeverStuck` |
| `lost_wake` | lets go of an empty line without asking whether somebody joined | `NeverStuck` |

## Known finding: the target can move at the last moment

`current-race TestedAsMerged` fails, and no code can make it pass with `gh pr merge`.
`--match-head-commit` pins the pull request's head. Nothing pins the target. A push that lands
between the runner's last fetch and GitHub's merge gives a tree nobody tested. The line finds out
right after, from the merge commit's tree. It then merges nothing more and runs the check on the
target as it now is. If that passes, the line goes on by itself; if it fails, it stops
(`StopsAfterUntested`).

## The steps

An action is one step only where the engine must make it one: a database transaction, one request to
GitHub, or a section under the registry's lock.

| Action | What the engine does |
|---|---|
| `Start`, `Exit` | the registry holds at most one runner per line and a flag that somebody joined; it also takes a lock file in the repository's common git folder, which the system frees when the process dies |
| `TopGone`, `WatchGone` | drops a pull request that was merged or closed at GitHub |
| `TopPlan` | fetches the target and the heads, combines the front entries in the server's own worktree, and saves the group. A stacked entry that conflicts only because the one below is squashed ends the group before it. Once the one below has merged, it keeps its place and is passed over until its head changes |
| `TopTarget` | runs the check on the target alone: at once after a merge gave another tree than expected, and when a group was cut short and nothing in line would test the target |
| `TestStep`, `Blame` | runs the check on the group, then on ever closer prefixes; the target alone is tested only when the first entry is the one left |
| `TopStale` | throws a group away when the target or a head isn't what was tested |
| `TopGo` | the last look, and `gh pr edit --base` for a stacked one whose base has merged |
| `Save` | one transaction: read the group and the go again, then save the merge about to be asked for, with the tree it must give |
| `Ask`, `Land`, `Refuse`, `Lose` | `gh pr merge <number> --<method> --match-head-commit <head>` |
| `Settle` | waits until no request of ours can land, then reads the pull request and its merge commit's tree; gh's own answer never counts as merged |
| `WatchBack` | puts a fixed entry back at the end, a refused one when GitHub's reason is gone, and a held one once its base is back; a stacked entry that kept its place waits there again |
| `Join`, `Move`, `TakeOut`, `Approve`, `StartAgain` | the RPCs, one transaction each |
| `Archive` | archiving, and changing or detaching the pull request |

| Action | Code (at the sync commit) |
|---|---|
| `Start`, `Leaving`, `Exit` | `runner.rs` `MergeRunners::kick`, `ends`, `Runner::lock`, `drive` |
| `TopGone`, `TopStale`, `WatchBack`, `WatchGone` | `run.rs` `Line::observe`, `block`, `bring_back`, called from `Runner::look` |
| `TopPlan` | `Runner::plan`, `combine.rs` `Git::combine`, `Line::candidates`, `begin`, `keep_conflicted` |
| `TopTarget` | `Runner::check_target` |
| `TestStep`, `Blame`, `TestCancelled` | `Runner::test`, `run_check`, `still_wanted`, `Line::ran`, `passed`, `blame` |
| `TopGo`, `Save` | `Runner::retarget`, `go`, `merge`, `Line::may_go`, `ask` |
| `Ask` | `pr.rs` `merge_pinned` |
| `Settle` | `Runner::settle`, `Line::settle`, `after_merge` |
| `Join`, `Move`, `TakeOut`, `Approve`, `StartAgain`, `Archive` | `MergeLineService`, `Line::put`, `take_out`, `approve`, `resume`, `leave` |

## What the model leaves out

- A second server has its own database. The model gives both one, so `no_lock` shows only that two
  drive at once. Two computers with a clone each can't see each other's lock. For them the
  last look, the pinned head and the tree check are what is left.
- `Settle` waits for the request to end. After a crash the engine kills the old gh and gives
  GitHub 30 seconds to finish what it had received. The wait is an assumption about GitHub.
- GitHub's answers are never stale, and the tree combined here is the tree GitHub makes.
- The check always gives the same answer for the same tree.
- A passing group counts every step on the way to it as tested, though the check ran only on the whole.
  `TargetTried` covers what is left of a group cut short: the target gets a run of its own unless
  something else in line gets to test it.
- An entry whose base was closed stays held until a person takes it out or merges the base.
- Whose commits a push carries is a plain fact here. The engine reads it from GitHub's record of who
  pushed, and asks for the OK when it can't tell.
- An entry whose own checks are still running is passed over like one that needs its branch brought up
  to date. The model has only the second kind.
- `OneRunner` holds here because only `SecondServer` could break it. The `merge_line_crash` scenario
  shows that the lock file keeps a second server out.
- An OK, a mode change and a merge by hand are single steps. The mode is read when the merge is saved,
  so a change after that doesn't stop the merge already asked for.
- A PASS covers the bounds in the configs only.

## When a change is intended

1. Change the actions that mirror the changed code, one action per indivisible step.
2. Keep every broken design failing its rule. Add one for a new rule.
3. Run `check.sh`, and change `expected.txt` only for a verdict the change was meant to move.
4. Move the sync commit above.

For a FAIL, walk the trace in `$OUT/<config>/<rule>/tlc.out` through the code. If every step can
happen there, it is a bug. Don't weaken the rule to make it pass.

Run the pstack `/statechart` skill only when a rule fails. `statechart-view.ts` gives it the words.
