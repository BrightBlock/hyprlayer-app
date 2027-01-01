---
name: verify-lead-threads
description: Model-check, with klaw, what two projects' Leads send each other. Checks that a message reaches the other Lead once, in the order it was cleared, and is never lost across a crash of the server or a Lead or an engine switch, nor holds up the ones behind it; that the Lead that sits is the one that reads it; that nothing the user must review is sent, accepted or started before the user decides; and that two Leads left alone stop at the cap. Use before merging any change to store/lead_threads.rs (gate, lapsed, send_lead_message, decide_lead_review, update_lead_handover, hold_uncleared_lead_message, lead_message_read, queue_moved, project_removed), agent_control/lead_post.rs (post_next, pull_back, clear_letter, note_letter_read, round, LeadPost), agent_control/lead_threads.rs (both_bypass, lead_mode, check_sitting_lead, deliver_to_lead, seated, reachable), whatever takes the runtime's lead_clearance lock or seats a Lead (prepare_start_with, leads.rs's retire), the Lead verbs in hyprlayer-server's agent_access.rs, or how SessionService::send, held.rs or the registry's claim treat an agent's message with a client_message_id. Also use whenever a Lead gets another Lead's message twice, out of order or never, or one is sent that the user should have seen first.
---

# Verify threads between Leads

One project's Lead writes to another's: a message, a handover of work, or a report on
one. Each is a row in `lead_messages`. `gate` decides whether it may go (`sending`) or
waits for the user (`waiting`), in the transaction that stores it. One postman per
receiving project (`lead_post.rs`) hands the oldest `sending` row to the Lead that sits,
with the row's id as the message's nonce. Starting that Lead can take a minute, so the last
check and the hand-off are one step, under the read side of `lead_clearance`; whatever changes
what may go takes the write side. A relaunch's resend passes the same check. The row is
`delivered` only once the harness of the Lead that sits reports the message read. Until then every
crash, exit, engine switch or message given back unread starts it over.

The model, [`lead_threads.rs`](../../../crates/hyprlayer-verify/src/models/lead_threads.rs), has one thread between two projects. A Lead may be in bypass or not, and the
user approves, declines, allows the thread, changes modes and chooses engines. The server, a
harness or a Lead's engine can go at any step, and a harness can give a message back unread.

## Run it

```sh
.claude/skills/verify-lead-threads/check.sh
```

It runs on this machine, on half its threads (`HYPRLAYER_VERIFY_THREADS` sets another number).
It checks a config's rules in one walk of its states, again without a rule once that one breaks,
and `NeverLost` in a walk of its own, and compares the verdicts with `expected.txt`. The configs
are in the model's `checks()`, named `<design>-<what can happen>`. `current` is the code. Every
other design breaks one step of it, and must fail the rule that step is there for.

The whole run takes about 7 s on 8 threads. No config takes much over a second, because states that
can only go on alike count as one (`without_dead_values`): a value nothing reads again is dropped,
a message nobody can touch again is blanked, places in the order keep only their rank, and, where
`NeverLost` is not checked, the two projects and the message ids are interchangeable.
`current-talk` had 64,512,284 states without that, with one change fewer than now; it has 55,065.
`--audit 300000 --only TEXT` checks on that many states that this changes nothing: run it after a
change to `without_dead_values` or to what a step reads. Don't run `--every-value` on the larger
configs: `current-handover_crash` ran out at 14 GB.

**When a rule fails,** its shortest path is kept in
`target/verify/lead-threads/<config>.<rule>.txt` (`--out DIR` moves it), in the user's words, with
each action and state, and for `NeverLost` the steps that repeat forever. It is printed too when
`expected.txt` does not expect the failure. `say` and `scene` in the model give the words: add a
line there for any new action.

| Rule | Says |
|---|---|
| `ReadOnce` | No Lead reads a message twice |
| `InOrder` | A Lead reads messages in the order they were cleared. The place a message had when it was read counts, not one a later approval gives it |
| `DeliveredWasRead` | Nothing is marked delivered that the Lead that sat has not read. What a Lead read after another took its seat doesn't count |
| `NeverLost` | Every cleared message is settled: read, or held back for the user. So one that lost its clearance doesn't hold up those behind it |
| `OnlyWhatMayGo` | Nothing is handed over that was withdrawn, or that the user's rules don't allow at that moment, or to a Lead that is replaced or runs on an engine the user left |
| `WaitsUnread` | A message that waits for the user is with no Lead: not read, and not on its way |
| `NoEarlyStart` | No handover is accepted while it waits for the user |
| `Bounded` | Two Leads left alone stop at the cap |
| `TypeOK` | What the server keeps of a message agrees: one being sent has its place and who cleared it, one that waits has neither, a harness that is gone has nothing, and only a held message is marked as sent again |

A rule is listed only in the configs where it can fail: `Bounded` needs more messages than the cap of
2, and `NoEarlyStart` needs handovers.

| `current` config | What can happen | Expected |
|---|---|---|
| `talk`, `handover` | 4 messages and 2 rule changes, without and with handovers | all PASS |
| `crash`, `crash_twice`, `handover_crash` | a Lead or the server dies, once or twice | all PASS |
| `lost` | the same, for `NeverLost` | PASS |
| `drop`, `busy` | a harness gives messages back, or holds one past the wait window | all PASS |
| `seat`, `seat_lost` | a Lead switches engine step by step, with the other faults | all PASS |
| `everything` | crashes, messages given back and engine switches with 3 messages and handovers | all PASS |
| `recovered`, `recovered_twice`, `recovered_everything` | a read found at the next server start (`settle_read`), with a rule change, twice, and with every other recoverable fault | all PASS |
| `gap` | an unrecorded read (harness dies or no transcript record), with no rule change | FAIL `ReadOnce` |
| `gap_change`, `gap_twice`, `gap_everything` | the same with a rule change, twice, and with every other fault | FAIL `ReadOnce`, `WaitsUnread` |

| Broken design | What it breaks | Fails |
|---|---|---|
| `no_gate` (`ClearsEveryMessage`) | every message is cleared when it is stored | `OnlyWhatMayGo` |
| `lead_approves` (`LeadsDecide`) | a Lead can make the user's decision | `OnlyWhatMayGo`, `NoEarlyStart`, `Bounded` |
| `no_recheck` (`IgnoresChangedModes`) | the modes are not read again before a message is handed over | `OnlyWhatMayGo` |
| `check_apart` (`ChecksBeforeTheLaunch`) | the last check is made before the Lead is started, not with the hand-off | `OnlyWhatMayGo` |
| `resend_unchecked` (`ResendsUnchecked`) | a relaunch resends a held message without the check | `OnlyWhatMayGo` |
| `pulled_from_live` (`PullsFromRunningLead`) | a message is pulled back to the user from a running harness that has it | `WaitsUnread` |
| `pulled_from_old` (`PullsFromReplacedLead`) | the same, from the harness of a Lead that is being replaced | `WaitsUnread` |
| `accept_waiting` (`AcceptsSentBack`) | a sent-back handover can be accepted | `NoEarlyStart` |
| `delivered_on_send` (`SentCountsAsDelivered`) | a message counts as delivered once it is handed over | `DeliveredWasRead` |
| `delivered_on_show` (`ShownCountsAsDelivered`) | a message counts as delivered once it shows in the chat | `DeliveredWasRead` |
| `any_reader` (`AnyReaderCounts`) | a message counts as delivered whichever Lead read it | `DeliveredWasRead` |
| `any_seat` (`IgnoresWhoSits`) | the last check doesn't ask whether that Lead sits, on the engine the user chose | `OnlyWhatMayGo` |
| `held_only` (`OnlyRelaunchResends`) | nothing but `held_messages` sends a message again | `NeverLost` |
| `waits_forever` (`WaitsForever`) | the postman waits for a harness that gave the message back | `NeverLost` |
| `busy_gives_up` (`BusyCountsAsFailure`) | a wait window expiring while a busy Lead still holds the message counts as a failed try and stops the round | `NeverLost` |
| `no_claim` (`HandsSameIdTwice`) | a harness can be handed the same id twice | `ReadOnce` |
| `read_again` (`GivesReadMessageAgain`) | a Lead that read a message while another was starting is given it again when that start fails | `ReadOnce` |
| `settle_held_only` (`SettlesHeldOnly`) | `settle_read` deletes only the held row at server start without recording the read on `lead_messages` | `ReadOnce`, `WaitsUnread` |
| `any_order` (`PicksAnyMessage`) | the postman takes any cleared message | `InOrder` |
| `no_cap` (`CountsNothing`) | nothing counts the messages | `Bounded` |

## Findings

The `recovered` configs show that when the server crashes right after a Lead reads a message and the
next start finds that read (`settle_read`, `runtime/sessions/held.rs`, calling `Db::settle_held` in
`store/sessions.rs`), recording the read on `lead_messages` and deleting `held_messages` in one
transaction closes the server-crash half: every rule (`ReadOnce`, `WaitsUnread`, `NeverLost`) passes.
`settle_held_only` plants the pre-fix bug and breaks both `ReadOnce` and `WaitsUnread`.

The `gap` configs show what remains when a harness dies right after reading and leaves no record for
the server to check. No message is lost, sent out of order, or handed over against the rules, but two
rules still fail on that unrecoverable path:

- **`ReadOnce`, a known limit.** The message is sent again. The Lead sees the same message id twice,
  and its instructions say to ignore the repeat. hyprlayer's own held messages have the same gap.
- **`WaitsUnread`, a known unrecoverable limit.** You change a mode while the harness has the message,
  it reads it and dies with no transcript record, and the postman gives the message back to you: no
  live harness has it (`any_handed`), so `pull_back` (`runtime/agent_control/lead_post.rs`) calls
  `hold_uncleared_lead_message`. Without a record that it was read, the server must not guess and risk
  losing an unread message.

## Does a change touch the verified code?

Run this from the repo root:

```sh
cargo xtask verify diff lead-threads 6a4d09c34ffb5173294a34c6acb40f27ae031641
```

Anything listed means: read the diff against the table below.

## How the model maps to the code

Paths are `crates/hyprlayer-core/src/` unless they name another crate.

| Model | Code |
|---|---|
| `gate` | `gate`, `store/lead_threads.rs` |
| `Send` | `send_lead_message` in `runtime/agent_control/lead_threads.rs` and `store/lead_threads.rs`: the row, its gate, its place in the order and the count, in one transaction |
| `Decide`, `OfferAgain`, `Decline`, `DeclineSentBack` | `decide_lead_review`, `store/lead_threads.rs`. Agents are refused in `hyprlayer-server/src/agent_access.rs` (`DecideLeadReview`, `AllowLeadThread`) |
| `DisallowThread`, `ChangeMode` | `allow_lead_thread`; `SessionService::set_permission_mode` and `note_mode_asked`, the mode picked in the tab that starts a new Lead (`deliver_lead`, `leads.rs`; it counts from the launch on), a harness reporting its mode or launching, and the settings, read by `lead_mode`. Each holds `lead_clearance` for writing. `bypass` is what `lead_mode` returns: a mode above the Lead setting counts only while it is the user's latest choice |
| `Withdraw` | `replaced`, in `send_lead_message`; `project_removed`, through `Db::delete_project`. Each holds `lead_clearance` for writing |
| `PullBack` | `pull_back`, `runtime/agent_control/lead_post.rs`: `SessionRegistry::any_handed`, `hold_uncleared_lead_message`, holding `lead_clearance` for writing |
| `Pick`, and `Relaunch` while a message is picked | `post_next`, then `deliver_to_lead` (`lead_threads.rs`), which resumes the sitting Lead, or seats a new one on another engine or after a clear |
| `HandOver` | `SessionService::send` with `letter` set: `clear_letter`, `compose`, the held row, the claim and the driver, holding `lead_clearance` for reading |
| `given`, `claimed` | a harness's queue, and `LiveSession::handed` through `SessionRegistry::claim` |
| `held`, `resent`, `Relaunch` | `held_messages`; `held::resend` through `Db::relaunch_held`, which sends every row again once, in order, and drops the ones it had sent again before. `send_again` passes `clear_letter` first. `sweep_after_restart` relaunches a Lead that holds one |
| `Show`, `Read` | the harness's echo, and its report that it read the message (`read_id` in `service.rs`), which calls `held::read` -> `note_held_read` -> `Db::mark_held_read`, recording `lead_messages` and releasing `held_messages` in one transaction |
| `ReadAndDie`, `ReadAsServerDies` | a read nobody reports, as the harness or the server dies. With `found_later` the next start finds it in claude's transcript (or in `session_events` for `!tells_reads` harnesses) and atomically records `lead_messages` read and drops the held row (`settle_read` -> `Db::settle_held`) |
| `Settle` | `post_next`, once the row is no longer `sending` |
| `Drop` | a harness's `cancelled` for a message, then `held::send_dropped`, when the check or the harness refuses it. One that is taken again changes nothing |
| `Retry` | `post_next`, once `was_handed` says the harness no longer has the message, or `read_by` names that Lead |
| `WaitTimeout` | `post_next`, once its 60 s wait window passes while a busy Lead still holds `was_handed`: returns `Posted::Waiting` so `round` resets `tries` and keeps waiting without sending twice |
| `moved`, `ChooseEngine` | `set_lead_harness`. `clear_letter` compares the engine as well as the session |
| `taking`, `TakeSeat`, `SeatDone`, `SeatBack` | `deliver_lead`: `prepare_start_with` seats the new row, the launch, then the old harness is stopped, or `retire` gives the seat back. The two that move the seat hold `lead_clearance` for writing. A person's send into a reopened Lead's chat moves the seat the same way (`take_seat`, `runtime/agent_control/leads.rs`), to a Lead that already runs, stops the others and starts a `round` |
| `seen`, `CountRead` | `lead_messages.read_by`, written by `note_letter_read`; `post_next` counts it once that Lead sits again |
| `LeadDies`, `SwitchEngine`, `ServerDies` | the harness exits; `deliver_lead` seats a new row on another engine, in one step (the two together are a cleared Lead and the next one: `clear_lead`, `leads.rs`); the server is killed. `flight` is a `round`, which is in memory |
| `Answer` | `update_lead_handover`, which refuses a handover that is waiting, declined or still on its way; `done` and `removed` also come from `queue_moved` |
| `report` | `tell_asker`, in the same transaction, and what `decide_lead_review` tells the asker of a declined message, and also the receiver of one it had sent back |

Each action is one step where the code makes it one: a transaction, or what one hold of
`lead_clearance` covers. What the names don't say:

| Value or step | Stands for |
|---|---|
| `progress`, `order`, `cleared`, `handover` | `lead_messages` columns `state`, `send_order` (0 while not cleared), `cleared_by`, `handover` |
| `returned` | `handover_reason` is set: the receiver sent it back once. An approval given before that does not cover what the receiver found, so `SendBack` takes it away |
| `allowed`, `unattended` | `lead_threads.allowed`, `lead_pairs.unattended` |
| `flight`, `picked` | the message the postman works on, and that it passed the first check and is not handed over yet. Starting its Lead can take a minute, and anything may change before `HandOver` |
| `gave_up` | the round stopped until a new wake or relaunch |
| `read`, `last_read`, `read_twice`, `read_out_of_order`, `approved`, `streak`, `ungated`, `early` | not in the code, only for the rules: what each sitting Lead read, and the place of the last one; that one was read again, or after a later one; that the user approved a message as it is; messages cleared since a person stepped in or work moved; a message handed over that the rules did not allow then; a handover accepted while it waited for the user |
| `rules_let_go`, `may_go`, `is_legitimate` | the user's rules now; `lapsed`, and that the row is still sending; what the rules allow at the hand-over, read from the values above rather than from `cleared_by`, so that a wrong `cleared_by` shows |
| `report` | with no message slot left the model leaves the report out. Reports take no part in any rule |
| `Withdraw` | the held row goes with the message; a harness that has it already reads it. Removing a project does this to every open message |
| `LeadDies` | the postman sees it and starts over, but one that waits for a new Lead to start goes on waiting |
| `SwitchEngine` | the rows held for the old session stay with it |
| `TakeSeat`, `SeatDone` | the old harness runs on until the new one runs. What it reads meanwhile goes to `seen` and is still owed to the Lead that sits |
| `ServerDies` | a Lead that had the seat and was still starting keeps it |
| `Fault` | what can go wrong, `max_crashes` times in all. `Crash`: the server or a Lead's harness dies, or a Lead switches engine in one step. `ReadRecovered`: a harness reads a message as the server dies and the next start recovers the read from its record. `ReadGap`: a harness reads a message and it or the server dies with no record left behind. `Drop`: a harness gives a message back unread and runs on. `Busy`: a harness holds a message past the wait window. `SeatChange`: a Lead switches engine step by step, and the new one can fail to start |
| `Duty` | what is sure to happen in the end when it stays possible, which `NeverLost` needs: the postman's steps, a picked message's Lead starting, a harness reading, a new Lead taking the seat for a picked message and running |

## Bounds and what it leaves out

- 2 to 4 messages, a cap of 2 in place of 20, and at most 3 faults and 2 rule changes. One thread, so
  two threads between the same projects are one here. The count is per pair in both.
- The user's decision is taken from the user's connection. A process that opens the
  server's socket by hand and announces no token looks like the user, as it does to every
  other call only the user may make.
- Two things are allowed more freely than in the code: approving the thread, which the code takes only
  for a message held because of the modes, and a newer handover replacing one you had to check, which the
  code makes wait.
- The text file, a project with no Lead and the retry times are left out. So is what a Lead's own
  tools show it of a thread (`heard_by`); the `leads_across_projects` scenario checks that.
- `lead_clearance` is one lock for the runtime, held for moments, and no holder waits for a
  Lead's lock or a launch, so two projects that write to each other can't deadlock.
- A message that a Lead read while its successor was starting is not counted in `ReadOnce` unless
  that Lead gets its seat back. The successor reads it too, which is meant. If that Lead also dies
  and a mode is lowered before it gets its seat back, the message waits for the user although that
  Lead has read it. An approval then counts it as read.
- `NeverLost` assumes the postman, the harness and the store keep running once the
  crashes stop. In the code a round gives up after its last try and starts again when that
  Lead runs, a message is cleared for it or given back, or the server restarts.

## When a change is intended

1. Change the matching action and its row in the table above.
2. Break the step on purpose and watch its rule fail, then undo the break. For example, let
   `is_unread` ignore `seen`: `current-seat_lost` then fails `NeverLost`.
3. Run `check.sh`. Change `expected.txt` only for the verdicts the change meant to move,
   and say why in the commit.
4. Move the commit in the `verify diff` above and the line below forward only once the model describes the code at
   the new commit.

Last confirmed against: `6a4d09c34ffb5173294a34c6acb40f27ae031641`.
