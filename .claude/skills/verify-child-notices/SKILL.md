---
name: verify-child-notices
description: Model-check, with TLA+, how a spawned session child's notices come into existence for its spawner. A child's "finished its turn" notice must reach the spawner once, never for a turn the spawner cut short. A question the spawner relayed to the user (source `relay:<child>`) must close when the child's ask ends. Use before merging a change to notices.rs (ChildNotices and its halt/take_halt/drop_halt, watch/unwatch, awaiting/awaited/WAIT_GRACE, relay/take_relay/put_back/forget/settle; spawn_worker, on_child_event, on_event, resync, notice_asks, notice_turn_end, settle_relays, settled, tell_settled, withdraw_relayed_questions, asks_over, withdraw_dead_relays, halting, cut, withdraw_relays, answering), wake.rs's notify_spawner_guarded, caller_ready, deliver, relaying or relayed, spawn.rs's send_message interrupt path, wait_session or the PTY kill and interrupt, dispatch.rs's interrupt_session, kill_session or withdraw_session_relays, sessions' interrupt_marking/kill_marking/SessionActors::cut, or the forwarder's Control::Cut, ActorState::cut, close_turn or announce_revision (closed_turn). Also use whenever a spawner never hears a child's turn end, hears one twice, or a relayed question stays open after the child's ask is gone.
---

# Verify child notices

Two TLA+ models, each checked by TLC over every interleaving of its steps, up
to the bounds in its `.cfg`. Both stop where a notice is handed to
`notify_spawner_guarded` and its guard is checked at delivery. What happens to
a Lead's held notice row after that is `LeadNotices.tla` in
[`verify-native-chat`](../verify-native-chat/SKILL.md). These are separate
specs, not an extension of `LeadNotices`, for two reasons. Their state (halt
marks, waits, the worker's `children` map, relays) is disjoint from the held
rows'. And the product of the two state spaces would cost minutes per run
instead of seconds.

- `ChildTurnEnds.tla` covers one session child, its spawner, and an ancestor
  (the Lead) that may also halt it. It models the child's actor opening and
  closing turns and broadcasting `SessionRevised` with the turn it closed
  (`closed_turn`), the notice worker (`on_event`, `take_halt`,
  `notice_turn_end`), and the cut. A cut is `AgentControlService::cut` for
  kill, interrupt and an interrupting message, and the actor marks the turn it
  cuts in the same step. It also models the spawner's waits (`awaiting`,
  `returned`, `WAIT_GRACE`), a broadcast lag with `resync`, a server restart,
  and the `SessionIdle` guard at delivery.
- `ChildRelays.tla` covers one session child that asks one question at a time,
  its spawner (a claude session, whose driver reports a question's
  `metadata.source`), and an ancestor. It models `notice_asks`, the waiter's
  `relaying` and its settle after the send, `settle_relays` and
  `tell_settled`'s withdrawal or `AskSettled` notice, the spawner relaying the
  ask to the user, and the worker's `withdraw_dead_relays` of a relay question
  raised too late. It also models `answering`, `halting`'s forget, the
  tab-close `withdraw_relays`, the ask answered in the child's own tab, child
  exit, lag and restart.

The configs:

| Config | What it checks |
|---|---|
| `ChildTurnEnds.cfg` | The code, without waits (`MaxWaits = 0`). Every rule passes. |
| `ChildTurnEnds-waits.cfg` | The code with a wait. `NoStaleHalt` fails on finding 4, which is open. |
| `ChildTurnEnds-grace.cfg` | The same with `GraceTurn = TRUE`, finding 4's fix, which is not in the code. Every rule passes, so finding 4 is the only failure in `-waits`. |
| `ChildTurnEnds-old.cfg` | `Old = TRUE`, the code before findings 1–3 and 5 were fixed. A broken variant: it shows `NoCutNotice` and `NoStaleHalt` can fail. |
| `ChildRelays.cfg` | The code. Every rule passes. |
| `ChildRelays-old.cfg` | `Old = TRUE`, the code before findings 6 and 7 were fixed. A broken variant: `RelayClosesWithAsk` fails. |

## The rules

| Rule | In one sentence | The harm when it breaks |
|---|---|---|
| `ChildTurnEnds.NoticeOnce` | The spawner reads each of the child's turn ends at most once. | The spawner acts twice on one report. |
| `ChildTurnEnds.NoCutNotice` | The spawner never reads "finished its turn" for a turn its own interrupt or kill cut short. | A notice that reads like a normal finish, for a turn the spawner stopped. |
| `ChildTurnEnds.NoStaleHalt` | Once everything settles, every turn end the spawner did not set out to cut has reached it exactly once. The exceptions: a wait that returned the child idle handed it over, a lag lost its event (`resync` lets those go by design), or a restart cut it. | The spawner (often the Lead) never learns the child finished and waits on it forever. |
| `ChildRelays.RelayClosesWithAsk` | Once everything settles, a question the spawner relayed to the user is open only while the child still asks. | The user is asked to answer for an ask that no longer exists, and the spawner's turn waits on them. |
| `ChildRelays.NoEarlyWithdraw` | A relay question is never withdrawn as "answered" or "exited" while its ask is still open. | The user's question disappears with a false reason, and the child's ask is left unanswered. |
| `ChildRelays.AskNoticeOnce` | The spawner reads each ask's notice at most once. | The spawner relays or answers one ask twice. |
| `ChildRelays.NoticeOnce` | The spawner learns at most once that a relayed ask ended without its answer. | Duplicate "drop that relay" notices. |
| `*.TypeOK` | The variables stay in their domains. | None, it only guards the model. |

`RelayClosesWithAsk` is per child, not per ask. A question's source names the
child (`relayed_child()`), so the code cannot tell which of a child's asks a
question relays. `NoEarlyWithdraw` is per ask.

## Run it

From the repo root:

```sh
.claude/skills/verify-child-notices/check.sh
```

It runs TLC on the Linux test host (`HL_LINUX_HOST`) through [`tlc.sh`](../tlc.sh), with 16 workers and a 24g heap.
`TLC_HOST=local` runs it on this machine, and `TLC_HOST=<host>` runs it on another Linux host. `tlc.sh`'s remote mode
needs `setsid`, so it cannot target a Mac. To use the Mac, copy `.claude/skills/` there and run `check.sh` with
`TLC_HOST=local`. Only one TLC job may run per host at a time across all agents, so check
`pgrep -af tla2tools` there first and wait for any run to finish. The host needs `java` (11+) and `mise`. TLC 1.7.4
is installed through mise and pinned by checksum (set `TLA2TOOLS=/path/tla2tools.jar` to skip mise). Each rule runs
with `TLC_WORKERS` threads (default a quarter of the cores, at least 2) and a `TLC_HEAP` heap (default `6g`). It prints
`PASS`/`FAIL` per rule, compares the list with `expected.txt` and exits non-zero when they differ. TLC's deadlock
check is on, so `Done` marks the real end states. The whole check took about 20 s with 6 workers on an 18-core Mac.
`ChildTurnEnds-waits` and `-grace` have about 1.8 million distinct states each, `ChildTurnEnds-old` 480,000,
`ChildTurnEnds` 173,000, and `ChildRelays` and its `-old` run 305,000 and 182,000. `OUT=dir` keeps the logs: each
failing rule's TLC output is in `$OUT/<Model>.<Rule>/tlc.out`.

**Read failures with the pstack `/statechart` skill.** Run it after `check.sh`
finishes, only when a rule fails or the output differs from `expected.txt`. A
plain pass needs no statechart run. Give it the spec, the failing `.cfg`
(copied to the model's name), and the view module beside the spec
(`ChildTurnEnds-view.ts`, `ChildRelays-view.ts`), which labels the states and
steps in the user's words. Add a label there for any new action. The models
are larger than its chart budget, so it prints each broken rule as its
shortest path in plain words. Use that path in the report, but take the
verdict from `check.sh`.

## Findings

All eight findings come from the first version of these models. Findings 1–3 and
5–7 are fixed in the code, and 8 is closed by 6's fix within the model.
Finding 4 is open, so `ChildTurnEnds-waits.NoStaleHalt` fails.

1. **A halt mark set after its turn ended swallowed the next real turn end.**
   Fixed: the actor sets the mark as it cuts, and the mark names the cut
   turn's start (`turn_since`).
2. **A lag that dropped the cut turn's end left the mark for the next turn
   end.** Fixed: `take_halt` matches the mark against the closed turn
   (`closed_turn`). A later turn's end drops an earlier mark unspent.
3. **The Lead halting a grandchild silenced the turn end its spawner was
   owed.** Fixed: only the child's spawner marks (`halting` returns whether the
   caller is the spawner).
4. **Open: `WAIT_GRACE` covers a whole turn the wait never returned.**
   `awaited` (notices.rs:205) treats a wait that returned idle within 3 s as
   covering any turn end. A turn that starts and ends inside that window is
   never noticed, and no wait returned it. `/statechart` path on `-waits`:
   the spawner waits, the wait returns the child idle, a message starts a
   turn, the turn ends, and the worker skips its end as awaited. The modelled
   fix (`GraceTurn`): the grace covers only the turn end the wait handed over.
5. **An interrupt or kill that landed after `halting` saw the child idle cut a
   turn with no mark.** Fixed by the same in-actor mark as 1.
6. **The ask ended before the spawner relayed it, and nothing closed the relay
   question.** Fixed: the spawner's `AwaitingQuestion` (and `resync`) runs
   `withdraw_dead_relays`. A `relay:<child>` question for a child with no live
   relay is withdrawn once the child is not asking, and the child's settles are
   marked read. While the child asks again, the child is watched, and its next
   event checks the question again (`on_child_event`).
7. **An ancestor's `halting` forgot the spawner's relays.** Fixed: `halting`
   forgets only when the caller is the child's spawner, for session and PTY
   children alike.
8. **After a restart, a relay question raised from the spawner's history never
   closed.** `relayed` and `settled` are still memory, but 6's fix withdraws such
   a question: the child is gone after a restart, so `asks_over` says so.
   `ChildRelays.cfg` passes with a restart. Outside the model, a spawner
   relaying from history an ask its child, resumed, raises again stays open
   as long as that ask does, which `RelayClosesWithAsk` allows.

When finding 4 is fixed in the code, set the model's code mode to match (fold
`GraceTurn` in), drop `-grace.cfg`, and change
`ChildTurnEnds-waits.NoStaleHalt` in `expected.txt` to `PASS`.

## Does a change touch the verified code?

Run this from the repo root:

```sh
git diff --stat ad230052d7b44842c25a5e50485f38dd185bb54b -- \
  crates/hyprlayer-core/src/runtime/agent_control/notices.rs \
  crates/hyprlayer-core/src/runtime/agent_control/wake.rs \
  crates/hyprlayer-core/src/runtime/agent_control/spawn.rs \
  crates/hyprlayer-core/src/runtime/agent_control/prompts.rs \
  crates/hyprlayer-server/src/dispatch.rs \
  crates/hyprlayer-core/src/runtime/sessions/forwarder.rs \
  crates/hyprlayer-core/src/runtime/sessions/mod.rs \
  crates/hyprlayer-core/src/runtime/sessions/service.rs \
  crates/hyprlayer-core/src/runtime/sessions/goal_loop.rs \
  crates/hyprlayer-core/src/runtime/mod.rs \
  crates/hyprlayer-core/src/claude/driver.rs
```

Anything listed means: read the diff against the tables below. These changes
do not move the models: notice text and its parsing (`notice`,
`turn_end`, `session_ask`, `guard_from_notice_text`), PTY children's turn ends
(`on_pty_signal`, `pty_ask`), `ended_turn`'s choice of reply, goal and
background-task suppression, and labels. These do: when a halt mark is
set, cleared or matched; what a revision's `closed_turn` carries; what
`awaited` counts; what `on_event` or `resync` does with an event; when a relay
is recorded, taken, put back or forgotten; what `settle_relays` or
`withdraw_dead_relays` withdraws or notifies; when a child is watched; the
readiness a notice waits for; and which callers `halting` treats as the
spawner.

`ChildTurnEnds.tla`:

| Model action | Code (at the sync commit) |
|---|---|
| `StartTurn`, `HaltSend` (`Open`) | forwarder.rs `open_turn` :1319 (`turn_since`), then `announce_revision` :1409 (`working: true`, `closed_turn: None`) |
| `EndTurn`, `IdleCommit` | `handle_event_inner` reads `closed_turn` (`turn_started_at`, :1145) before `close_turn` :1353, then the persist and `announce_revision` (`working: false`). An idle commit (lapsed reservations, `release_reservation`) carries `closed_turn: None`. The actor answers `rev_state` only between events, so this is one step to `is_idle` |
| `HaltBegin` | `AgentControlService::cut`, notices.rs:912: `halting` :896 (is the caller the spawner? forget its relays). Callers: dispatch.rs:1826 (`interrupt_session`), :1851 (`kill_session`), spawn.rs:493 (`send_message` with interrupt, after its own `is_idle`; an idle child gets only `halting`, :502) |
| `HaltStamp` | `Old` only: the former `halting` stamped `now_ms()` after `is_idle` |
| `HaltAct` | `sessions.interrupt_marking`/`kill_marking` (service.rs:606, :635) → `SessionActors::cut` (sessions/mod.rs:292) → `Control::Cut` → `ActorState::cut` (forwarder.rs:1325): `turn_started_at`, then `on_cut` (`ChildNotices::halt`, notices.rs:146, the spawner only), then `driver.interrupt()` or `driver.kill()`, in one step. A kill's Exited event commits a `working: false` revision with the closed turn, then `SessionLifecycle` Killed (`lifecycle_for` :1686) |
| `HaltSettle`, `HaltSend` | spawn.rs:495–500 (poll `is_idle` up to `INTERRUPT_SETTLE`), then the message is sent |
| `WaitStart`, `WaitReturn` | `wait_session`, spawn.rs:387 (`awaiting`, `returned(returned_idle(..))` :1725); `Awaiting::drop`, notices.rs:97 |
| `GraceEnds` | `awaited`'s prune after `WAIT_GRACE`, notices.rs:205 |
| `WorkerStep` | `spawn_worker` :361 → `on_event` :399: `Running`/`working: true` mark `working`. On `working: false`: `take_halt(closed_turn)` :152, then `notice_turn_end` :508 (skipped while `awaited`) if the worker saw the turn running, the revision closed a turn, and it was not cut. End states run `drop_halt` :174 and `children.remove` |
| `Lag` | `RecvError::Lagged` → `resync` :465 (keeps live sessions' entries, lets missed turn ends go, keeps `halted` until a later turn's close drops it) |
| `Deliver` | wake.rs `Waiter::run` → `is_stale` → `NoticeGuard::SessionIdle` (notices.rs:276: dropped while `awaited`) |
| `Restart` | `HyprlayerRuntime::shutdown`, runtime/mod.rs:754 (tasks stopped, sessions killed); `ChildNotices` is memory |

`ChildRelays.tla`:

| Model action | Code (at the sync commit) |
|---|---|
| `Raise` | the child's `PermissionAsk`/`QuestionAsk` → `SessionLifecycle` Awaiting* (forwarder.rs `lifecycle_for` :1686) |
| `OwnTab` | the person answers in the child's tab; the resumed turn's events follow (`settles_last_ask`, forwarder.rs:1364) |
| `ExitChild` | the child exits; `SessionLifecycle` end state |
| `Halt` | `halting`, notices.rs:896: `ChildNotices::forget` (:141) only when the caller is the spawner; then the kill or interrupt. PTY: spawn.rs:1064, :1102 |
| `WorkerStep` | `spawn_worker` :361 → `on_child_event` :392 (`settle_relays`, then `unwatch` → `withdraw_dead_relays` for a watched child), then `on_event` → `notice_asks` :480 (`Child.noticed`) |
| `Lag` | `resync` :465 (`settle_relays` for every `relayed_children`, then `notice_asks` and `withdraw_dead_relays` for each live session) |
| `Settle` (in the above) | `settle_relays` :750 → `settled` :698 → `take_relay` :117 → `tell_settled` :762 → `withdraw_relayed_questions` :851 or `settle` + an `AskSettled` notice |
| `Dead` (in the below) | `withdraw_dead_relays` :822: the spawner's open questions whose source names a child (`relayed_child` :786) with no live relay; `asks_over` :798 still asking → `watch` :166, else withdraw and `read_settles` |
| `DeliverAsk` | wake.rs `deliver` :1218: `is_stale` (`NoticeGuard::SessionPrompt`), `relaying` :1343, then the send; a session spawner is ready only when `Observed::Idle` (`caller_ready` :1129) |
| `PostSend` | wake.rs `relayed` :1350 → `settle_relays` |
| `DeliverSettled` | `NoticeGuard::AskSettled` (notices.rs:280, `unread_settle`), then `read_settle` |
| `RelayToUser` | the spawner's AskUserQuestion with `metadata.source = relay:<child>` (claude/driver.rs:484) |
| `CheckRelayQuestion` | the worker reads the spawner's `SessionLifecycle` AwaitingQuestion (forwarder.rs emits one per `QuestionAsk`) → `on_event` → `withdraw_dead_relays` |
| `UserAnswers`, `AnswerLands` | `answering`, notices.rs:949 (`take_relay`; on error `put_back`, `settle_relays`, and `read_settles` for `PromptAnswered`); callers prompts.rs:311, :355 |
| `TabClose` | dispatch.rs:1866 → `withdraw_relays`, notices.rs:927 (`forget` only if it answered a question) |
| `Restart` | runtime/mod.rs:754: both processes die with their ask and question; `relayed`, `settled`, `noticed`, `watched` are memory |

Granularity: an action is one step only where the code makes it one. That
means a section under one of `ChildNotices`'s mutexes, one event through the
worker's loop, one control through the session actor, or one synchronous
stretch between awaits. The cut is one step because the actor handles
`Control::Cut` between events: no turn can close or open between reading
`turn_started_at`, the mark, and the driver hearing the interrupt. The
same goes for `answering`'s `take_relay` and its answer, which are separate.
`settle_relays` per ask, `withdraw_relayed_questions` and
`withdraw_dead_relays` are folded into the step that calls them.

## Bounds and what the models leave out

- `ChildTurnEnds`: 3 turns, 1 cut (kill, interrupt or interrupting message, by
  the spawner or the Lead), 1 wait (`-waits`, `-grace`; none in the main
  config), 1 idle commit, 1 lag (dropping any prefix of the queue), 1 restart.
  `ChildRelays`: 2 asks, 1 halt, 1 tab close, 1 lag, 1 restart.
- The spawner is modeled as obeying what it is told. It relays an ask only
  after reading its notice, never one it learned ended, never one for a
  child it halted, and never one a tab-close withdrawal said not to relay
  again. It makes no tool call while its own question is open. A spawner
  that relays anyway is out of scope.
- Left out of both: PTY children's notices (`on_pty_signal`,
  `NoticeGuard::PtyIdle`, `PtyAsking`), PTY spawners and codex or opencode
  spawners (their drivers report no question source, so nothing is ever
  withdrawn for them), and several children or spawners. Also: `send` failing
  at delivery (`keep_notice`), agent control turned off, and Lead switches
  (`successor`, `forward_to`). `LeadNotices.tla` covers held rows.
- Left out of `ChildTurnEnds`: `is_idle`'s `in_flight` count (a send not yet
  landed), `notice_turn_end`'s goal, background-task and empty-turn
  suppression, and `ended_turn` picking another turn's reply. Also the
  interrupt deadline in `send_message` sending mid-turn, a turn closed by a
  `SessionReset` (no closing revision, so no notice), and a wait that times
  out or stalls just as the turn ends.
- Left out of `ChildRelays`: several asks open at once. With them a settle of
  one ask withdraws the question relaying another, since sources name only
  the child. Also a `tell_settled` from the waiter's `relayed` racing the
  worker's `withdraw_dead_relays`: both can tell the spawner the same ask
  ended.
- A PASS covers these bounds only.

## Real bug or modeling error?

For each FAIL, take its trace (`/statechart` gives it in words, or
`$OUT/<Model>.<Rule>/tlc.out`) and walk it action by action through the code
in the tables above. If every step is possible in the code, it is a bug:
report it with the path in the code's words. Do not weaken the rule or the
model to make it pass. If a step is impossible in the code (the code holds a
lock the model does not, orders two writes the model lets race, or the
spawner does something it was told not to), the model is wrong. Fix the
action, re-run, and say what you changed.

## When a change is intended

1. Change the actions that mirror the changed code, keeping one action per
   indivisible code step, and update the tables.
2. Prove the rule you touched can still fail. Break that code path in the model
   on purpose, see `check.sh` report it (`SRC=dir` checks a scratch copy),
   then undo the break. Each of these breaks was confirmed to fail its rule
   on the main config:
   - `ChildTurnEnds.NoticeOnce`: `IF ~Cuts(e)` in place of
     `IF was /\ (Old \/ e.c /= None) /\ ~Cuts(e)` in `WorkerStep` (any
     `working: false` revision is a turn end).
   - `ChildTurnEnds.NoCutNotice`: `LET marks == FALSE IN` in `HaltAct` (the
     cut sets no mark). Also `IF was /\ ~Cuts(e)` in `WorkerStep` (a revision
     that closed no turn counts as a turn end after a lag).
   - `ChildTurnEnds.NoStaleHalt`: `halted <= e.c` in place of `halted = e.c`
     in `Cuts` (a mark spent on a later turn), or
     `halted' = IF ~Old /\ working THEN turn ELSE halted` in `HaltAct` (the
     Lead's cut marks too).
   - `ChildRelays.AskNoticeOnce`: drop `ask \notin noticed` from `fresh` in
     `WorkerStep`.
   - `ChildRelays.NoticeOnce`: `relayed |-> rel` instead of `rel \ {a}` in
     `Settle`'s notice branch (no `take_relay`, so the worker and the
     waiter's settle both tell).
   - `ChildRelays.NoEarlyWithdraw`: `LET done == rel IN` in `Settle` (settle
     without asking `settled()`).
   - `ChildRelays.RelayClosesWithAsk`: `sqNew' = FALSE` in `RelayToUser`
     (no `withdraw_dead_relays`), `[s EXCEPT !.watch = w]` in `Dead`'s asking
     branch (no watch), or `IF TRUE` in `Halt` (any caller forgets).
   The `-old` configs fail `NoCutNotice`, `NoStaleHalt` and
   `RelayClosesWithAsk` as they stand.
3. Run `check.sh`. Update `expected.txt` only for a rule whose verdict the
   change was meant to move, and say so in the PR.
4. Move the sync commit (the hash in the `git diff` command above and below)
   forward only after you have read the covered code at the new commit and
   confirmed the models describe it.

Last confirmed against: `ad230052d7b44842c25a5e50485f38dd185bb54b`.
