---
name: verify-child-notices
description: Model-check, with klaw, how a spawned session child's notices come into existence for its spawner. A child's "finished its turn" notice must reach the spawner once, never for a turn the spawner cut short. A question the spawner relayed to the user (source `relay:<child>`) must close when the child's ask ends, and an ask its child exits or is cut with costs the spawner one notice. Use before merging a change to notices.rs (ChildNotices and its halt/take_halt, watch/unwatch, awaiting/awaited/returned/claim_turn/tell_turn/ChildTurn/drop_exited/children_told/line_up and Place, NoticeGuard::claim/told/heard_by, relay/take_relay/settle_relay/claim_ends/put_back/end_told/forget and its ends, owe_followup/owes_followup/hold_turn_end/followup_opened/closes_lost/settle_followup/followup_settled/drop_sent_followup and its continued; spawn_worker, on_child_event, on_event, resync, forget_closed_asks, notice_asks, notice_turn_end, turn_report, cut_asks, ask_end, settle_relays, settled, tell_settled, withdraw_relayed_questions, relay_questions, asks_over, withdraw_dead_relays, halting, session_spawner, hearer, cut, withdraw_relays, answering), leads.rs's lead_heir, wake.rs's notify_spawner_guarded, caller_ready, deliver, claimed, told, revive_with, keep_or_drop, keep_notice, last_try, forward_to, relaying or relayed, spawn.rs's send_message interrupt path, send_past_exit, past_exit or revive, wait_session, observe or the PTY kill and interrupt, dispatch.rs's interrupt_session, kill_session or withdraw_session_relays, sessions' interrupt_marking/kill_marking/SessionActors::cut, service.rs's send_first_turn/continue_first_turn or followup.rs, or the forwarder's Control::Cut, ActorState::cut, author_for, opens_turn, open_unprompted_turn, Unopened, close_turn or announce_revision (closed_turn). Also use whenever a spawner never hears a child's turn end, hears one twice, hears one it already got from wait_agent or prompt_and_wait, hears both "exited before its ask was answered" and "finished its turn" for one kill, or a relayed question stays open after the child's ask is gone.
---

# Verify child notices

Two models in
[`models/child_notices/`](../../../crates/hyprlayer-verify/src/models/child_notices/).
klaw checks every interleaving of their steps, up to the bounds in each model's
`checks()`. Both stop where a notice handed to
`notify_spawner_guarded` passes its guard and is sent; `ChildTurnEnds` also lets
that send fail. What happens to a Lead's held notice row after that is
`lead_notices.rs` in
[`verify-native-chat`](../verify-native-chat/SKILL.md). These are separate
models, not an extension of `LeadNotices`, for two reasons. Their state (halt
marks, waits, the worker's `children` map, relays) is disjoint from the held
rows'. And the product of the two state spaces would cost minutes per run
instead of seconds.

- `child_turn_ends.rs` (`ChildTurnEnds`) covers one session child, its spawner, and an ancestor
  (the Lead) that may also halt it. It models the child's actor opening and
  closing turns and broadcasting `SessionRevised` with the turn it closed
  (`closed_turn`), the notice worker (`on_event`, `take_halt`,
  `notice_turn_end`), and the cut. A cut is `AgentControlService::cut` for
  kill, interrupt and an interrupting message, and the actor marks the turn it
  cuts in the same step. It also models the spawner's waits (`awaiting`,
  `returned` with the last turn it handed, kept for the server's life), a broadcast lag with `resync`, a server restart,
  the `SessionIdle` guard at delivery, and a send that fails, whose notice is
  kept for the Lead's next launch.
- `child_relays.rs` (`ChildRelays`) covers one session child that asks one question at a time,
  its spawner (a claude session, whose driver reports a question's
  `metadata.source`), and an ancestor. It models `notice_asks`, the waiter's
  `relaying` and its settle after the send, which runs beside the worker
  (`settle_relay`'s take, then `tell_settled`'s withdrawal or `AskSettled`
  notice), the worker's own `settle_relays`, the spawner relaying the
  ask to the user, and the worker's `withdraw_dead_relays` of a relay question
  raised too late. It also models `answering`, `halting`'s forget, the
  tab-close `withdraw_relays`, the ask answered in the child's own tab, child
  exit, lag and restart. It also models the end of a turn that closes with the
  ask still open, from the child exiting, a kill or another agent's interrupt:
  `notice_turn_end`'s `cut_asks` and `claim_ends`, against the `ends` mark
  every `settle_relay` spends. Another agent's interrupt is two steps: the
  harness's withdrawal of the ask (a row of its own, `withdrawn: true` on
  `PermissionResolved` or `QuestionAnswered`), then the close of its turn.

The configs (`--configs` prints each one's constants and rules). A broken
variant sets `design` to what an earlier version of the code got wrong:

| Config | What it checks |
|---|---|
| `ChildTurnEnds` | The code, without waits (`max_waits: 0`). Every rule passes. |
| `ChildTurnEnds-waits` | The code with a wait. Every rule passes. |
| `ChildTurnEnds-followup` | The waits config with a first-turn follow-up (`owes_followup: true`). Every rule passes. |
| `ChildTurnEnds-now` | The waits config with a message the person sends the child now. Every rule passes. |
| `ChildTurnEnds-unlagged` | The now config without the lag. Every rule passes. |
| `ChildTurnEnds-revived` | The waits config, without the lag and the failed send, where the child may exit by itself and be started again by the same server. Every rule passes. |
| `ChildTurnEnds-recut` | The code with two cuts, without waits, the turn the child starts itself and the failed send. Every rule passes. |
| `ChildTurnEnds-nowfollowup` | The followup config with one, without the lag and the failed send. Every rule passes. |
| `ChildTurnEnds-unjoined` | The main config with one and `SendNowClosesTurn`, the code before finding 18 was fixed. A broken variant: `NoPartialNotice` fails. |
| `ChildTurnEnds-unheld` | The followup config, without the turn the child starts itself and the failed send, with `FirstTurnToldBeforeFollowup`, the code before finding 15 was fixed. A broken variant: `NoEarlyReport` fails. |
| `ChildTurnEnds-unseen` | The main config, without the failed send, with `HarnessTurnsUnseen`, the code before finding 16 was fixed. A broken variant: `NoStaleHalt` fails. |
| `ChildTurnEnds-unsent` | The waits config, without the turn the child starts itself, with `TurnToldBeforeItsSend`, the code before finding 17 was fixed. A broken variant: `NoStaleHalt` fails. |
| `ChildTurnEnds-expiry` | The waits config, without the turn the child starts itself and the failed send, with `HandedTurnsExpire`, the code before finding 14 was fixed. A broken variant: `NoWaitedNotice` fails. |
| `ChildTurnEnds-grace` | The same with `WaitCoversAnyTurnEnd`, the code before finding 4 was fixed. A broken variant: `NoStaleHalt` fails. |
| `ChildTurnEnds-old` | The same without the wait and with `MarksCutsByTime`, the code before findings 1–3 and 5 were fixed. A broken variant: it shows `NoCutNotice` and `NoStaleHalt` can fail. |
| `ChildRelays` | The code. Every rule passes. |
| `ChildRelays-one-ask` | The code with one ask and no halt. Every rule passes. |
| `ChildRelays-revived` | The code without the lag, where the child may exit and be started again by the same server. Every rule passes. |
| `ChildRelays-old` | `AnyHaltForgetsAndLateRelaysGoUnchecked`, the code before findings 6 and 7 were fixed. A broken variant: `RelayClosesWithAsk` and `EndNoticeOnce` fail. |
| `ChildRelays-settle` | `SettleMarkedOnlyByItsNotice`, the code before findings 9 and 10 were fixed. A broken variant: `NoticeOnce`, `NoEarlyWithdraw` and `EndNoticeOnce` fail. |
| `ChildRelays-end` | `TurnEndToldBesideSettle`, the code before finding 11 was fixed. A broken variant: `EndNoticeOnce` fails. |
| `ChildRelays-withdrawn` | `WithdrawalReadsAsAnswer`, the code before finding 12 was fixed. A broken variant: `EndNoticeOnce` fails. |
| `ChildRelays-refused` | `RefusedAnswerLeavesEndUnmarked`, the code before finding 13 was fixed. A broken variant: `NoticeOnce` and `EndNoticeOnce` fail. |

## The rules

| Rule | In one sentence | The harm when it breaks |
|---|---|---|
| `ChildTurnEnds.NoticeOnce` | The spawner reads each of the child's turn ends at most once. | The spawner acts twice on one report. |
| `ChildTurnEnds.NoCutNotice` | The spawner never reads "finished its turn" for a turn its own interrupt or kill cut short. | A notice that reads like a normal finish, for a turn the spawner stopped. |
| `ChildTurnEnds.NoStaleHalt` | Once everything settles, every turn end the spawner did not set out to cut has reached it exactly once. The exceptions: a wait that returned the child idle handed it over, a lag lost its event (`resync` lets those go by design), a restart cut it, the follow-up's or a send now's next turn carries its work on, or a failed follow-up let a newer turn's report reach the spawner first. | The spawner (often the Lead) never learns the child finished and waits on it forever. |
| `ChildTurnEnds.NoWaitedNotice` | A turn end a wait returned to the spawner is never noticed to it again, however late its queued notice comes due. | The spawner (often the Lead) reads a report it already acted on, at its own turn end, sometimes for a child it has since killed. |
| `ChildTurnEnds.NoPartialNotice` | A turn a send now cut is never noticed to the spawner while the next turn carries its work on. | You correct a running child, and its Lead reads half its work as its report. |
| `ChildTurnEnds.NoEarlyReport` | A first turn the server's follow-up continued is never noticed to the spawner, and no wait returns the child idle before the follow-up's turn ends. | A ship child reports its placeholder PR body as done, and the Lead acts on it before `/describe_pr` has run. |
| `ChildRelays.RelayClosesWithAsk` | Once everything settles, a question the spawner relayed to the user is open only while the child still asks. | The user is asked to answer for an ask that no longer exists, and the spawner's turn waits on them. |
| `ChildRelays.NoEarlyWithdraw` | A relay question is never withdrawn as "answered" or "exited" while its ask is still open. | The user's question disappears with a false reason, and the child's ask is left unanswered. |
| `ChildRelays.AskNoticeOnce` | The spawner reads each ask's notice at most once. | The spawner relays or answers one ask twice. |
| `ChildRelays.NoticeOnce` | The spawner learns at most once that a relayed ask ended without its answer. | Duplicate "drop that relay" notices. |
| `ChildRelays.EndNoticeOnce` | An ask that a close left open (the child exited or was killed, or another agent's interrupt cut it) reaches the spawner in one notice: the turn end and the settle never both tell it. | The spawner (often the Lead) spends two turns on one kill. |
| `*.TypeOK` | The variables stay in their domains. | None, it only guards the model. |

`RelayClosesWithAsk` is per child, not per ask. A question's source names the
child (`relayed_child()`), so the code cannot tell which of a child's asks a
question relays. `NoEarlyWithdraw` is per ask.

## Run it

From the repo root:

```sh
.claude/skills/verify-child-notices/check.sh
```

It runs on this machine, on half its threads (`HYPRLAYER_VERIFY_THREADS` sets another number).
It prints `PASS`/`FAIL` per rule, compares the list with `expected.txt` and exits non-zero when
they differ. A state where nothing can happen is an error, so `Done` marks the real end states.
The whole check takes about 8 s on 8 threads. `--only ChildRelays` runs the configs whose name
contains that text, and compares nothing.

Both models drop the values nothing reads again (`without_dead_values`). The largest saving is a
turn or an ask that is over: nothing can tell of it any more and it was told as due, so how it got
there no longer matters (`forget_turns_that_are_over`, `forget_asks_that_are_over`).
`ChildTurnEnds` also drops the clock and the stamps outside `-old`, a halt mark no later turn end
can match, who halted and how once the halt has acted, and an interrupt that was not the spawner's.
`--every-value` keeps them all. `--audit 300000` checks on that many states that dropping them
changes nothing: run it after a change to `without_dead_values` or to what a step reads. The
largest config, `ChildTurnEnds-now`, checks 3 million states; none takes much over 1 s on 8 threads.

**When a rule fails,** its shortest path is kept in
`target/verify/child-notices/<Config>.<Rule>.txt` (`--out DIR` moves it), in the user's words,
with each action and state. A failure `expected.txt` does not list is printed too. `say` and
`scene` in each model give the words: add a line there for any new action.

## Findings

Findings 1–8 come from the first version of these models, 9 and 10 from
splitting the waiter's settle into its take and its tell, 11 from
modeling the turn end of a close that leaves an ask open, 12 and 13 from
splitting an interrupt's withdrawal from the close of its turn, and 14 from a
live run (`NoWaitedNotice` was added for it). 1–18 are fixed in the code. Finding 8 is closed by 6's fix.
19–23 come from matching the models to the code again when they moved to klaw, and 24 from a second
cut in the fix of those. All are fixed. 19–23 had one cause: the worker reads events late, but took each as being about the child's
current turn and process. None was replayed in a running server.

1. **A halt mark set after its turn ended swallowed the next real turn end.**
   Fixed: the actor sets the mark as it cuts, and the mark names the cut
   turn's start (`turn_since`).
2. **A lag that dropped the cut turn's end left the mark for the next turn
   end.** Fixed: `take_halt` matches the mark against the closed turn
   (`closed_turn`). A later turn's end drops an earlier mark unspent.
3. **The Lead halting a grandchild silenced the turn end its spawner was
   owed.** Fixed: only the child's spawner marks (`halting` returns whether the
   caller is the spawner).
4. **`WAIT_GRACE` covered a whole turn the wait never returned.** `awaited`
   treated a wait that returned idle within 3 s as covering any turn end, so
   a turn that opened and ended inside that window was never noticed.
   The shortest path on `-grace`: the spawner waits, the wait returns the
   child idle, a message starts a turn, the turn ends, and the worker skips
   its end as awaited. Fixed: `Awaiting::returned` records the last turn the
   wait handed (`ChildTurn`: for a session the time it returned, compared
   with the opening of the turn a revision closed, `closed_turn`; for a
   terminal its turn count), and the grace covers only turns at or before it.
   `NoticeGuard::SessionIdle` carries its turn's opening for the check at
   delivery.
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
   `ChildRelays` passes with a restart. Outside the model, a spawner
   relaying from history an ask its child, resumed, raises again stays open
   as long as that ask does, which `RelayClosesWithAsk` allows. No automated
   test drives it in the code; a live verify-hyprlayer check does: with no
   relay or settle in memory and the child not live, the Lead's
   `relay:child` question is withdrawn as "exited".
9. **The waiter's settle and the worker's `withdraw_dead_relays` both told the
   spawner one ask ended.** The waiter took the relay, the spawner relayed the
   ask to the user, the worker found the question with no live relay and
   withdrew it, and the waiter's tell then marked the settle and sent its
   notice. The shortest path on `-settle`: the child exits, the waiter takes
   the relay, the spawner relays the ask, a resync withdraws the question,
   the tell's notice reaches the spawner. Fixed: `settle_relay` takes the
   relay and marks the settle in one step under the `relayed` lock, so the
   mark is the one token every path spends (`read_settle`, `read_settles`),
   and `tell_settled` does nothing once it is spent. It checks the mark with
   no await before its withdrawal.
10. **A late tell withdrew the relay of the child's next ask.** With the tell
    behind the child asking again and the spawner relaying that ask, the
    tell's withdrawal answered it, since sources name only the child
    (`-settle`'s `NoEarlyWithdraw`). Fixed: `tell_settled` withdraws only
    once `asks_over` finds the child no longer asking, as
    `withdraw_dead_relays` does; otherwise it sends the notice and watches
    the child.
11. **A child killed while asking cost its spawner two notices.** The
    closing revision's turn end sent "finished its turn with no reply", and
    the settle of the relayed ask sent "exited before its ask was answered".
    Nothing tied the two: the turn end never asked whether the turn closed an
    ask, and the settle ran for any child event. It happened for any kill
    or exit the spawner did not make (the person's stop, the Lead's kill of a
    grandchild, a crash, the child's own exit), and for another agent's
    interrupt of an ask the harness withdraws (claude's permission
    `withdrawn: true`, opencode's stop that drops the ask), where the settle
    also read the withdrawal as "answered in its own tab". The shortest
    path on `-end`: the child asks, the ask's notice reaches the spawner, the
    child exits, the worker settles the relay and sends the turn end too,
    and both notices reach the spawner. Fixed:
    `ChildNotices.ends` marks each ask whose end a path took on telling.
    `settle_relay` marks it with the take and gives no relay once it is
    marked. The turn end's `cut_asks` finds the asks its close left open,
    and `claim_ends` lets it tell them, in place of its reply and with the
    settle's words, only when no settle marked one. The claim marks the
    settle unread and the notice carries `AskSettled`, so a spawner that
    learned the end from its own failed answer (`PromptAnswered`) is not
    told again: the first model run of the fix found that path, another
    agent's interrupt landing while the spawner answered the relay. The
    second run found that `forget` must keep `ends`: a tab close that forgot
    an ask already told let the exit's turn end claim it again, and the claim
    revived the spent `AskSettled` notice.
    `settled` reads the
    ask's end from the log (`ask_end`): an Exited after it is the child
    gone, a TurnDone a cut, and a withdrawal waits for its turn's close.
12. **Another agent's interrupt of a claude or opencode ask cost its spawner
    two notices.** The log read the withdrawal as an answer. Claude cancels an
    open `AskUserQuestion` with `control_cancel_request`, and the driver logged
    that as `QuestionAnswered` with no author, the row a person's answer makes.
    A permission's cancel was logged withdrawn, but claude then writes the
    tool's rejection ("The user doesn't want to proceed…") before its
    `result`, and the deny outcome the driver logs after the withdrawal read
    as an answer too. Seen live on claude 2.1.345, for both kinds:
    `control_cancel_request`, the rejected `tool_result`, then
    `result: error_during_execution`. Opencode's stop closed both of its asks
    as answered (`PermissionResolved` with `withdrawn: false`, or
    `QuestionAnswered`). `ask_end` read each as answered, so the settle said
    "was answered in its own tab", `cut_asks` found no ask, and the turn end
    sent its reply too. The shortest path on `-withdrawn`: the child asks,
    the ask's notice reaches the spawner, another agent interrupts, the child
    exits, the settle reads the withdrawal as answered, the close sends
    "finished its turn", and both reach the spawner. Fixed:
    `QuestionAnswered` carries `withdrawn` (serde default, left out when
    false). Claude's cancel of a question and opencode's stop (`withdrawal`)
    set it, and `ask_end` reads it as it reads a withdrawn permission. A
    withdrawn question whose tool then runs (answered over Remote Control)
    gets a second `QuestionAnswered` with its outcome, as a permission does
    (`withdrawn_settle`); a rejected one gets none. `ask_end` keeps a
    withdrawn ask withdrawn through a deny outcome: an interrupt writes the
    rejection a deny over Remote Control does, so only a run proves an
    answer, and a Remote Control deny of a child's permission is told at its
    turn's close as a stop, in one notice. Codex has no such gap: its
    `serverRequest/resolved` comes after `turn/completed`, so the `TurnDone`
    has already closed the ask.
13. **A spawner whose answer was refused after an interrupt was told again
    when the turn closed.** The first run with 12's split found it, and it
    held for withdrawn permissions before 12: another agent interrupts while
    the spawner's relay question is open, the user answers it, the spawner's
    answer comes back `PromptAnswered` ("already answered or withdrawn"), and
    `answering` put the relay back with no mark, so the close's `claim_ends`
    told the end once more. Fixed: on `PromptAnswered`, `end_told` takes the
    ask's relay and marks its end. Taking the relay matters as well: the next
    run found that a spent relay left in `relayed` kept
    `withdraw_dead_relays` from closing a later relay question
    (`RelayClosesWithAsk`).
14. **A turn end a wait returned still reached the spawner at its own turn
    end.** Seen live with all four engines: the Lead waits on a child, gets
    its reply, and at the end of that same turn reads the child's "finished
    its turn" notice, sometimes after it killed the child. The notice is
    raised as the child's turn ends, then waits for the Lead to be idle, and
    `NoticeGuard::SessionIdle`/`PtyIdle` ask `awaited` again at delivery.
    `awaited` forgot a returned wait after `WAIT_GRACE` (3 s), so a notice
    due later than that passed its guard. The shortest path on `-expiry`:
    a turn ends, the spawner waits and the wait returns the child idle, the
    grace passes, and only then does the worker raise the turn's notice,
    which reaches the spawner. Fixed:
    `ChildNotices` keeps, per child and hearer, one mark: the newest turn
    that reached the hearer, by a wait that returned the child idle or by
    the turn's own notice (`Told::newest`). A notice is claimed
    (`NoticeGuard::claim` → `tell_turn`) right before it is sent, so a turn
    end is told once by whichever path comes first. One mark is enough
    because a child's line (`Place`) sends its notices oldest first; with
    delivery in any order `NoStaleHalt` fails, as a newer notice's mark
    drops an older one still queued. The mark outlives the child only until
    its line is empty: the worker drops an exited child's records once it has
    read every event, no notice of it is queued and no wait runs (finding 20). Pruned while a notice is still queued, `NoWaitedNotice`
    fails. A wait records the turn
    of the look that saw the child idle (`wait_session_until`'s stamp before
    `observe`, the PTY snapshot's count), not one taken after it returned, so
    a turn opened in between is not handed. A notice forwarded to a Lead's
    successor is checked against the successor (`heard_by`).
15. **A ship child reported its placeholder PR as done.** Seen live on every
    Lead-spawned ship agent: the server splits ship into two turns (the
    first opens the PR with a placeholder body, a follow-up turn runs
    `/describe_pr`), and the worker told the first turn's end as the
    child's report, so the Lead acted on it, often sending its own
    `/describe_pr`, before the description was written. A `wait_agent` in
    the gap could return the child idle with the same placeholder. The
    shortest path on `-unheld`: the first turn ends, the spawner's wait
    returns the child idle with that turn's reply, and only then is the
    follow-up sent; with no wait, the worker's notice for the first turn
    reaches the spawner the same way, as the E2E scenario
    `ship_reports_after_describe` shows on the code before the fix.
    Fixed: `send_first_turn` marks the child (`owe_followup`), the worker
    holds the first turn's end (`hold_turn_end`), and
    `continue_first_turn` settles the follow-up (`followup_settled`): a sent
    one spends the held end, and its own turn's end is the one report; an
    unsent one tells the held end. The first turn is told apart by order:
    the first close the worker reads after the debt is the first turn's,
    and a later one is told. A first fix compared the turn's opening time
    with a `now_ms()` stamp of the send; on a fast host both fell in one
    millisecond, so the first turn's end went out early. The model's
    stamps were strictly ordered, so it could not show that; the model now
    has no stamp. `observe` reads a child with a follow-up owed as working,
    and a sent follow-up stays owed until a turn opens after the first
    close (`followup_opened`): the harness echoes the follow-up, and so
    opens its turn, only after `send_app_turn` returns (`FollowupSend`,
    then `FollowupOpen`). A close before the send (a message from the
    spawner, or the follow-up's own turn ending before the settle) passes
    the hold: it is told and covers the held end (`excused`), and if it
    is cut the held end stays held. After a lag, `closes_lost` stops
    holding, since the first close may be among the lost events: the first
    turn's end may then come early (`hold_given_up` exempts it from
    `NoEarlyReport`), but it is never lost. The model assumes what the code
    does with no await in between: the follow-up task sees the first
    turn's end before another turn opens, and settles an unsent follow-up
    at once. `keeps_room_for_followup` also keeps a turn free for the
    follow-up, a bound of the model. A failed send that lets a newer turn's report reach the
    spawner first leaves the held end covered (`excused`), and a restart
    before the follow-up's turn opens cuts the first turn's end
    (`excused`).
16. **The end of a turn the child started itself was never told.** Seen live:
    when a claude child's background task lands after its turn ended, claude
    starts a turn with no message. The actor opened a turn only for a
    `UserMessage`, so that turn's `TurnDone` closed none (`closed_turn:
    None`) and the worker took it for an idle commit. The turn before it had
    sent nothing either, as its background task was open, so the spawner
    never heard the child finish. The shortest path on `-unseen`: a turn
    ends, the child starts one itself, it ends, and the worker skips it.
    Fixed: a top-level row (`opens_turn`) opens a turn no message did
    (`open_unprompted_turn`). A background subagent's rows and a late tool
    result open none, since they can follow a turn's end with no end of their
    own to come. Claude's `init` comes seconds before that row, and the
    actor reads as idle in between, so the spawner's cut in that gap waits
    (`Unopened`) and marks the turn the row opens. `agent_child_notices`
    shows the lost notice on the code before the fix.
17. **A turn end whose send to the Lead failed was dropped as already heard.**
    `deliver` claimed the notice (`NoticeGuard::claim`) before the send, and
    on an error `keep_or_drop` asked the same guard, which found the notice's
    own mark, so `keep_notice` never held it for the Lead's next launch. The
    likeliest failure is a Lead relaunched for its new rules, a new sandbox
    or a person's Restart before it takes the notice, when that relaunch
    fails; a harness that exits between the idle look and the send fails it
    too. The shortest path on `-unsent`: a turn ends, its notice's send
    begins, the send fails, and the notice is gone. Fixed: the turn is marked
    told (`NoticeGuard::told`) only once its notice was sent or kept, and the
    guard asked after a failure sees only what a wait handed over meanwhile.
    Keeping it without asking again fails `NoWaitedNotice`: a wait may return
    the child inside the send. Nothing else needs the earlier mark, as only
    the same child's later notices read it, and each waits for its place in
    the line. A terminal spawner still claims first: nothing is kept for one,
    and a paste refused at its Enter leaves the text in the agent's input.
    `agent_child_notices` shows the lost notice on the code before the fix.
18. **A turn cut by a send now was told as finished.** The person sends a
    running child a message now: the harness stops the turn and answers in the
    next. The first turn's end was told with its partial reply, a wait returned
    the child idle, and a ship child's `/describe_pr` was dropped. Fixed: the
    actor keeps the turn open (`ActorState.cut_short`) until the message opens the
    next one, a cut in between marks that one (`CutShort.on_cut`), and
    `await_followup` waits for the turn that ends the work. A message that opens
    no turn within `RESERVATION_TTL` makes the cut turn the end after all, for the
    follow-up too. `agent_child_notices` shows the early notice on the code before.

19. **The spawner was told twice of one ask.** A revision with `working: false` cleared every
    noticed ask, and `notice_asks` reads the asks open now, not the ask its event is about.
    Shortest path: the child asks, its turn is interrupted, it asks again in the next turn, and only
    then does the worker read the first ask's event. It notices the second ask, reads the first
    turn's close and forgets that, then reads the second ask's own event and notices it again.
    Fixed: a close or an exit forgets only the asks no longer open (`forget_closed_asks`). Ids are
    not kept for good, as antigravity's come from a count that starts over with its process.
20. **After a lag, a turn end a wait handed over was noticed anyway.** `resync` marked a child that
    was no longer live as gone, and its record was dropped while its last events were still queued.
    Fixed: an exit or a `resync` only puts the child in `Children.exited`, and `drop_exited` drops
    its records once the worker has read every event, no notice of it is queued and no wait runs.
    It looks at the queue with `awaited` locked: a wait hands a turn over after its close is
    broadcast, so an empty queue means no close is left that a record covers.
21. **After a lag, a dead child's queued turn end was dropped as never started.** `resync` dropped
    the worker's note that the child was working, and a close without one read as `StartUnseen`.
    Fixed: a revision that names its `closed_turn` is a turn end, whatever the worker saw before it,
    so the note is gone. A lag that loses only a turn's opening no longer loses its end either.
22. **A late exit event wiped the halt mark of the child's next life.** Fixed: an exit leaves the
    mark alone. It names its turn, so that turn's close spends it and a later one drops it. The mark
    of a turn whose close a lag lost stays until then.
23. **The same late exit marked the next life's record as gone.** Fixed with 20: at a late exit the
    next life's events are still queued, so its record stays.
24. **A second cut wiped the mark of the first.** `halted` held one turn per child. The
    spawner interrupted a turn, a message started the next and the spawner interrupted that too, all
    before the worker read the first close: it then found the second turn's mark and told the
    first turn as finished (`ChildTurnEnds-recut.NoCutNotice`). Fixed: `halted` holds a mark per
    cut turn, and a turn's close drops its own mark and any earlier one. A mark is left over only
    when a lag lost its turn's close and no later turn of the child closes in this server's life.
    That is harmless: it matches no other turn, it is one number per cut turn whose close was lost,
    and a restart clears it.

Known limit, in no model: if an engine reuses an ask's id after a restart while the worker is still
behind by that restart, `forget_closed_asks` takes the new ask for the old one and it is not told.

## Does a change touch the verified code?

Run this from the repo root:

```sh
cargo xtask verify diff child-notices 87f49a381bc118c624ed6641738a893a63b263ed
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
spawner (`session_spawner`'s `hearer`, through leads.rs `lead_heir`).

`child_turn_ends.rs`:

| Model action | Code (line numbers are older than the sync commit: go by the names) |
|---|---|
| `StartTurn`, `HaltSend` (`open_for_message`) | forwarder.rs `open_turn` :1313 (`turn_since`), then `announce_revision` :1403 (`working: true`, `closed_turn: None`) |
| `EndTurn`, `IdleCommit` | `handle_event_inner` reads `closed_turn` (`turn_started_at`, :1138) before `close_turn` :1347, then the persist and `announce_revision` (`working: false`). An idle commit (lapsed reservations, `release_reservation`) carries `closed_turn: None`. The actor answers `rev_state` only between events, so this is one step to `is_idle` |
| `SendNow`, `CutShort`, `GapExpires` | `SessionService::send` (`now`) and `send_queued_now` note `CutBy::SendNow`; the interrupted `TurnDone` it stamps sets `cut_short` in `handle_event_inner` and closes nothing; `open_turn` takes it, `close_turn` on an exit does too, and `expire_cut_short` closes it after `RESERVATION_TTL`. The last cause noted before the turn's end is the one it ends with, and a turn that completes as the send now arrives closes like any other (`EndTurn`) |
| `SelfStart`, `SelfOpen`, `SelfEmpty` | forwarder.rs `author_for`: an `Init` outside a turn sets `unopened`; the first row `opens_turn` accepts runs `open_unprompted_turn`, which marks the turn when a cut waited; `close_turn` drops `unopened` when no such row came. The driver holds our messages' echoes until that turn ends (`Inbox.busy`), so none opens a turn meanwhile. `SelfEmpty` is a turn that ends with no such row (an interrupt, or an empty turn): there is nothing to tell. `SelfEnd` is `HarnessTurnsUnseen` only |
| `HaltBegin` | `AgentControlService::cut`, notices.rs:1344: `halting` :1328 (is the caller the spawner, as `session_spawner` resolves it through `hearer`? forget its relays). Callers: dispatch.rs:1868 (`interrupt_session`), :1893 (`kill_session`), spawn.rs:501 (`send_message` with interrupt, after its own `is_idle`; an idle child gets only `halting`, :510) |
| `HaltStamp` | `MarksCutsByTime` only: the former `halting` stamped `now_ms()` after `is_idle` |
| `HaltAct` | `sessions.interrupt_marking`/`kill_marking` (service.rs:680, :709) → `SessionActors::cut` (sessions/mod.rs:290) → `Control::Cut` → `ActorState::cut` (forwarder.rs:1319): `turn_started_at`, then `on_cut` (`ChildNotices::halt`, notices.rs:268, the spawner only), then `driver.interrupt()` or `driver.kill()`, in one step. With no turn open but `unopened` set, `on_cut` waits there. A kill's Exited event commits a `working: false` revision with the closed turn, then `SessionLifecycle` Killed (`lifecycle_for` :1674) |
| `HaltSettle`, `HaltSend` | spawn.rs:503–508 (poll `is_idle` up to `INTERRUPT_SETTLE`), then the message is sent. An idle child is not polled: `HaltAct` goes straight to `HaltSend` and interrupts nothing, also when the harness runs a turn that has shown no row |
| `WaitStart`, `WaitReturn` | `wait_session`, spawn.rs:390 (`awaiting`, then `handed_over` :403, :1750, which calls `returned` with the `ChildTurn::Opened` stamped before the look that saw the child idle, `wait_session_until` :421, or nothing when the wait did not return it idle; a PTY wait, `wait_pty_agent` :1127, with its snapshot's turn count); `Awaiting::drop`, notices.rs:163 (`Told::tell`). A wait on a dead child returns it exited, also while a follow-up is owed (`observe`, spawn.rs:1324), and records nothing (`handed_over`, spawn.rs:1829): its outcome carries the last reply, and the turn's own notice may still come |
| `GraceEnds` | `HandedTurnsExpire` only: the former `awaited` pruned a returned wait after `WAIT_GRACE`. The code keeps `Told::newest` (`ChildTurn::covers`, `Told::reached`) |
| `drop_exited_record` (after `WorkerStep` and `Lag`), `OtherEvent` | `ChildNotices::drop_exited`, which `spawn_worker` runs after each event while `Children.exited` is not empty. `OtherEvent` is an event that is not this child's, read after its last notice was sent |
| `WorkerStep` | `spawn_worker` → `on_event`: on a `working: false` revision that closed a turn, `take_halt(closed_turn)`, then `notice_turn_end` (skipped while `awaited` covers the closed turn) unless it was cut. End states run `drop_sent_followup` and put the child in `Children.exited`. Each notice takes its place in the child's line (`line_up`) as it is raised. `last_seen` is `MarksCutsByTime` only |
| `Lag` | `RecvError::Lagged` → `resync` (lets missed turn ends go, puts children no longer live in `Children.exited`, keeps `halted` until a later turn's close drops it) |
| `SendStart` | wake.rs `Waiter::run` → `is_stale` → `NoticeGuard::SessionIdle` (dropped while `awaited` covers its turn), then `deliver`, which asks it again right before `SessionService::send`. Oldest first: each waits for the one before it (`Place::reached`, awaited in `run`). `TurnToldBeforeItsSend`: `deliver` claimed the turn here |
| `SendOk` | `send` returned `Ok` → `Waiter::told` → `NoticeGuard::told` → `ChildNotices::tell_turn`, raising `Told::newest` |
| `SendFail` | `send` (or `revive_with`'s `revive`) returned an error → `keep_or_drop`: `is_stale`, then `keep_notice` → `held::keep_for_relaunch` (for a Lead, and for any session while the server stops), then `told`. The first `session_not_found` from a harness on its way out is no `SendFail` unless it follows a `revive_with`: `run` takes the relay back, waits in `past_exit` and starts over from `caller_ready`, with `is_stale` and the seat read again, so in the model that send never began. A second one from the same driver, whose process hangs, is a `SendFail` (`give_up`) |
| `Relaunch` | held.rs `resend` on the Lead's next launch, or `recover_late_hold` when one is already live |
| `FollowupSees` | service.rs `converse` :2070 or `start_detached` :2114 → `await_followup` (followup.rs:37), which reads the first turn's `TurnDone` or the exit on its own receiver. It sends only after a turn that completed. After any other end, an exit or a lagged receiver, `continue_first_turn` (service.rs:2089) runs `followup_settled(false)` at once, which tells the first turn's end if it is held. Ship's `/describe_pr` and codex's phase two both go this way (`followup_for`) |
| `FollowupSend`, `FollowupOpen` | `send_followup` (service.rs:2254) → `send_app_turn`, which may fail on a live child as on a dead one; the harness echoes the follow-up, or a queued turn opens first, and the actor opens the follow-up's turn |
| `FollowupSettle` | `followup_settled` (notices.rs:1006) → `settle_followup` :447: a sent follow-up's first turn end is spent, or skipped when it comes; an unsent one's held end goes to `notice_turn_end` |
| `Restart` | `HyprlayerRuntime::shutdown`, runtime/mod.rs (tasks stopped, sessions killed); `ChildNotices` is memory. Before it, `land_stops` says the server is stopping (`server_stops`), lets the worker finish its queue, and `hand_on_all` waits for each `Waiter`'s `last_try`, which only holds a session's notice (`held::keep_across_restart`); the next server's sweep resumes the spawner for it, or keeps it if the spawner's last turn was stopped (`held_reads.rs` in verify-native-chat). The model may lose any of them (`excused`), as a crash does, and the turn ends a wait it killed would have handed over |
| `Exit` | the child exits by itself, a person stops it, or archiving it ends its idle harness (`end_idle_for_archive`, service.rs) (`-revived` only) |
| `Revive` | the child's process is started again: after a server restart by `wake_one` (sessions/wake.rs) or by a message to it (`revive_session`, spawn.rs:569); in the same server life by a message (`-revived` only) |

`child_relays.rs`:

| Model action | Code (line numbers are older than the sync commit: go by the names) |
|---|---|
| `Raise` | the child's `PermissionAsk`/`QuestionAsk` → `SessionLifecycle` Awaiting* (forwarder.rs `lifecycle_for` :1674) |
| `OwnTab` | the person answers in the child's tab; the resumed turn's events follow (`settles_last_ask`, forwarder.rs:1358) |
| `ExitChild` | the child exits; with an ask open, its Exited entry closes the turn (`ExitedAsking`); then `SessionLifecycle` end state |
| `Halt` | `halting`, notices.rs:1328: `ChildNotices::forget` (:263; it keeps `ends`) only when the caller is the spawner; then the kill or interrupt. Another caller's cut leaves no halt mark, so its closing revision reaches the turn end (`ExitedAsking`, `CutAsking`). An interrupt's withdrawal (`PermissionResolved` or `QuestionAnswered` with `withdrawn: true`) is a row of its own, and `ask_end`'s `Withdrawn` settles nothing until `CloseCut`. PTY: spawn.rs:1068, :1106 |
| `CloseCut` | the interrupted turn's `TurnDone` after the withdrawal row: `close_turn` and its closing revision (forwarder.rs :1347, :1403). Claude writes the withdrawal on `control_cancel_request` (claude/driver.rs; `withdrawn_settle` :800 gives a question whose tool then runs a second `QuestionAnswered` with its outcome), opencode on its stop (opencode/driver.rs `withdrawal` :672) |
| `WorkerStep` | `spawn_worker` :545 → `on_child_event` :576 (`settle_relays`, then `unwatch` → `withdraw_dead_relays` for a watched child), then `on_event` → `notice_asks` :677 (`Children.noticed`). For a closing revision, `notice_turn_end` :707 → `cut_asks` → `claim_ends`: the end notice only if no settle marked the ask in `ends`. A close whose withdrawn ask reads as answered (`Finished`, `ExitedFinished`) gives `cut_asks` no ask, so its end is a plain turn end A close or an exit also runs `forget_closed_asks` (`TurnClosed` is a close with nothing to tell) |
| `DeliverEnd` | the turn end's notice through `NoticeGuard::AskSettled` on the settle `claim_ends` marked unread, read on send (wake.rs `relayed`); `read_settles` (PromptAnswered, a dead relay's withdrawal) drops it |
| `DeliverReply` | a plain turn end's notice (`turn_report`'s last branch, notices.rs:1098) under its `SessionIdle` guard, which only a wait or a newer told turn drops, and this model has neither |
| `Lag` | `resync` :655 (`settle_relays` for every `relayed_children`, then `notice_asks` and `withdraw_dead_relays` for each live session) |
| `settle_relays` (in the above) | `settle_relays` :1122 → `settled` :1057 (`ask_end` :777 on the log first) → `settle_relay` :221 (take and mark `ends` and `settled`; nothing once `ends` holds the ask) → `tell_settled` :1136 → `relay_questions` :1255 and `RelayQuestions::withdraw` :1296, then `read_settle`, or an `AskSettled` notice. One step: the worker runs it in its own loop, through the same `settle_relay` and `tell_settled` as the waiter. The child asks one question at a time, so at most one relay is open (`TypeOK`) |
| `withdraw_dead_relays` (in the above and below) | `withdraw_dead_relays` :1214: the spawner's open questions whose source names a child (`relayed_child` :1178) with no live relay; `asks_over` :1190 still asking → `watch` :288, else withdraw and `read_settles` |
| `DeliverAsk` | wake.rs `deliver` :1229: `is_stale` (`NoticeGuard::SessionPrompt`), `relaying` :1375, then the send; a session spawner is ready only when `Observed::Idle` (`caller_ready` :1140) |
| `PostSend` | wake.rs `relayed` :1382 → `settle_relays` :1122 → `settled` and `settle_relay` :221 (the relay taken and the settle marked under the `relayed` lock) |
| `Tell` | `tell_settled` :1136, from the waiter: `relay_questions` and `asks_over` (awaits), then, with no await between, `unread_settle` (spent: return), `RelayQuestions::withdraw` and `read_settle`, or `watch` while the child asks again, or the `AskSettled` notice |
| `DeliverSettled` | `NoticeGuard::AskSettled` (notices.rs:424, `unread_settle`), then `read_settle` |
| `RelayToUser` | the spawner's AskUserQuestion with `metadata.source = relay:<child>` (claude/driver.rs:497, `question_source`) |
| `CheckRelayQuestion` | the worker reads the spawner's `SessionLifecycle` AwaitingQuestion (forwarder.rs emits one per `QuestionAsk`) → `on_event` → `withdraw_dead_relays` |
| `UserAnswers`, `SpawnerAnswers`, `AnswerLands`, `AnswerSettles`, `AnswerFails` | `answering`, notices.rs:1776, after the user answered the relay question or by the spawner itself: `take_relay`, then the answer. A refused one is `put_back` and `settle_relays` (`AnswerSettles`, then `Tell`), beside the worker, then `read_settles` and `end_told` (`AnswerFails`). A child that is gone refuses with `PromptAnswered` too (`gone`, prompts.rs:326, :346). Callers: `answer_session` (prompts.rs:310), a PTY screen prompt, a PTY ask its hook holds |
| `TabClose` | dispatch.rs:1908 → `withdraw_relays`, notices.rs:1359 (`forget` only if it answered a question) |
| `Restart` | `shutdown`, runtime/mod.rs:853 (`kill_all_blocking`, :881): both processes die with their ask and question; `relayed`, `settled`, `noticed`, `watched` are memory |
| `Revive` | as in `child_turn_ends.rs` |

What the models' fields stand for, where the name differs from the code's:

| Field | In the code |
|---|---|
| `ChildTurnEnds.working`, `cut_short`, `cut_short_cut` | the actor's `in_turn`, `ActorState.cut_short`, `CutShort.on_cut` |
| `unopened`, `unopened_cut` | `ActorState.unopened` (under `HarnessTurnsUnseen` until its end), `Unopened.on_cut` |
| `clock`, `Event.at` | `now_ms` as a counter: each stamp takes the next value. Only `MarksCutsByTime` reads it |
| `EventKind::Closed` | a revision with a `closed_turn`: the turn it closed, read before `close_turn` |
| `halt_marks` | `ChildNotices.halted` for the child. `halt_stamp` and `last_seen` are `MarksCutsByTime` only |
| `waiting`, `newest_told`, `record_ends` | `Told::live_waits`, `Told::newest`, `Told::gone` |
| `debt` | `ChildNotices.continued`. `first_close`: `Seen` once the worker read the first close since the debt, `Passed` once it read a later one before the send. `held`: the first turn, while its end is held |
| `followup_on_its_way` | the follow-up is handed to the harness, which has not echoed it |
| `pending`, `sending`, `kept` | turns whose notice is with `notify_spawner_guarded`, being sent, held for the next launch |
| `cut`, `handed`, `excused`, `continued`, `joined`, `hold_given_up`, `early_wait`, `heard_after_wait`, `sending_was_handed` | nothing: what the rules need to know of the past. `handed` holds the turns ended before a wait returned the child idle. `excused` holds those the spawner need not hear of: a halt of its own saw them running, a lag lost their opening or close, a restart lost them, a wait returned the child exited after them, or a newer end was told first |
| `ChildRelays.pending`, `sent`, `claims` | notices with `notify_spawner_guarded`; asks whose waiter sent the notice and has yet to run `relayed`; asks whose relay that waiter took and has yet to tell |
| `question`, `question_unread`, `watched` | the spawner's open question with source `relay:<child>`; the worker has not read its event yet; `ChildNotices.watched` holds the child |
| `answered`, `answering` | the ask the spawner's `answering` answers, how far it is, and whether its `take_relay` found the relay |
| `withdrawing`, `reads_as_answer` | the ask an interrupt withdrew whose turn has yet to close, and whether the log reads that as an answer |
| `closing` | the asks the queued closes left open, in the order of their events |
| `knows`, `not_to_relay` | what the spawner remembers: asks it was told of, asks it must not relay or answer (again) |

Granularity: an action is one step only where the code makes it one. That
means a section under one of `ChildNotices`'s mutexes, one event through the
worker's loop, one control through the session actor, or one synchronous
stretch between awaits. The cut is one step because the actor handles
`Control::Cut` between events: no turn can close or open between reading
`turn_started_at`, the mark, and the driver hearing the interrupt. The
same goes for `answering`'s `take_relay` and its answer, which are separate.
The worker's `settle_relays`, `withdraw_relayed_questions` and
`withdraw_dead_relays` are folded into the step that calls them, since the
worker runs them one after another. The waiter's settle runs beside the
worker, so it is two steps: the take (`PostSend`) and the tell (`Tell`). The
tell's awaits come before its mark check, and the check, the withdrawal and
the notice run with no await between them. `answering`'s settle also runs
beside the worker, so it has the same two steps (`AnswerSettles`, then `Tell`).

## Bounds and what the models leave out

- `ChildTurnEnds`: 3 turns, 1 cut (kill, interrupt or interrupting message, by
  the spawner or the Lead), 1 turn the child starts itself (none in the broken
  variants but `-unseen`), 1 wait (none in the main config, `-old`, `-unseen` and `-unjoined`), 1 send now (`-now`, `-unlagged`, `-nowfollowup`, `-unjoined`), 1 failed send (the main config, `-waits`, `-unlagged`, `-followup`, `-now`, `-unjoined` and `-unsent`), 1 idle commit, 1 lag (dropping any prefix of the queue), 1 restart,
  after which the child may be started again. `-revived` adds 1 exit and 1 start in the same server life, and drops the lag and the failed send;
  `-unlagged` drops the lag alone.
  `ChildRelays`: 2 asks, 1 halt, 1 tab close, 1 lag, 1 restart. `-one-ask` has 1 ask and no halt, `-revived` 1 more start and no lag.
- `keeps_room_for_followup` keeps the last of the 3 turns for the follow-up; the code does not.
- A turn a lag took an event of is excused from `NoStaleHalt` only when the lost event was its opening or its close.
- The spawner is modeled as obeying what it is told. It relays an ask only
  after reading its notice, never one it learned ended, never one for a
  child it halted, and never one a tab-close withdrawal said not to relay
  again. It makes no tool call while its own question is open. A spawner
  that relays anyway is out of scope.
- Left out of both: PTY children's notices (`on_pty_signal`,
  `NoticeGuard::PtyIdle`, `PtyAsking`), PTY spawners and codex or opencode
  spawners (their drivers report no question source, so nothing is ever
  withdrawn for them), and several children or spawners. Also: an ask's or a
  settle's send failing at delivery, a spawner that is no Lead (`keep_notice`
  keeps nothing for it while the server runs, so a failed send loses its notice), a wait that begins
  inside a send that lands (the spawner may then hear that turn from both),
  agent control turned off, and Lead switches
  (`successor`, `forward_to`, `heard_by`, and `hearer`'s `lead_heir`, which
  names who hears a child of a Lead that no longer sits and whom `halting`
  takes for its spawner; `tell_open_asks`, which tells a new Lead after a clear
  of the asks its agents still have open). `lead_notices.rs` covers held rows.
- `ChildRelays` delivers a child's notices in any order. The code sends them
  oldest first (`Place`), one of the orders the model allows, so a pass there
  covers the code; `ChildTurnEnds` keeps the order, since its one newest mark
  depends on it.
- Left out of `ChildTurnEnds`: `is_idle`'s `in_flight` count (a send not yet
  landed), `notice_turn_end`'s goal, background-task and empty-turn
  suppression, and `ended_turn` picking another turn's reply. Also the
  interrupt deadline in `send_message` sending mid-turn, a turn closed by a
  `SessionReset` (no closing revision, so no notice), and a wait that times
  out or stalls just as the turn ends.
- Left out of `ChildRelays`: several asks open at once. With them a settle
  of one ask withdraws the question relaying another, since sources name only
  the child. Also a withdrawn ask whose tool then runs (answered over
  Remote Control), which `ask_end` reads as answered.
- A PASS covers these bounds only.

## Real bug or modeling error?

For each FAIL, take its path
(`target/verify/child-notices/<Config>.<Rule>.txt`) and walk it action by action through the code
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
   on purpose, see it reported (`check.sh --only ChildTurnEnds` or
   `--only ChildRelays`), then undo the break. If the break or your change makes a
   step read a value `without_dead_values` drops, run it with `--every-value`, and change
   `without_dead_values` to match. Each of these breaks was confirmed to fail its rule in
   a config that passes it on the current code:
   - `ChildTurnEnds.NoticeOnce`: drop `closes` from `ends` in `read_idle_revision` (any
     `working: false` revision is a turn end).
   - `ChildTurnEnds.NoCutNotice`: `has_turn_to_mark = false` in `act_on_halt` (the
     cut sets no mark). The break above fails it too.
   - `ChildTurnEnds.NoCutNotice`, a turn the child started itself: drop
     `self.unopened_cut |= …` from `act_on_halt`'s interrupt branch (a cut before that
     turn's first row is forgotten).
   - `ChildTurnEnds.NoStaleHalt`: `self.halt_marks.iter().any(|marked| marked <= event.turn)` in place of
     `self.halt_marks.has(event.turn)` in `is_cut` (a mark spent on a later turn; run it with `--every-value`), or
     `else if has_turn_to_mark { self.halt_marks.insert(self.turn) }` after `mark_halt` in
     `act_on_halt` (the Lead's cut marks too; it must not call `mark_halt`, which also
     records that the spawner meant the cut).
   - `ChildTurnEnds.NoStaleHalt`: `self.pending.max()` in `start_send` (notices out of
     order, so one newest mark drops an older queued one).
   - `ChildTurnEnds.NoPartialNotice`: `-unjoined` as it stands.
   - `ChildTurnEnds.NoWaitedNotice`: drop `!self.has_open_line()` from
     `may_drop_record` (the record goes while a notice is still queued), or `self.events.is_empty()`
     (it goes with a close still to read, findings 20 and 23), or the `is_told` check
     from `fail_send` (a failed send's notice is kept without asking the guard again).
   - `ChildTurnEnds.NoCutNotice` on `-revived`: `self.halt_marks = Set::EMPTY` for every design on an
     `Exited` in `worker_step` (finding 22). On `-recut`: `self.halt_marks = Set::of(&[self.turn])` in
     `mark_halt` (one mark per child, finding 24).
   - `ChildTurnEnds.NoStaleHalt`: `saw_it_run` for every design in `read_idle_revision` (finding 21).
   - `ChildRelays.AskNoticeOnce`: drop `!self.noticed.has(self.ask)` from `notice_ask`, or empty
     `noticed` in `forget_closed_asks` (finding 19). Emptying it only on an exit fails on `-revived`.
   - `ChildRelays.NoticeOnce`, the waiter's settle: `if false` in place of
     `if !unchecked && !self.settled.has(ask)` in `tell` (a tell whose settle
     was spent still withdraws).
   - `ChildRelays.RelayClosesWithAsk`: drop `self.relayed = self.relayed.minus(done)` from
     `take_settled_relays` (`settle_relay` leaves the relay in place). It fails in every config
     (`-old` fails it as it stands), and `NoticeOnce` on `-end`: elsewhere the `ends` mark stops the second settle, but a relay
     left behind keeps `withdraw_dead_relays` from closing the next question. Also `self.relayed` in
     place of `self.settled_relays()` there (settle without asking `settled()`), or drop
     `self.relayed.remove(self.answered)` from `answer_fails` (`end_told` leaves the relay).
   - `ChildRelays.NoEarlyWithdraw`: `self.question != NO_ASK` alone in `tell` (no `asks_over`
     before the tell's withdrawal).
   - `ChildTurnEnds.NoStaleHalt`: `return` alone in `return_wait`'s branch for a dead child shows that
     a wait which returned the child exited is what tells the turn end the worker skipped for it.
   - `ChildRelays.EndNoticeOnce`: `else` in place of `else if !self.ends.has(ask)` in
     `notice_close` (the turn end claims an ask a settle took on), or `if true` in place
     of `if unread || …` in `DeliverEnd` (the end notice keeps the turn end's
     `SessionIdle` guard). `settle_relay`'s own check of `ends`
     (`done.minus(self.ends)` in `take_settled_relays`) fails no rule, though the
     model does reach a relay whose end is already marked: a refused answer puts its relay back
     (notices.rs:1788). In the code the ask can also end between `is_stale`'s answer and `relaying`
     (wake.rs:1346, :1354), which is one step in the model. By reading, the check is redundant in both:
     the second notice shares the one unread mark (`settled`) with the first and stands behind it in
     the child's line, so reading the first makes the second stale. It would matter if a settle got a
     mark of its own, or if notices left their line. Marking `ends` there is needed: `claim_ends` reads it.
   - `ChildRelays.RelayClosesWithAsk`: `question_unread = false` in `RelayToUser`
     (no `withdraw_dead_relays`), drop `self.watched = true` from
     `withdraw_dead_relays`'s asking branch (no watch), or `if true` around
     `forget_relays` in `halt` (any caller forgets).
   The `-old` configs fail `NoCutNotice`, `NoStaleHalt` and
   `RelayClosesWithAsk` as they stand, `ChildTurnEnds-grace` fails
   `NoStaleHalt`, `ChildTurnEnds-unsent` fails `NoStaleHalt`, `ChildTurnEnds-expiry` fails `NoWaitedNotice`, `ChildRelays-settle` fails `NoticeOnce` and
   `NoEarlyWithdraw`, and `ChildRelays-end` fails `EndNoticeOnce`. The
   `-old` and `-settle` configs fail `EndNoticeOnce` too, through their own
   faults: in `-old` the ancestor's halt forgot the relay (finding 7), so the
   spawner's failed answer and the turn end both told the ask's end; in
   `-settle` it is finding 9's double tell.
3. Run `check.sh`. Update `expected.txt` only for a rule whose verdict the
   change was meant to move, and say so in the PR.
4. Move the sync commit (the hash in the `verify diff` command above and below)
   forward only after you have read the covered code at the new commit and
   confirmed the models describe it.

Last confirmed against: `87f49a381bc118c624ed6641738a893a63b263ed`.
