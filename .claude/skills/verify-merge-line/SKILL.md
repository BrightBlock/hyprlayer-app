---
name: verify-merge-line
description: Model-check the merge line with klaw. It is the server's queue that tests finished pull requests together and merges them in order. Checks that nothing merges untested, twice, without the OK it needs or before the pull request it sits on, that one whose GitHub checks fail is held until they pass, that one runner drives a line, and that no entry waits for ever. Use before merging any change to the merge line's runner, store, watcher or RPCs, and whenever an entry is reported stuck in line, merged without an OK, or merged twice.
---

# Verify the merge line

[`merge_line.rs`](../../../crates/hyprlayer-verify/src/models/merge_line.rs) is one merge line: the pull requests of one project that merge into one target
branch. It has the line's rows, the runner that tests and merges the front of it, GitHub, the
people and agents who change things meanwhile, and server crashes. klaw checks every order of their
steps, up to the bounds in the model's `checks()`.

The model matches the code at commit `87f49a381bc118c624ed6641738a893a63b263ed`. To see what changed since:

```sh
cargo xtask verify diff merge-line 87f49a381bc118c624ed6641738a893a63b263ed
```

## The rules

| Rule | In one sentence | The harm when it breaks |
|---|---|---|
| `TestedAsMerged` | A merge the line asks for gives a tree that a passing test covered. | The target holds a combination nobody checked. |
| `StopsAfterUntested` | If a merge did land in another tree, the line asks for no more until the target has passed the check, or the user starts it again. The Lead's start doesn't count. | One surprise becomes several. |
| `MergedOnce` | The line never asks for a pull request while an earlier request for it can still land. | A merge is repeated after a crash. |
| `OkWhereNeeded` | Outside bypass, or with somebody else's commits in the group, a merge is part of a group the user said OK to, with those heads and that final tree. | Something merges that the user didn't agree to. |
| `BaseFirst` | A stacked pull request is asked for only after the one below it has merged. | It merges into the branch below, or brings unreviewed work along. |
| `OneRunner` | At most one runner drives a line. | Two merge at once, each on a target the other just moved. |
| `RightOneOut` | An entry goes out as failing only if the ones before it pass without it and fail with it, and never for a clash the squash below it caused. | Good work is sent back, and the bad one stays. |
| `TakenOutStaysOut` | Once a take-out is accepted, the line doesn't merge that entry. | You stop a merge and it happens anyway. |
| `TargetTried` | The line isn't left empty with a target it made and the check never ran on, unless the project had no check then. | The target breaks and nobody knows. |
| `TestsTheFront` | The group tested is the front of the line at the moment it is saved, each with the method it has then. | An entry put next is overtaken, or a method is tested that nobody asked for. |
| `MergesAsChosen` | A pull request merges by the method chosen for it. | You asked for a rebase and got a squash. |
| `OnlyApprovedRuns` | A check command runs only after the user approved it. | A merged pull request or an agent decides what runs on the machine. |
| `CheckedAsApproved` | A merge is asked for only if its group was tested with the command the user approves now, and the file still holds it. The same goes for the check a target is owed. | Work merges on a check that was swapped or taken away. |
| `RedNeverMerges` | The line never asks for a pull request while one of its own checks at GitHub fails. | Work merges that GitHub says is broken. |
| `WaitsForChecks` | Once the line has read a failing check, it asks for that pull request only after its checks have ended and none failed, or a commit had none for its first minute. | It merges while the failed check still runs again. |
| `HeldInPlace` | A failing check never moves a pull request in the line or takes it out. | It loses its turn over a check that only needed another run. |
| `HeldGoesOn` | One held for its checks goes on once they have ended and none failed. | It waits for ever on checks that passed. |
| `NeverStuck` | Again and again the line reaches a point where nothing is left for the server to do. | An entry waits for ever. |
| `TypeOK` | The variables stay in their domains, and a group is always the front of the line. | None, it only guards the model. |

`NeverStuck` and `HeldGoesOn` are liveness rules, checked under fairness: the runner, GitHub, the watcher and the first-check
minute each get their turn. A stopped line, a group that needs the OK, an entry waiting for its fix and one whose checks fail or
still run all count as waiting for somebody else. Pushes, crashes and lost requests are limited, so it doesn't
cover a GitHub that never answers. Fairness is weak and has one class each for starting the runner, for all of the
runner's steps, for all of GitHub's answers, for the watcher on each pull request, and for the minute of each (`weakly_fair`). What people,
agents and crashes do is never owed a turn.

## Run it

From the repo root:

```sh
.claude/skills/verify-merge-line/check.sh
```

It builds `hyprlayer-verify` and checks the model on this machine, on half of its threads
(`HYPRLAYER_VERIFY_THREADS` sets another number). It prints a `<PASS|FAIL> <design>-<actors> <rule>` line per rule,
compares them with `expected.txt`, and exits non-zero when they differ. All 63 configs take about 20 s on 4 threads;
the largest, `current-check`, keeps 2,379,645 states. Values nothing reads again are dropped first (`without_dead_values`);
`check.sh --audit 200000` proves on that many states of each config that this changes nothing. Run it after changing what a
step reads. `check.sh --only current-` checks only the
configs whose name contains that text and compares nothing. `check.sh --configs` prints each config's bounds.

The path to each broken rule goes to `target/verify/merge-line/<config>.<rule>.txt` (`--out DIR` moves it): the
shortest one, step by step in plain words, with the whole state after each step. For `NeverStuck` it ends with the
steps that repeat for ever, or says that the line stays where it is. A path `expected.txt` doesn't expect is printed too.

Each config is `<design>-<actors>`, one line in `checks()` that names what differs from `CALM`: two entries that
aren't stacked, no flaw, bypass, and nobody who does anything but join. The `current` design must pass every rule, except
for the three findings below.

| Config | What happens in it |
|---|---|
| `current-find` | four entries; a bad one, a bad pair, a conflict, a refusal or a broken target |
| `current-people` | three entries; two of: take out, move, archive, change the mode, start again, remove the project |
| `current-github` | three entries; one push to a pull request, by its agent or by a stranger, and one push to the target, close or merge by hand |
| `current-stack` | three stacked on each other, where one may conflict once the one below is squashed, with one act, one push and one change at GitHub |
| `current-crash` | two stacked; two crashes, a lost request, a push and a change at GitHub |
| `current-race` | the target may also move between the last look and the merge, and that push may break it |
| `current-method` | three entries; two acts, one of which may change how an entry merges |
| `current-check` | two entries; the settings file changed twice, never approved or approved before, with two acts and a crash |
| `current-target` | two entries; the target moves at the last moment and is owed a check, while the check command is changed or saved |
| `current-remote` | two entries, while the project's remote leads to another repository, until somebody mends it |
| `current-red` | three entries; two changes of their own GitHub checks: one fails, or a failed one runs again |
| `current-red_people` | the same with two entries, an act, a push and a change at GitHub: a held one taken out, archived, moved, closed or merged by hand, or the target moves |
| `current-red_out` | a check fails on an entry that isn't ready, was refused, failed or conflicts, and it comes back, also after a push |
| `current-red_minute` | two pushes, each a commit that has no checks yet |
| `current-red_stack` | three stacked on each other, where one may also conflict |
| `current-red_crash` | two stacked, with a crash, a lost request and a push |
| `current-red_stop` | the line stops on a broken target and is started again |
| `current-red_race` | a check may also fail between the last look and the merge |
| `current-live_*` | small configs that vary one thing the others don't combine: a disk that fills up, a lost request in a stack, a flaw with a second mode, two entries or three in a stack |

Every other design breaks one step, and must keep failing its rule. The name in brackets is its `Design` in the model:

| Design | The step it breaks | Rule that fails |
|---|---|---|
| `no_look` (`SkipsLastLook`) | doesn't look at the target again before merging | `TestedAsMerged` |
| `no_pin` (`PinsNoHead`) | leaves out `--match-head-commit` | `TestedAsMerged` |
| `no_retarget` (`LeavesOldBase`) | leaves a stacked pull request on the branch below | `TestedAsMerged` |
| `no_verify` (`TrustsTheMerge`) | doesn't check the merge commit's tree | `StopsAfterUntested` |
| `no_settle` (`ForgetsOldRequest`) | after a crash, doesn't wait for the old request to end | `MergedOnce` |
| `blind_ok` (`TakesOkForAnyGroup`) | takes an OK for whatever group is there now | `OkWhereNeeded` |
| `free_order` (`AllowsAnyOrder`) | allows any order | `BaseFirst` |
| `no_lock` (`LocksNothing`) | doesn't lock the checkout | `OneRunner` |
| `blame_last` (`BlamesTheLast`) | sends out the last entry of a failing group | `RightOneOut` |
| `save_blind` (`SavesBlind`) | saves a merge without reading the group again | `TakenOutStaysOut` |
| `void_named` (`VoidsOnlyTheNamed`) | keeps a group when an entry stacked on the one taken out was in it | `TakenOutStaysOut`, `TypeOK` |
| `any_push` (`MergesStrangers`) | in bypass, merges a stranger's commits without the OK | `OkWhereNeeded` |
| `no_last_run` (`SkipsLastRun`) | lets go of an empty line whose last group was cut short | `TargetTried` |
| `no_unblock` (`UnblocksOnlyOnPush`) | brings a refused entry back only when its head changes | `NeverStuck` |
| `late_method` (`ReadsMethodLate`) | saves what was combined without looking at the methods again, and merges by the method the entry has later | `TestedAsMerged` |
| `begin_blind` (`BeginsBlind`) | saves what was combined if only its own members kept their order | `TestsTheFront` |
| `keep_group` (`KeepsGroupOnNewMethod`) | keeps a tested group when a method in it changes | `MergesAsChosen` |
| `trust_file` (`RunsTheFilesCheck`) | runs whatever command the settings file holds | `OnlyApprovedRuns` |
| `resume_any` (`ApprovesUnshownCheck`) | starting again approves the command in the file, not the one shown | `OnlyApprovedRuns` |
| `old_check` (`KeepsOldCheck`) | keeps a group that was tested with another command | `CheckedAsApproved` |
| `check_apart` (`ReadsCheckApart`) | saves a merge by the check it read in the last look, not together with it | `CheckedAsApproved` |
| `stale_target` (`TrustsReplacedCheck`) | clears the check the target is owed on the word of a command that was replaced while it ran | `CheckedAsApproved` |
| `trust_name` (`TrustsRemoteName`) | takes the target from the remote with the right name, whatever commit it gives | `TestedAsMerged` |
| `lead_approves` (`LeadApprovesCheck`) | the Lead starting the line again approves the command in the file | `OnlyApprovedRuns` |
| `stuck_test` (`LeavesTestStuck`) | leaves the group as being tested when a full disk ends the test | `NeverStuck` |
| `lost_wake` (`MissesAJoin`) | lets go of an empty line without asking whether somebody joined | `NeverStuck` |
| `pass_red` (`IgnoresRedChecks`) | takes no notice of a failing check | `RedNeverMerges` |
| `trust_tested` (`TrustsChecksOnceTested`) | doesn't read the checks again once a group has passed | `RedNeverMerges` |
| `early_back` (`GoesOnDuringRerun`) | lets a held one go on while its checks run again | `WaitsForChecks` |
| `forget_out` (`ForgetsRedWhileOut`) | forgets a check that failed while the entry was out | `WaitsForChecks` |
| `old_minute` (`KeepsOldMinute`) | counts the first minute of an older commit for a new one | `WaitsForChecks` |
| `crash_forgets` (`ForgetsHoldInCrash`) | loses the hold when the server dies | `WaitsForChecks` |
| `red_out` (`SendsRedOut`) | sends an entry out when its check fails | `HeldInPlace` |
| `stay_red` (`HoldsForGood`) | never lets a held one go on | `NeverStuck`, `HeldGoesOn` |
| `stop_at_red` (`StopsAtTheHeld`) | lets nobody pass a held one | `NeverStuck` |
| `keep_out` (`KeepsOutWhileRed`) | leaves an entry out after its reason is gone, because a check fails | `NeverStuck` |

## Known finding: a check can fail at the last moment

`RedNeverMerges` fails in `current-red_race`. The line reads the checks in its last look and then asks GitHub to merge.
`--match-head-commit` pins the commit, and nothing pins its checks, so one that fails in between isn't seen. GitHub itself
refuses only when the check is required. The other `red` configs leave that moment out.

## Known finding: the target can move at the last moment

`TestedAsMerged` fails in `current-race`, `current-live_race` and `current-target`, and no code can make it pass with `gh pr merge`.
`--match-head-commit` pins the pull request's head. Nothing pins the target. A push that lands
between the runner's last fetch and GitHub's merge gives a tree nobody tested. The line finds out
right after, from the merge commit's tree. It then merges nothing more and runs the check on the
target as it now is. If that passes, the line goes on by itself; if it fails, it stops
(`StopsAfterUntested`).

## Known finding: without a check command, the line goes on after such a push

`StopsAfterUntested` fails in `current-target`. A project with no check command has
nothing to run on a target that moved at the last moment, so the line owes it nothing and merges the next
group once that combines cleanly and its own checks pass.

## What the model keeps

- A tree is the set of changes in it (`Changes`): a version of a pull request merged by one method, or somebody's push
  to the target. `elsewhere` is a tree that isn't the target: what a stacked pull request gives when it merges into
  the branch below, or what the wrong remote brings.
- The `Flaw` picked at the start decides what a tree does. Version 1 of a pull request can carry it, and a push to its
  branch makes a version without it: one that fails (`Bad`), two that fail together (`Pair`) or don't combine
  (`Conflict`), one that conflicts once one below it is squashed, not always the one right below, because its branch still
  carries those commits (`Squash`). `Refused` is a pull request GitHub won't merge, such as one that waits for a review.
  `NotReady` is one the look itself sends out: a draft, one behind its target, or one that needs a review.
  `Target` is a target that fails until somebody pushes to it, `Push` a push that breaks it, and `Remote` remotes that
  lead to another repository, whatever their names say.
- `plan` is the front group: its entries with heads and methods, the target tree they go onto, the check command and the
  OK. `made` is what was combined and not saved yet, and is lost with the server.
- `intent` is the merge about to be asked for, saved first, so that a restarted server settles it before anything else.
  A test cut off by a crash starts over.
- `ran_up_to` are the entries of the group whose combination the check itself ran on (`Step::ran`). A merge of any other
  entry leaves the target owed a check. `ran` is what `TargetTried` compares with, and no step reads it.
- The OK (`seen`, `okd`) names what the user read: the changes, the final tree and the check command.
- When an entry leaves, what is stacked on it leaves too: for good when a person took it out, else held until it is back.
  A group is void as soon as anything in it leaves.
- A project without a Lead reads as `Mode::Ask`.
- `checks` are a pull request's own checks at GitHub: passed, one fails, still running, or none yet after a push. `awaits` is
  the hold (`Entry::awaits`): an entry with any is passed over. `FirstCheck` names the commit whose first minute runs, and
  `minute_over` says it has passed. `seen_red` is what `WaitsForChecks` looks back at, and no step reads it.
- `race_checks` lets a check fail between the last look and the merge.
- `race_push` lets the target move between the last look and GitHub's merge. `gh` can pin a pull request's head and not
  the target, so that window is out of the runner's hands.
- `surprise` means the line merged into a tree nobody tested, and it has neither passed nor been started again since.
- `breaches` collects the rules a step broke at the moment it broke them, and `good`, `ran`, `agreed` and `left` are what
  those rules look back at: trees a passing test covered, trees the check itself ran on, commands the user approved, and
  entries whose take-out was accepted. The engine has none of them.

## The steps

The names are the variants of `Action`, `RunnerStep`, `Answer` and `WorldStep`. An action is one step only where the engine must make it one: a database transaction, one request to
GitHub, or a section under the registry's lock.

| Action | What the engine does |
|---|---|
| `Start`, `Exit` | the registry holds at most one runner per line and a flag that somebody joined; it also takes a lock file in the repository's common git folder, which the system frees when the process dies |
| `TopGone`, `Watch::Gone` | drops a pull request that was merged or closed at GitHub |
| `TopNotReady` | sends out one that is a draft, behind or needs a review |
| `TopChecks`, `Watch::Checks` | reads the checks of every entry, in line or out, in the same look as the rest. A failing one holds the entry in its place and voids its group. Nothing is combined, checked on the target or merged on an older look. A look also runs while a group is tested |
| `Watch::MinuteOver` | a minute passes since the line first saw a commit without checks |
| `CheckFails`, `ChecksRerun`, `ChecksAppear`, `ChecksEnd` | GitHub's side: a check fails, runs again, starts on a new commit, ends |
| `TopCombine`, `Begin` | fetches the target and the heads, goes on only if the target is the commit GitHub names, and combines the front entries. Then, in one transaction, saves the group if the line's front and its methods are still what was combined, and starts over if not. A stacked entry that conflicts only because the one below is squashed ends the group before it. Once the one below has merged, it keeps its place and is passed over until its head changes |
| `TopTarget`, `TargetChecked` | runs the check on the target alone, and counts the verdict only if its command is still the approved one: at once after a merge gave another tree than expected, and when a group was cut short and nothing in line would test the target. Once it starts the check is owed now, so nothing goes before it after a crash (`CheckIfLeftOver` becomes `CheckNow`) |
| `CheckChanged`, `CheckShown`, `CheckSettled`, `TopOldCheck` | in the transaction after each look: stops the line when the file's command isn't the approved one, shows the new one when the file changes again, starts the line when they agree again, and voids a group tested with another command |
| `EditCheck`, `SaveCheck` | somebody changes the settings file; the user saves the command in the settings |
| `TestTrouble` | a full disk or a lost connection ends the test, and the group starts over |
| `TestStep`, `Blame`, `TestCancelled` | counts a verdict only while its command is the approved one, and else starts over; runs the check on the group, then on ever closer prefixes; the target alone is tested only when the first entry is the one left |
| `TopStale` | throws a group away when the target or a head isn't what was tested |
| `TopGo` | the last look, and `gh pr edit --base` for a stacked one whose base has merged |
| `Save` | one transaction: read the group, the go and the check again, then save the merge about to be asked for, with the tree it must give |
| `Ask`, `Land`, `Refuse`, `Lose` | `gh pr merge <number> --<method> --match-head-commit <head> --repo <repository>` |
| `Settle` | waits until no request of ours can land, then reads the pull request and its merge commit's tree; gh's own answer never counts as merged |
| `Watch::Back` | puts a fixed entry back at the end, a refused one when GitHub's reason is gone, and a held one once its base is back; a stacked entry that kept its place waits there again. One that comes back with a failing check is held in the same look |
| `Join`, `Move`, `ChangeMethod`, `TakeOut`, `Approve`, `StartAgain` | the RPCs, one transaction each |
| `LeadStarts` | the Lead's own RPC: in bypass, and only while the file holds the approved command |
| `Archive` | archiving, and changing or detaching the pull request. Neither waits: an entry whose merge was asked for is settled as any other. An entry that has merged keeps its record (`pr_changed`), also when its workstream is archived on its own after the merge |

| Action | Code (at the sync commit) |
|---|---|
| `Start`, `Leaving`, `Exit` | `runner.rs` `MergeRunners::kick`, `ends`, `Runner::lock`, `drive` |
| `TopGone`, `TopStale`, `Watch::Back`, `Watch::Gone` | `run.rs` `Line::observe`, `block`, `bring_back`, called from `Runner::look` |
| `TopNotReady`, `TopChecks`, `Watch::Checks`, `Watch::MinuteOver` | `runner.rs` `saw`, `ready`; `run.rs` `SeenChecks::of`, `Entry::still_awaits`, `Line::block`, `hold_for_checks`; `pr.rs` `read_all_checks`, `bucket` |
| `TopCombine`, `Begin` | `Runner::plan`, `combine.rs` `Git::combine`, `Line::candidates`, `still_picks`, `begin`, `keep_conflicted` |
| `CheckChanged`, `CheckShown`, `CheckSettled`, `TopOldCheck` | `Line::use_check`, called from `Runner::look` and `merge` |
| `SaveCheck` | `MergeLineService::save_check` |
| `TestTrouble` | `Runner::hold`, `Line::cut_test_off` |
| `TopTarget`, `TargetChecked` | `Runner::check_target`, `under_check` |
| `TestStep`, `Blame`, `TestCancelled` | `Runner::test`, `run_check`, `still_wanted`, `under_check`, `Line::ran`, `passed`, `blame` |
| `TopGo`, `Save` | `Runner::retarget`, `go`, `merge`, `Line::may_go`, `ask` |
| `Ask` | `pr.rs` `merge_pinned` |
| `Settle` | `Runner::settle`, `Line::settle`, `after_merge` |
| `Join`, `Move`, `ChangeMethod`, `TakeOut`, `Approve`, `StartAgain`, `Archive` | `MergeLineService`, `Line::put`, `take_out`, `approve`, `approves`, `leave`; `StartAgain` is `MergeLineService::resume` |
| `LeadStarts` | `MergeLineService::resume_for_lead`, `Line::lead_resumes` |

## What the model leaves out

- A second server has its own database. The model gives both one, so `no_lock` shows only that two
  drive at once. Two computers with a clone each can't see each other's lock. For them the
  last look, the pinned head and the tree check are what is left.
- `Settle` waits for the request to end. After a crash the engine kills the old gh and gives
  GitHub 30 seconds to finish what it had received, counted from when the answer was lost or from
  the restart. The wait is an assumption about GitHub.
- The engine reads the check and saves what follows from it under one lock (`MergeLineService::hold_check`),
  which a save in the app takes too. An editor or git can still change the settings file in between. That
  is seen on the next look.
- The approval of a shown command names one stop, so a second press can't approve the next command.
  The model has one press per stop.
- Why a line stopped is not in the model, nor who asks. `LeadStarts` may follow any stop, while the engine also refuses
  the Lead after `target_changed` and `github_queue`. The `merge_line_lead_limits` scenario covers who may ask.
- A check and its start are one step here. The engine makes a checkout first, so it reads the approved command
  again just before the check starts. `merge_line_check_replaced` covers a save in between.
- `TargetTried` lets go of a target made, or let through, while the project had no check: there is nothing to try it with
  (`unchecked`).
- The target's commit is read from GitHub and from the remote in one step. The engine reads GitHub, fetches,
  and on a difference reads GitHub once more, so only a push on each side of the fetch makes it look again.
  `merge_line_busy_target` covers a target that moves on every read, `merge_line_wrong_remote` a wrong one.
- Which repository the line writes to, and what files the check finds in its checkout, are not in
  the model. The `merge_line_two_remotes`, `merge_line_own_files` and `merge_line_linked_copy` scenarios
  cover them.
- The engine moves a stacked entry onto the target in the look, before it counts as ready. The model does it
  at the last look. Both write to GitHub only while the check is the approved one. `merge_line_trouble`
  covers a line that is stopped, or shows a changed check, meanwhile.
- GitHub's answers are never stale, and the tree combined here is the tree GitHub makes.
- The check always gives the same answer for the same tree.
- A passing group counts every step on the way to it as tested, though the check ran only on the whole.
  `TargetTried` covers what is left of a group cut short: the target gets a run of its own unless
  something else in line gets to test it.
- An entry whose base was closed stays held until a person takes it out or merges the base.
- Whose commits a push carries is a plain fact here. The engine reads it from GitHub's record of who
  pushed, and asks for the OK when it can't tell.
- Without a check command, an entry whose checks still run isn't ready, though no check ever failed. The model has no such
  wait: there, running checks hold only an entry the line saw a failing check on.
- An entry has one state for all its checks. Which run is the newest, checks on several pages and unknown endings are in
  the `merge_line_blocked` scenario.
- A draft, a missing review or a branch behind its target is there from the start and may go away. It doesn't come up later.
- Checks that GitHub creates more than a minute after a push are not waited for, as in the engine.
- `OneRunner` holds here because only `SecondServer` could break it. The `merge_line_crash` scenario
  shows that the lock file keeps a second server out.
- An OK, a mode change and a merge by hand are single steps. The mode is read when the merge is saved,
  so a change after that doesn't stop the merge already asked for.
- A PASS covers the bounds in the configs only.

## When a change is intended

1. Change the actions that mirror the changed code, one action per indivisible step.
2. Keep every broken design failing its rule. Add one for a new rule: a `Design` variant that says what it gets wrong, the
   step that reads it, and a config for it.
3. Run `check.sh`, and change `expected.txt` only for a verdict the change was meant to move.
4. Move the sync commit above.

For a FAIL, walk the path in `target/verify/merge-line/<config>.<rule>.txt` through the code. If every step can
happen there, it is a bug. Don't weaken the rule to make it pass. A new action needs its words in `say`.
