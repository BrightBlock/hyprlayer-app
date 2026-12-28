---
name: verify-child-notices
description: Model-check, with TLA+, how a spawned session child's notices come into existence for its spawner. A child's "finished its turn" notice must reach the spawner once, never for a turn the spawner cut short. A question the spawner relayed to the user (source `relay:<child>`) must close when the child's ask ends, and an ask its child exits or is cut with costs the spawner one notice. Use before merging a change to notices.rs (ChildNotices and its halt/take_halt/drop_halt, watch/unwatch, awaiting/awaited/returned/claim_turn/tell_turn/ChildTurn/child_gone/keep_children/line_up and Place, NoticeGuard::claim/told/heard_by, relay/take_relay/settle_relay/claim_ends/put_back/end_told/forget and its ends, owe_followup/owes_followup/hold_turn_end/followup_opened/closes_lost/settle_followup/followup_settled and its continued; spawn_worker, on_child_event, on_event, resync, notice_asks, notice_turn_end, turn_report, cut_asks, ask_end, settle_relays, settled, tell_settled, withdraw_relayed_questions, relay_questions, asks_over, withdraw_dead_relays, halting, session_spawner, hearer, cut, withdraw_relays, answering), leads.rs's lead_heir, wake.rs's notify_spawner_guarded, caller_ready, deliver, claimed, told, revive_with, keep_or_drop, keep_notice, last_try, forward_to, relaying or relayed, spawn.rs's send_message interrupt path, send_past_exit, past_exit or revive, wait_session, observe or the PTY kill and interrupt, dispatch.rs's interrupt_session, kill_session or withdraw_session_relays, sessions' interrupt_marking/kill_marking/SessionActors::cut, service.rs's send_first_turn/continue_first_turn or followup.rs, or the forwarder's Control::Cut, ActorState::cut, author_for, opens_turn, open_unprompted_turn, Unopened, close_turn or announce_revision (closed_turn). Also use whenever a spawner never hears a child's turn end, hears one twice, hears one it already got from wait_agent or prompt_and_wait, hears both "exited before its ask was answered" and "finished its turn" for one kill, or a relayed question stays open after the child's ask is gone.
---

# Verify child notices

Two TLA+ models, each checked by TLC over every interleaving of its steps, up
to the bounds in its `.cfg`. Both stop where a notice handed to
`notify_spawner_guarded` passes its guard and is sent; `ChildTurnEnds` also lets
that send fail. What happens to a Lead's held notice row after that is
`LeadNotices.tla` in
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
  `returned` with the last turn it handed, kept for the server's life), a broadcast lag with `resync`, a server restart,
  the `SessionIdle` guard at delivery, and a send that fails, whose notice is
  kept for the Lead's next launch.
- `ChildRelays.tla` covers one session child that asks one question at a time,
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

The configs:

| Config | What it checks |
|---|---|
| `ChildTurnEnds.cfg` | The code, without waits (`MaxWaits = 0`). Every rule passes. |
| `ChildTurnEnds-waits.cfg` | The code with a wait. Every rule passes. |
| `ChildTurnEnds-followup.cfg` | The waits config with a first-turn follow-up (`Followup = TRUE`). Every rule passes. |
| `ChildTurnEnds-now.cfg` | The waits config with a message the person sends the child now. Every rule passes. |
| `ChildTurnEnds-nowfollowup.cfg` | The followup config with one, without the lag and the failed send. Every rule passes. |
| `ChildTurnEnds-unjoined.cfg` | The main config with one and `OldNow = TRUE`, the code before finding 18 was fixed. A broken variant: `NoPartialNotice` fails. |
| `ChildTurnEnds-unheld.cfg` | The same with `OldFollowup = TRUE`, the code before finding 15 was fixed. A broken variant: `NoEarlyReport` fails. |
| `ChildTurnEnds-unseen.cfg` | The main config with `OldSelf = TRUE`, the code before finding 16 was fixed. A broken variant: `NoStaleHalt` fails. |
| `ChildTurnEnds-unsent.cfg` | The waits config with `OldClaim = TRUE`, the code before finding 17 was fixed. A broken variant: `NoStaleHalt` fails. |
| `ChildTurnEnds-expiry.cfg` | The waits config with `OldExpiry = TRUE`, the code before finding 14 was fixed. A broken variant: `NoWaitedNotice` fails. |
| `ChildTurnEnds-grace.cfg` | The same with `OldGrace = TRUE`, the code before finding 4 was fixed. A broken variant: `NoStaleHalt` fails. |
| `ChildTurnEnds-old.cfg` | `Old = TRUE`, the code before findings 1–3 and 5 were fixed. A broken variant: it shows `NoCutNotice` and `NoStaleHalt` can fail. |
| `ChildRelays.cfg` | The code. Every rule passes. |
| `ChildRelays-old.cfg` | `Old = TRUE`, the code before findings 6 and 7 were fixed. A broken variant: `RelayClosesWithAsk` fails. |
| `ChildRelays-settle.cfg` | `OldSettle = TRUE`, the code before findings 9 and 10 were fixed. A broken variant: `NoticeOnce` and `NoEarlyWithdraw` fail. |
| `ChildRelays-end.cfg` | `OldEnd = TRUE`, the code before finding 11 was fixed. A broken variant: `EndNoticeOnce` fails. |
| `ChildRelays-withdrawn.cfg` | `OldWithdrawn = TRUE`, the code before finding 12 was fixed. A broken variant: `EndNoticeOnce` fails. |
| `ChildRelays-refused.cfg` | `OldRefused = TRUE`, the code before finding 13 was fixed. A broken variant: `NoticeOnce` and `EndNoticeOnce` fail. |

## The rules

| Rule | In one sentence | The harm when it breaks |
|---|---|---|
| `ChildTurnEnds.NoticeOnce` | The spawner reads each of the child's turn ends at most once. | The spawner acts twice on one report. |
| `ChildTurnEnds.NoCutNotice` | The spawner never reads "finished its turn" for a turn its own interrupt or kill cut short. | A notice that reads like a normal finish, for a turn the spawner stopped. |
| `ChildTurnEnds.NoStaleHalt` | Once everything settles, every turn end the spawner did not set out to cut has reached it exactly once. The exceptions: a wait that returned the child idle handed it over, a lag lost its event (`resync` lets those go by design), or a restart cut it. | The spawner (often the Lead) never learns the child finished and waits on it forever. |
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

It runs TLC on the Linux test host (`HL_LINUX_HOST`) through [`tlc.sh`](../tlc.sh), with 16 workers and a 24g heap.
`TLC_HOST=local` runs it on this machine, and `TLC_HOST=<host>` runs it on another Linux host. `tlc.sh`'s remote mode
needs `setsid`, so it cannot target a Mac. To use the Mac, copy `.claude/skills/` there and run `check.sh` with
`TLC_HOST=local`. Only one TLC job may run per host at a time across all agents, so check
`pgrep -af tla2tools` there first and wait for any run to finish. The host needs `java` (11+) and `mise`. TLC 1.7.4
is installed through mise and pinned by checksum (set `TLA2TOOLS=/path/tla2tools.jar` to skip mise). Each rule runs
with `TLC_WORKERS` threads (default a quarter of the cores, at least 2) and a `TLC_HEAP` heap (default `6g`). It prints
`PASS`/`FAIL` per rule, compares the list with `expected.txt` and exits non-zero when they differ. TLC's deadlock
check is on, so `Done` marks the real end states. The whole check took about 95 s with 16 workers on the Linux test host.
`ChildTurnEnds-followup` has about 18.5 million distinct states, `-waits` 11.1 million, `-unheld` 4.2 million, `-unsent` 2.2 million,
`-grace` 1.4 million, `ChildTurnEnds` 1.5 million, `ChildTurnEnds-old` 580,000, and `ChildRelays` 863,000, `-end` 1.2 million, `-old` 540,000, `-withdrawn` 1.45 million
and `-refused` 940,000 (the largest clean run of each config; a failing rule's run stops early). `OUT=dir` keeps the logs: each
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

Findings 1–8 come from the first version of these models, 9 and 10 from
splitting the waiter's settle into its take and its tell, 11 from
modeling the turn end of a close that leaves an ask open, 12 and 13 from
splitting an interrupt's withdrawal from the close of its turn, and 14 from a
live run (`NoWaitedNotice` was added for it). All are fixed in the code. Finding 8 is closed by 6's fix.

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
   `/statechart` path on `-grace`: the spawner waits, the wait returns the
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
   `ChildRelays.cfg` passes with a restart. Outside the model, a spawner
   relaying from history an ask its child, resumed, raises again stays open
   as long as that ask does, which `RelayClosesWithAsk` allows. No automated
   test drives it in the code; a live verify-hyprlayer check does: with no
   relay or settle in memory and the child not live, the Lead's
   `relay:child` question is withdrawn as "exited".
9. **The waiter's settle and the worker's `withdraw_dead_relays` both told the
   spawner one ask ended.** The waiter took the relay, the spawner relayed the
   ask to the user, the worker found the question with no live relay and
   withdrew it, and the waiter's tell then marked the settle and sent its
   notice. `/statechart` path on `-settle`: the child exits, the waiter takes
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
    also read the withdrawal as "answered in its own tab". TLC's shortest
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
    sent its reply too. TLC's shortest path on `-withdrawn`: the child asks,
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
    due later than that passed its guard. TLC's shortest path on `-expiry`:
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
    its line is empty: the worker marks the child gone on its end
    (`child_gone`, or `keep_children` after a lag), and `ChildNotices::lock`
    drops a gone child's entries once no notice of it is queued and no wait
    runs (`Prune`). Pruned while a notice is still queued, `NoWaitedNotice`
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
    the gap could return the child idle with the same placeholder. TLC's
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
    the hold: it is told and covers the held end (`superseded`), and if it
    is cut the held end stays held. After a lag, `closes_lost` stops
    holding, since the first close may be among the lost events: the first
    turn's end may then come early (`blind` exempts it from
    `NoEarlyReport`), but it is never lost. The model assumes what the code
    does with no await in between: the follow-up task sees the first
    turn's end before another turn opens, and settles an unsent follow-up
    at once. `Open` also keeps a turn free for the follow-up, a bound of
    the model. A failed send that lets a newer turn's report reach the
    spawner first leaves the held end covered (`superseded`), and a restart
    before the follow-up's turn opens cuts the first turn's end
    (`byRestart`).
16. **The end of a turn the child started itself was never told.** Seen live:
    when a claude child's background task lands after its turn ended, claude
    starts a turn with no message. The actor opened a turn only for a
    `UserMessage`, so that turn's `TurnDone` closed none (`closed_turn:
    None`) and the worker took it for an idle commit. The turn before it had
    sent nothing either, as its background task was open, so the spawner
    never heard the child finish. TLC's shortest path on `-unseen`: a turn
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
    too. TLC's shortest path on `-unsent`: a turn ends, its notice's send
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

## Does a change touch the verified code?

Run this from the repo root:

```sh
git diff --stat 49f66af266b42c1e08985eb88a2994e3e8208c75 -- \
  crates/hyprlayer-core/src/runtime/agent_control/notices.rs \
  crates/hyprlayer-core/src/runtime/agent_control/wake.rs \
  crates/hyprlayer-core/src/runtime/agent_control/spawn.rs \
  crates/hyprlayer-core/src/runtime/agent_control/prompts.rs \
  crates/hyprlayer-core/src/runtime/agent_control/leads.rs \
  crates/hyprlayer-server/src/dispatch.rs \
  crates/hyprlayer-core/src/runtime/sessions/forwarder.rs \
  crates/hyprlayer-core/src/runtime/sessions/mod.rs \
  crates/hyprlayer-core/src/runtime/sessions/service.rs \
  crates/hyprlayer-core/src/runtime/sessions/followup.rs \
  crates/hyprlayer-core/src/runtime/sessions/goal_loop.rs \
  crates/hyprlayer-core/src/runtime/mod.rs \
  crates/hyprlayer-core/src/claude/driver.rs \
  crates/hyprlayer-core/src/opencode/driver.rs \
  crates/hyprlayer-models/src/session.rs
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

`ChildTurnEnds.tla`:

| Model action | Code (at the sync commit) |
|---|---|
| `StartTurn`, `HaltSend` (`Open`) | forwarder.rs `open_turn` :1313 (`turn_since`), then `announce_revision` :1403 (`working: true`, `closed_turn: None`) |
| `EndTurn`, `IdleCommit` | `handle_event_inner` reads `closed_turn` (`turn_started_at`, :1138) before `close_turn` :1347, then the persist and `announce_revision` (`working: false`). An idle commit (lapsed reservations, `release_reservation`) carries `closed_turn: None`. The actor answers `rev_state` only between events, so this is one step to `is_idle` |
| `SendNow`, `CutShort`, `GapExpires` | `SessionService::send` (`now`) and `send_queued_now` note `CutBy::SendNow`; the interrupted `TurnDone` it stamps sets `cut_short` in `handle_event_inner` and closes nothing; `open_turn` takes it, `close_turn` on an exit does too, and `expire_cut_short` closes it after `RESERVATION_TTL` |
| `SelfStart`, `SelfOpen`, `SelfEmpty` | forwarder.rs `author_for`: an `Init` outside a turn sets `unopened`; the first row `opens_turn` accepts runs `open_unprompted_turn`, which marks the turn when a cut waited; `close_turn` drops `unopened` when no such row came. `SelfEnd` is `OldSelf` only |
| `HaltBegin` | `AgentControlService::cut`, notices.rs:1344: `halting` :1328 (is the caller the spawner, as `session_spawner` resolves it through `hearer`? forget its relays). Callers: dispatch.rs:1868 (`interrupt_session`), :1893 (`kill_session`), spawn.rs:501 (`send_message` with interrupt, after its own `is_idle`; an idle child gets only `halting`, :510) |
| `HaltStamp` | `Old` only: the former `halting` stamped `now_ms()` after `is_idle` |
| `HaltAct` | `sessions.interrupt_marking`/`kill_marking` (service.rs:680, :709) → `SessionActors::cut` (sessions/mod.rs:290) → `Control::Cut` → `ActorState::cut` (forwarder.rs:1319): `turn_started_at`, then `on_cut` (`ChildNotices::halt`, notices.rs:268, the spawner only), then `driver.interrupt()` or `driver.kill()`, in one step. With no turn open but `unopened` set, `on_cut` waits there. A kill's Exited event commits a `working: false` revision with the closed turn, then `SessionLifecycle` Killed (`lifecycle_for` :1674) |
| `HaltSettle`, `HaltSend` | spawn.rs:503–508 (poll `is_idle` up to `INTERRUPT_SETTLE`), then the message is sent |
| `WaitStart`, `WaitReturn` | `wait_session`, spawn.rs:390 (`awaiting`, then `handed_over` :403, :1750, which calls `returned` with the `ChildTurn::Opened` stamped before the look that saw the child idle, `wait_session_until` :421, or nothing when the wait did not return it idle; a PTY wait, `wait_pty_agent` :1127, with its snapshot's turn count); `Awaiting::drop`, notices.rs:163 (`Told::tell`) |
| `GraceEnds` | `OldExpiry` only: the former `awaited` pruned a returned wait after `WAIT_GRACE`. The code keeps `Told::newest` (`ChildTurn::covers`, `Told::reached`) |
| `Prune` | `ChildNotices::lock` (notices.rs:176)'s retain of `Told::spent`: a gone child (`child_gone` :184 on its end state or its `PtyAgentChanged` Exited, `keep_children` :191 in `resync`) with an empty line (`lines`) and no live wait |
| `WorkerStep` | `spawn_worker` :545 → `on_event` :583: `Running`/`working: true` mark `working`. On `working: false`: `take_halt(closed_turn)` :274, then `notice_turn_end` :707 (skipped while `awaited` covers the closed turn) if the worker saw the turn running, the revision closed a turn, and it was not cut. End states run `drop_halt` :296, `child_gone` and `children.remove`. Each notice takes its place in the child's line (`line_up` :199) as it is raised |
| `Lag` | `RecvError::Lagged` → `resync` :655 (keeps live sessions' entries, lets missed turn ends go, keeps `halted` until a later turn's close drops it) |
| `SendStart` | wake.rs `Waiter::run` → `is_stale` → `NoticeGuard::SessionIdle` (dropped while `awaited` covers its turn), then `deliver`, which asks it again right before `SessionService::send`. Oldest first: each waits for the one before it (`Place::reached`, awaited in `run`). `OldClaim`: `deliver` claimed the turn here |
| `SendOk` | `send` returned `Ok` → `Waiter::told` → `NoticeGuard::told` → `ChildNotices::tell_turn`, raising `Told::newest` |
| `SendFail` | `send` (or `revive_with`'s `revive`) returned an error → `keep_or_drop`: `is_stale`, then `keep_notice` → `held::keep_for_relaunch` (for a Lead, and for any session while the server stops), then `told`. The first `session_not_found` from a harness on its way out is no `SendFail` unless it follows a `revive_with`: `run` takes the relay back, waits in `past_exit` and starts over from `caller_ready`, with `is_stale` and the seat read again, so in the model that send never began. A second one from the same driver, whose process hangs, is a `SendFail` (`give_up`) |
| `Relaunch` | held.rs `resend` on the Lead's next launch, or `recover_late_hold` when one is already live |
| `Restart` | `HyprlayerRuntime::shutdown`, runtime/mod.rs (tasks stopped, sessions killed); `ChildNotices` is memory. Before it, `land_stops` says the server is stopping (`server_stops`), lets the worker finish its queue, and `hand_on_all` waits for each `Waiter`'s `last_try`, which only holds a session's notice (`held::keep_across_restart`); the next server's sweep resumes the spawner for it, or keeps it if the spawner's last turn was stopped (`HeldReads.tla` in verify-native-chat). The model may lose any of them (`byRestart`), as a crash does |

`ChildRelays.tla`:

| Model action | Code (at the sync commit) |
|---|---|
| `Raise` | the child's `PermissionAsk`/`QuestionAsk` → `SessionLifecycle` Awaiting* (forwarder.rs `lifecycle_for` :1674) |
| `OwnTab` | the person answers in the child's tab; the resumed turn's events follow (`settles_last_ask`, forwarder.rs:1358) |
| `ExitChild` | the child exits; with an ask open, its Exited entry closes the turn (`"exitAsk"`); then `SessionLifecycle` end state |
| `Halt` | `halting`, notices.rs:1328: `ChildNotices::forget` (:263; it keeps `ends`) only when the caller is the spawner; then the kill or interrupt. Another caller's cut leaves no halt mark, so its closing revision reaches the turn end (`"exitAsk"`, `"cut"`). An interrupt's withdrawal (`PermissionResolved` or `QuestionAnswered` with `withdrawn: true`) is a row of its own, and `ask_end`'s `Withdrawn` settles nothing until `CloseCut`. PTY: spawn.rs:1068, :1106 |
| `CloseCut` | the interrupted turn's `TurnDone` after the withdrawal row: `close_turn` and its closing revision (forwarder.rs :1347, :1403). Claude writes the withdrawal on `control_cancel_request` (claude/driver.rs; `withdrawn_settle` :800 gives a question whose tool then runs a second `QuestionAnswered` with its outcome), opencode on its stop (opencode/driver.rs `withdrawal` :672) |
| `WorkerStep` | `spawn_worker` :545 → `on_child_event` :576 (`settle_relays`, then `unwatch` → `withdraw_dead_relays` for a watched child), then `on_event` → `notice_asks` :677 (`Child.noticed`). For a closing revision, `notice_turn_end` :707 → `cut_asks` → `claim_ends`: the end notice only if no settle marked the ask in `ends` |
| `DeliverEnd` | the turn end's notice through `NoticeGuard::AskSettled` on the settle `claim_ends` marked unread, read on send (wake.rs `relayed`); `read_settles` (PromptAnswered, a dead relay's withdrawal) drops it |
| `Lag` | `resync` :655 (`settle_relays` for every `relayed_children`, then `notice_asks` and `withdraw_dead_relays` for each live session) |
| `Settle` (in the above) | `settle_relays` :1122 → `settled` :1057 (`ask_end` :777 on the log first) → `settle_relay` :221 (take and mark `ends` and `settled`; nothing once `ends` holds the ask) → `tell_settled` :1136 → `relay_questions` :1255 and `RelayQuestions::withdraw` :1296, then `read_settle`, or an `AskSettled` notice. One step: the worker runs it in its own loop |
| `Dead` (in the below) | `withdraw_dead_relays` :1214: the spawner's open questions whose source names a child (`relayed_child` :1178) with no live relay; `asks_over` :1190 still asking → `watch` :288, else withdraw and `read_settles` |
| `DeliverAsk` | wake.rs `deliver` :1229: `is_stale` (`NoticeGuard::SessionPrompt`), `relaying` :1375, then the send; a session spawner is ready only when `Observed::Idle` (`caller_ready` :1140) |
| `PostSend` | wake.rs `relayed` :1382 → `settle_relays` :1122 → `settled` and `settle_relay` :221 (the relay taken and the settle marked under the `relayed` lock) |
| `Tell` | `tell_settled` :1136, from the waiter: `relay_questions` and `asks_over` (awaits), then, with no await between, `unread_settle` (spent: return), `RelayQuestions::withdraw` and `read_settle`, or `watch` while the child asks again, or the `AskSettled` notice |
| `DeliverSettled` | `NoticeGuard::AskSettled` (notices.rs:424, `unread_settle`), then `read_settle` |
| `RelayToUser` | the spawner's AskUserQuestion with `metadata.source = relay:<child>` (claude/driver.rs:497, `question_source`) |
| `CheckRelayQuestion` | the worker reads the spawner's `SessionLifecycle` AwaitingQuestion (forwarder.rs emits one per `QuestionAsk`) → `on_event` → `withdraw_dead_relays` |
| `UserAnswers`, `AnswerLands` | `answering`, notices.rs:1381 (`take_relay`; on error `put_back`, `settle_relays`, and `read_settles` and `end_told` for `PromptAnswered`); callers prompts.rs:340 (`answer_session`), :390 (a PTY screen prompt), :416 (a PTY ask its hook holds, `answer_held`) |
| `TabClose` | dispatch.rs:1908 → `withdraw_relays`, notices.rs:1359 (`forget` only if it answered a question) |
| `Restart` | runtime/mod.rs:774: both processes die with their ask and question; `relayed`, `settled`, `noticed`, `watched` are memory |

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
beside the worker and is still one step in the model; it goes through the same
`settle_relay` and `tell_settled`.

## Bounds and what the models leave out

- `ChildTurnEnds`: 3 turns, 1 cut (kill, interrupt or interrupting message, by
  the spawner or the Lead), 1 turn the child starts itself (none in the broken
  variants but `-unseen`), 1 wait (`-waits`, `-unsent`, `-grace`, `-expiry`; none in the main
  config), 1 send now (`-now`, `-nowfollowup`, `-unjoined`), 1 failed send (the main config, `-waits`, `-followup` and `-unsent`), 1 idle commit, 1 lag (dropping any prefix of the queue), 1 restart.
  `ChildRelays`: 2 asks, 1 halt, 1 tab close, 1 lag, 1 restart.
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
  takes for its spawner). `LeadNotices.tla` covers held rows.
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
  the child. Also `answering`'s settle split into its take and its tell, as
  the waiter's is, and a withdrawn ask whose tool then runs (answered over
  Remote Control), which `ask_end` reads as answered.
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
   - `ChildTurnEnds.NoCutNotice`, a turn the child started itself:
     `early' = FALSE` in `HaltAct`'s interrupt branch (a cut before that turn's
     first row is forgotten).
   - `ChildTurnEnds.NoStaleHalt`: `halted <= e.c` in place of `halted = e.c`
     in `Cuts` (a mark spent on a later turn), or
     `halted' = IF ~Old /\ working THEN turn ELSE halted` in `HaltAct` (the
     Lead's cut marks too).
   - `ChildTurnEnds.NoStaleHalt` on `-waits`: `t \in pending` alone in
     `SendStart` (notices in any order, so one newest mark drops an older
     queued one).
   - `ChildTurnEnds.NoPartialNotice`: `-unjoined` as it stands.
   - `ChildTurnEnds.NoWaitedNotice` on `-waits`: drop `pending = {}` from
     `Prune` (the record goes while a notice is still queued), or `IF FALSE` in
     place of `IF Awaited(sending)` in `SendFail` (a failed send's notice is kept
     without asking the guard again).
   - `ChildRelays.AskNoticeOnce`: drop `ask \notin noticed` from `fresh` in
     `WorkerStep`.
   - `ChildRelays.NoticeOnce`: `relayed |-> rel` instead of `rel \ {a}` in
     `Settle`'s notice branch (no `take_relay`, so the worker and the
     waiter's settle both tell).
   - `ChildRelays.NoticeOnce`, the waiter's settle: `~OldSettle /\ FALSE` in
     place of `~OldSettle /\ a \notin settled` in `Tell` (a tell whose settle
     was spent still withdraws).
   - `ChildRelays.NoEarlyWithdraw`: `LET done == rel IN` in `Settle` (settle
     without asking `settled()`). Also `sq /= None` in place of
     `sq /= None /\ (OldSettle \/ ~live \/ ask = None)` in `Tell` (no
     `asks_over` before the tell's withdrawal).
   - `ChildRelays.EndNoticeOnce`: `tells == closes` in place of
     `tells == closes /\ (OldEnd \/ a \notin s.ends)` in `WorkerStep` (the turn
     end claims an ask a settle took on), or `IF TRUE` in place of
     `IF OldEnd \/ a \in settled` in `DeliverEnd` (the end notice keeps the
     turn end's `SessionIdle` guard). `settle_relay`'s own check of `ends`
     (`IF FALSE` in `Settle`, `taken == done` in `PostSend`) fails no rule:
     the shared unread mark already drops the second notice, so it only keeps
     a spent ask from being marked twice.
   - `ChildRelays.RelayClosesWithAsk`: `sqNew' = FALSE` in `RelayToUser`
     (no `withdraw_dead_relays`), `[s EXCEPT !.watch = w]` in `Dead`'s asking
     branch (no watch), or `IF TRUE` in `Halt` (any caller forgets).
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
4. Move the sync commit (the hash in the `git diff` command above and below)
   forward only after you have read the covered code at the new commit and
   confirmed the models describe it.

Last confirmed against: `49f66af266b42c1e08985eb88a2994e3e8208c75`.
