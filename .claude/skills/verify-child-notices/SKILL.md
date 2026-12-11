---
name: verify-child-notices
description: Model-check, with TLA+, how a spawned session child's notices come into existence for its spawner. A child's "finished its turn" notice must reach the spawner once, never for a turn the spawner cut short. A question the spawner relayed to the user (source `relay:<child>`) must close when the child's ask ends. Use before merging a change to notices.rs (ChildNotices and its halt/take_halt/drop_halt, awaiting/awaited/WAIT_GRACE, relay/take_relay/put_back/forget/settle; spawn_worker, on_event, resync, notice_asks, notice_turn_end, settle_relays, settled, tell_settled, withdraw_relayed_questions, halting, withdraw_relays, answering), wake.rs's notify_spawner_guarded, caller_ready, deliver, relaying or relayed, spawn.rs's send_message interrupt path or wait_session, dispatch.rs's interrupt_session, kill_session or withdraw_session_relays, or the forwarder's close_turn/announce_revision. Also use whenever a spawner never hears a child's turn end, hears one twice, or a relayed question stays open after the child's ask is gone.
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
  closing turns and broadcasting `SessionRevised`, the notice worker
  (`on_event`, `take_halt`, `notice_turn_end`), `halting`'s idle check and
  mark, and the three callers of `halting` (kill, interrupt, an interrupting
  message). It also models the spawner's waits (`awaiting`, `returned`, `WAIT_GRACE`),
  a broadcast lag with `resync`, a server restart, and the `SessionIdle` guard
  at delivery.
- `ChildRelays.tla` covers one session child that asks one question at a time,
  its spawner (a claude session, whose driver reports a question's
  `metadata.source`), and an ancestor. It models `notice_asks`, the waiter's
  `relaying` and its settle after the send, `settle_relays` and
  `tell_settled`'s withdrawal or `AskSettled` notice, and the spawner relaying
  the ask to the user. It also models `answering`, `halting`'s forget, the
  tab-close `withdraw_relays`, the ask answered in the child's own tab, child
  exit, lag and restart.

Each model has a `-fixed.cfg` run with `Fixed = TRUE`, which models the fixes
suggested under Known findings. It shows the rules can pass, so their failures
on the code are not artifacts of the model.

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
child (`relays()`), so the code cannot tell which of a child's asks a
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
check is on, so `Done` marks the real end states. The whole check took 23 s with 6 workers on an 18-core Mac.
`ChildTurnEnds` has about 4.6 million distinct states, `ChildTurnEnds-fixed` 1.7 million, and `ChildRelays` and its
fixed run under 300,000 each. `OUT=dir` keeps the logs: each failing rule's TLC output is in `$OUT/<Model>.<Rule>/tlc.out`.

**Read every result with the pstack `/statechart` skill.** Give it the spec,
its `.cfg`, and the view module beside it (`ChildTurnEnds-view.ts`,
`ChildRelays-view.ts`), which labels the states and steps in the user's words.
Add a label there for any new action. The models are larger than its chart
budget, so it prints each broken rule as its shortest path in plain words.
Use that path in the report to the user, but take the verdict from `check.sh`.

## Known findings (the baseline in `expected.txt`)

Three rules fail on the code at the sync commit. Every path below was walked
step by step against the code. None was replayed in a running server. To get
one finding's own shortest path, narrow the bounds as each entry says
(`/statechart` on a scratch copy). Otherwise TLC reports only the shortest
path for each rule.

1. **`NoStaleHalt`: a halt mark set after the turn it meant to cut has ended
   swallows the next real turn end.** `halting` (notices.rs:805) reads
   `is_idle` and only then calls `halt`, which stamps `now_ms()`. `take_halt`
   (:148) clears the mark only on a turn end with `at >= since`. If the
   child ends its turn between the idle check and the stamp, the mark
   outlives that turn. Then the interrupt finds the child idle and does
   nothing, and the next turn end, which the spawner never cut, is taken as
   cut and swallowed. That next turn is often the one the spawner's own
   interrupting message opens (spawn.rs:490). Path (`Halters = {"spawner"}`,
   no lag, restart or wait): a turn runs, `send_message` with interrupt calls
   `halting` and sees it working, the turn ends on its own, the spawner's
   message opens the next turn, `halt` stamps, that turn ends, and the worker
   drops its end as cut. Only an exit lifecycle or another idle
   `working: false` revision clears the mark.
2. **`NoStaleHalt`: a lag that drops the cut turn's end leaves the mark for
   the next turn end.** `resync` (:435) lets missed turn ends go but keeps
   `halted`. Path (spawner only, and a turn that cannot end between check
   and stamp): the mark is set, the cut turn ends, another turn runs and
   ends, the worker lags past the cut turn's events, and the next turn end
   is swallowed.
3. **`NoStaleHalt`: the Lead halting a grandchild silences the turn end its
   own spawner was owed.** `halting` marks the child whoever calls it.
   `kill_session` and `interrupt_session` (dispatch.rs:1787, :1806) call it
   for any agent token, including a Lead killing or interrupting a
   descendant it did not spawn. The spawner did not cut that turn, yet it
   never hears that it ended. This is the shortest path on the shipped
   `.cfg`.
4. **`NoStaleHalt`: `WAIT_GRACE` covers a whole turn the wait never
   returned.** `awaited` (:188) treats a wait that returned idle within 3 s
   as covering any turn end. A turn that starts and ends inside that window
   is never noticed, and no wait returned it. Path (no halts, lag or
   restart): the spawner waits, the turn ends, the wait returns idle, a new
   short turn runs, and the worker skips its end as awaited.
5. **`NoCutNotice`: an interrupt or kill that lands after `halting` saw the
   child idle cuts a turn with no mark.** No mark is set, a message opens a
   turn, and then `sessions.interrupt` or `sessions.kill` cuts it. Or the
   second `is_idle` in `send_message` (spawn.rs:493) sees the new turn and
   interrupts it. The spawner then reads "finished its turn" for the turn
   it stopped. The harm is low: one extra notice.
6. **`RelayClosesWithAsk`: the ask ends before the spawner relays it, and
   nothing closes the relay question.** The ask's notice is delivered and the
   relay recorded (wake.rs:1343). The person answers in the child's own tab,
   or the child exits. `settle_relays` (:712) finds no open relay question
   (the spawner has not asked yet), so `tell_settled` queues an `AskSettled`
   notice. The spawner, still in the turn that read the ask, then asks the
   user with `relay:<child>`. Its session now waits on the user, and
   `caller_ready` (wake.rs:1129) holds the `AskSettled` notice until the
   spawner is idle. So the question stays open for an ask that no longer
   exists. Path (no restart): the child asks, the notice reaches the spawner,
   the person answers in the child's tab, the worker settles it with a
   notice, then the spawner asks the user.
7. **`RelayClosesWithAsk`: an ancestor's `halting` forgets the spawner's
   relays.** `halting` calls `forget_relays` (:806) on the assumption that
   the caller is the spawner, which "settles the child's asks itself". When
   the Lead kills or interrupts a grandchild, the relays its parent holds
   are dropped, the exit settles nothing, and a relay question the parent
   has open, or opens next, never closes. Path: shipped `.cfg` with
   `Halters = {"ancestor"}`, no restart, and the person's answer and the
   child's own exit disabled.
8. **`RelayClosesWithAsk`: after a restart, a relay question raised from the
   spawner's history never closes.** This is the shortest path on the
   shipped `.cfg`. The suspicion that an open `relay:<child>` question
   outlives a restart does not hold in that form: shutdown kills every
   session (runtime/mod.rs:754), and a question's source lives only in the
   live claude driver (claude/driver.rs:484). What does hold: `relayed` and
   `settled` are memory, so a spawner resumed with the ask's notice in its
   transcript may relay that dead ask to the user. Nothing then withdraws
   the question, because no relay is recorded.

Suggested fixes, which the `-fixed.cfg` runs model and pass:

- For 1 to 3 and 5: the interrupt or kill marks the turn it actually cuts,
  in the same step. For example, `sessions.interrupt`/`kill` return the cut
  turn's start (`turn_since`). `take_halt` matches that turn, and drops a
  mark for an earlier turn instead of applying it. Only the child's spawner
  marks.
- For 4: the grace covers only the turn end the wait handed over (record its
  `at`), not any turn end within 3 s.
- For 6 to 8: when a spawner session raises a question with source
  `relay:<child>` and the child has no live relay, withdraw it at once and
  mark the child's settles read. `halting` forgets relays only when the
  caller is the child's spawner. Otherwise the exit or interrupt settles
  them like any other ending.

When one of these is fixed in the code, change the model's code-mode actions
to match. Run `check.sh` and change that rule's line in `expected.txt` to
`PASS`.

## Does a change touch the verified code?

Run this from the repo root:

```sh
git diff --stat 88d257b2b66681381bafc339fae4f35afe287fd7 -- \
  crates/hyprlayer-core/src/runtime/agent_control/notices.rs \
  crates/hyprlayer-core/src/runtime/agent_control/wake.rs \
  crates/hyprlayer-core/src/runtime/agent_control/spawn.rs \
  crates/hyprlayer-core/src/runtime/agent_control/prompts.rs \
  crates/hyprlayer-server/src/dispatch.rs \
  crates/hyprlayer-core/src/runtime/sessions/forwarder.rs \
  crates/hyprlayer-core/src/runtime/sessions/goal_loop.rs \
  crates/hyprlayer-core/src/runtime/mod.rs \
  crates/hyprlayer-core/src/claude/driver.rs
```

Anything listed means: read the diff against the tables below. These changes
do not move the models: notice text and its parsing (`notice`,
`turn_end`, `session_ask`, `guard_from_notice_text`), PTY children
(`on_pty_signal`, `pty_ask`), `ended_turn`'s choice of reply, goal and
background-task suppression, and labels. These do: when a halt mark is
set, cleared or matched; what `awaited` counts; what `on_event` or `resync`
does with an event; when a relay is recorded, taken, put back or forgotten;
what `settle_relays` withdraws or notifies; the readiness a notice waits
for; and which callers run `halting`.

`ChildTurnEnds.tla`:

| Model action | Code (at the sync commit) |
|---|---|
| `StartTurn`, `HaltSend` (`Open`) | forwarder.rs `open_turn` :1285, then `announce_revision` :1356 (`working: true`, `at: now_ms()`) |
| `EndTurn`, `IdleCommit` | `handle_event_inner`'s `close_turn` :1114/:1300, the persist, then `announce_revision` (`working: false`); the actor answers `rev_state` only between events, so this is one step to `is_idle` |
| `HaltBegin` | `halting`, notices.rs:805 (`forget_relays`, then `is_idle`, goal_loop.rs:1804); callers dispatch.rs:1787 (`interrupt_session`), :1806 (`kill_session`), spawn.rs:490 (`send_message` with interrupt) |
| `HaltStamp` | `ChildNotices::halt`, notices.rs:143 (`now_ms()`) |
| `HaltAct` | `sessions.interrupt` (dispatch.rs:1791; spawn.rs:493–495 after a second `is_idle`) or `sessions.kill` (dispatch.rs:1811): an Exited event commits a `working: false` revision, then `SessionLifecycle` Killed (forwarder.rs `lifecycle_for` :1632) |
| `HaltSettle`, `HaltSend` | spawn.rs:496–500 (poll `is_idle` up to `INTERRUPT_SETTLE`), then the message is sent |
| `WaitStart`, `WaitReturn` | `wait_session`, spawn.rs:386 (`awaiting`, `returned(returned_idle(..))` :1723); `Awaiting::drop`, notices.rs:93 |
| `GraceEnds` | `awaited`'s prune after `WAIT_GRACE`, notices.rs:188 |
| `WorkerStep` | `spawn_worker` :344 → `on_event` :374: `Running`/`working: true` mark `working`; `working: false` runs `take_halt` :148 on every such revision, then `notice_turn_end` :477 (skipped while `awaited`) if the worker saw the turn running; end states run `drop_halt` :157 and `children.remove` |
| `Lag` | `RecvError::Lagged` → `resync` :435 (keeps live sessions' entries, lets missed turn ends go, keeps `halted`) |
| `Deliver` | wake.rs `Waiter::run` → `is_stale` → `NoticeGuard::SessionIdle` (notices.rs:259: dropped while `awaited`) |
| `Restart` | `HyprlayerRuntime::shutdown`, runtime/mod.rs:754 (tasks stopped, sessions killed); `ChildNotices` is memory |

`ChildRelays.tla`:

| Model action | Code (at the sync commit) |
|---|---|
| `Raise` | the child's `PermissionAsk`/`QuestionAsk` → `SessionLifecycle` Awaiting* (forwarder.rs `lifecycle_for` :1632) |
| `OwnTab` | the person answers in the child's tab; the resumed turn's events follow (`settles_last_ask`, forwarder.rs:1311) |
| `ExitChild` | the child exits; `SessionLifecycle` end state |
| `Halt` | `halting` → `forget_relays` → `ChildNotices::forget`, notices.rs:799/:138, then the kill or interrupt |
| `WorkerStep` | `spawn_worker` :362 (`settle_relays` for `relay_child`), then `on_event` → `notice_asks` :449 (`Child.noticed`) |
| `Lag` | `resync` :435 (`settle_relays` for every `relayed_children`, then `notice_asks` for each live session) |
| `Settle` (in the above) | `settle_relays` :712 → `settled` :660 → `take_relay` :114 → `tell_settled` :724 → `withdraw_relayed_questions` :756 or `settle` + an `AskSettled` notice |
| `DeliverAsk` | wake.rs `deliver` :1218: `is_stale` (`NoticeGuard::SessionPrompt`), `relaying` :1343, then the send; a session spawner is ready only when `Observed::Idle` (`caller_ready` :1129) |
| `PostSend` | wake.rs `relayed` :1350 → `settle_relays` |
| `DeliverSettled` | `NoticeGuard::AskSettled` (notices.rs:263, `unread_settle`), then `read_settle` |
| `RelayToUser` | the spawner's AskUserQuestion with `metadata.source = relay:<child>` (claude/driver.rs:484) |
| `UserAnswers`, `AnswerLands` | `answering`, notices.rs:836 (`take_relay`; on error `put_back`, `settle_relays`, and `read_settles` for `PromptAnswered`); callers prompts.rs:311, :355 |
| `TabClose` | dispatch.rs:1818 → `withdraw_relays`, notices.rs:814 (`forget` only if it answered a question) |
| `Restart` | runtime/mod.rs:754: both processes die with their ask and question; `relayed`, `settled`, `noticed` are memory |
| `CheckRelayQuestion` | none: the suggested fix (`Fixed = TRUE` only) |

Granularity: an action is one step only where the code makes it one. That
means a section under one of `ChildNotices`'s mutexes, one event through the
worker's loop, or one synchronous stretch between awaits. `halting`'s idle
check and its stamp are separate steps because the `is_idle` await sits
between them. The same goes for `answering`'s `take_relay` and its answer.
`settle_relays` per ask and `withdraw_relayed_questions` are folded into the
step that calls them. A spawner opening its question between the withdrawal's
read and its reply is the same outcome as finding 6.

## Bounds and what the models leave out

- `ChildTurnEnds`: 3 turns, 1 halting call (kill, interrupt or interrupting
  message, by the spawner or the Lead), 1 wait, 1 idle commit, 1 lag (dropping
  any prefix of the queue), 1 restart. `ChildRelays`: 2 asks, 1 halt, 1 tab
  close, 1 lag, 1 restart.
- The spawner is modeled as obeying what it is told. It relays an ask only
  after reading its notice, never one it learned ended, never one for a
  child it halted, and never one a tab-close withdrawal said not to relay
  again. It makes no tool call while its own question is open. A spawner
  that relays anyway is out of scope.
- Left out of both: PTY children (`on_pty_signal`, `NoticeGuard::PtyIdle`,
  `PtyAsking`), PTY spawners and codex or opencode spawners (their drivers
  report no question source, so nothing is ever withdrawn for them), and
  several children or spawners. Also: `send` failing at delivery
  (`keep_notice`), agent control turned off, and Lead switches (`successor`,
  `forward_to`). `LeadNotices.tla` covers held rows.
- Left out of `ChildTurnEnds`: `is_idle`'s `in_flight` count (a send not yet
  landed), `notice_turn_end`'s goal, background-task and empty-turn
  suppression, and `ended_turn` picking another turn's reply. Also the
  interrupt deadline in `send_message` sending mid-turn, and a kill racing a
  natural turn end (the interrupt kind covers that race). And a wait that
  times out or stalls just as the turn ends: it returns `Working` with the
  fresh reply, and the worker skipped the notice while the wait ran. That is
  a narrow, real gap the model does not check.
- Left out of `ChildRelays`: several asks open at once. With them a settle of
  one ask withdraws the question relaying another, since sources name only
  the child.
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
   then undo the break. Each of these breaks was confirmed to fail its rule:
   - `ChildTurnEnds.NoticeOnce`: `LET was == TRUE IN` in `WorkerStep` (the
     worker no longer requires having seen the turn running).
   - `ChildTurnEnds.NoCutNotice`, `NoStaleHalt`: they fail on the code itself
     (findings 1–5), and pass under `Fixed = TRUE`.
   - `ChildRelays.AskNoticeOnce`: drop `ask \notin noticed` from `fresh` in
     `WorkerStep`.
   - `ChildRelays.NoticeOnce`: `relayed |-> rel` instead of `rel \ {a}` in
     `Settle`'s notice branch (no `take_relay`, so the worker and the
     waiter's settle both tell).
   - `ChildRelays.NoEarlyWithdraw`: `LET done == rel IN` in `Settle` (settle
     without asking `settled()`).
   - `ChildRelays.RelayClosesWithAsk`: fails on the code (findings 6–8), and
     passes under `Fixed = TRUE`.
3. Run `check.sh`. Update `expected.txt` only for a rule whose verdict the
   change was meant to move, and say so in the PR.
4. Move the sync commit (the hash in the `git diff` command above and below)
   forward only after you have read the covered code at the new commit and
   confirmed the models describe it.

Last confirmed against: `88d257b2b66681381bafc339fae4f35afe287fd7`.
