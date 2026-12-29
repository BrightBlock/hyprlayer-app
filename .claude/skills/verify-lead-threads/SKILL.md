---
name: verify-lead-threads
description: Model-check, with TLA+, what two projects' Leads send each other. Checks that a message reaches the other Lead once, in the order it was cleared, and is never lost across a crash of the server or a Lead or an engine switch, nor holds up the ones behind it; that the Lead that sits is the one that reads it; that nothing the user must review is sent, accepted or started before the user decides; and that two Leads left alone stop at the cap. Use before merging any change to store/lead_threads.rs (gate, lapsed, send_lead_message, decide_lead_review, update_lead_handover, hold_uncleared_lead_message, lead_message_read, queue_moved, project_removed), agent_control/lead_post.rs (post_next, pull_back, clear_letter, note_letter_read, round, LeadPost), agent_control/lead_threads.rs (both_bypass, lead_mode, check_sitting_lead, deliver_to_lead, seated), whatever takes the runtime's lead_clearance lock or seats a Lead (prepare_start_with, leads.rs's retire), the Lead verbs in hyprlayer-server's agent_access.rs, or how SessionService::send, held.rs or the registry's claim treat an agent's message with a client_message_id. Also use whenever a Lead gets another Lead's message twice, out of order or never, or one is sent that the user should have seen first.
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

The model has one thread between two projects. A Lead may be in bypass or not, and the
user approves, declines, allows the thread, changes modes and chooses engines. The server, a
harness or a Lead's engine can go at any step, and a harness can give a message back unread.

## Run it

```sh
.claude/skills/verify-lead-threads/check.sh
```

It checks a config's rules in one walk of its states, and each rule by itself when one
breaks, and compares the verdicts with `expected.txt`. `current` is the code. Every other design breaks one step of it, and must
fail the rule that step is there for.

| Rule | Says |
|---|---|
| `ReadOnce` | No Lead reads a message twice |
| `InOrder` | A Lead reads messages in the order they were cleared |
| `DeliveredWasRead` | Nothing is marked delivered that the Lead that sat has not read. What a Lead read after another took its seat doesn't count |
| `NeverLost` | Every cleared message is settled: read, or held back for the user. So one that lost its clearance doesn't hold up those behind it |
| `OnlyWhatMayGo` | Nothing is handed over that was withdrawn, or that the user's rules don't allow at that moment, or to a Lead that is replaced or runs on an engine the user left |
| `WaitsUnread` | A message that waits for the user is with no Lead: not read, and not on its way |
| `NoEarlyStart` | No handover is accepted while it waits for the user |
| `Bounded` | Two Leads left alone stop at the cap |

| Broken design | What it breaks | Fails |
|---|---|---|
| `no_gate` | every message is cleared when it is stored | `OnlyWhatMayGo` |
| `lead_approves` | a Lead can make the user's decision | `OnlyWhatMayGo`, `NoEarlyStart`, `Bounded` |
| `no_recheck` | the modes are not read again before a message is handed over | `OnlyWhatMayGo` |
| `check_apart` | the last check is made before the Lead is started, not with the hand-off | `OnlyWhatMayGo` |
| `resend_unchecked` | a relaunch resends a held message without the check | `OnlyWhatMayGo` |
| `pulled_from_live` | a message is pulled back to the user from a running harness that has it | `WaitsUnread` |
| `pulled_from_old` | the same, from the harness of a Lead that is being replaced | `WaitsUnread` |
| `accept_waiting` | a sent-back handover can be accepted | `NoEarlyStart` |
| `delivered_on_send` | a message counts as delivered once it is handed over | `DeliveredWasRead` |
| `delivered_on_show` | a message counts as delivered once it shows in the chat | `DeliveredWasRead` |
| `any_reader` | a message counts as delivered whichever Lead read it | `DeliveredWasRead` |
| `any_seat` | the last check doesn't ask whether that Lead sits, on the engine the user chose | `OnlyWhatMayGo` |
| `held_only` | nothing but `held_messages` sends a message again | `NeverLost` |
| `waits_forever` | the postman waits for a harness that gave the message back | `NeverLost` |
| `busy_gives_up` | a wait window expiring while a busy Lead still holds the message counts as a failed try and stops the round | `NeverLost` |
| `no_claim` | a harness can be handed the same id twice | `ReadOnce` |
| `read_again` | a Lead that read a message while another was starting is given it again when that start fails | `ReadOnce` |
| `any_order` | the postman takes any cleared message | `InOrder` |
| `no_cap` | nothing counts the messages | `Bounded` |

`current-gap` is a known limit, not a broken design. If a harness reads a message and dies
before the server stores that it did, the message is sent again and `ReadOnce` fails. No
rule about losing or gating a message does. The Lead sees the same message id twice, and
its instructions say to ignore the repeat. hyprlayer's own held messages have the same gap.

## How the model maps to the code

Paths are `crates/hyprlayer-core/src/` unless they name another crate.

| Model | Code |
|---|---|
| `Gate` | `gate`, `store/lead_threads.rs` |
| `Send` | `send_lead_message` in `runtime/agent_control/lead_threads.rs` and `store/lead_threads.rs`: the row, its gate, its place in the order and the count, in one transaction |
| `Decide`, `Decline` | `decide_lead_review`, `store/lead_threads.rs`. Agents are refused in `hyprlayer-server/src/agent_access.rs` (`DecideLeadReview`, `AllowLeadThread`) |
| `ChangeRules` | `allow_lead_thread`; `SessionService::set_permission_mode` and `note_mode_asked`, a harness reporting its mode or launching, and the settings, read by `lead_mode`. Each holds `lead_clearance` for writing. `bypass` is what `lead_mode` returns: a mode above the Lead setting counts only while it is the user's latest choice |
| `Withdraw` | `replaced`, in `send_lead_message`; `project_removed`, through `Db::delete_project`. Each holds `lead_clearance` for writing |
| `PullBack` | `pull_back`, `runtime/agent_control/lead_post.rs`: `SessionRegistry::any_handed`, `hold_uncleared_lead_message`, holding `lead_clearance` for writing |
| `Pick`, `Start` | `post_next`, then `deliver_to_lead` (`lead_threads.rs`), which resumes the sitting Lead or seats one on another engine |
| `HandOver` | `SessionService::send` with `letter` set: `clear_letter`, `compose`, the held row, the claim and the driver, holding `lead_clearance` for reading |
| `given`, `claimed` | a harness's queue, and `LiveSession::handed` through `SessionRegistry::claim` |
| `held`, `resent`, `Relaunch` | `held_messages`; `held::resend` through `Db::relaunch_held`, which sends a row again once and then drops it. `send_again` passes `clear_letter` first. `sweep_after_restart` relaunches a Lead that holds one |
| `Show`, `Read` | the harness's echo, and its report that it read the message (`read_id` in `service.rs`), which calls `note_letter_read` with the session that read it |
| `Settle` | `post_next`, once the row is no longer `sending` |
| `Drop` | a harness's `cancelled` for a message, then `held::send_dropped`, when the check or the harness refuses it. One that is taken again changes nothing |
| `Retry` | `post_next`, once `was_handed` says the harness no longer has the message, or `read_by` names that Lead |
| `WaitTimeout` | `post_next`, once its 60 s wait window passes while a busy Lead still holds `was_handed`: returns `Posted::Waiting` so `round` resets `tries` and keeps waiting without sending twice |
| `moved`, `ChooseEngine` | `set_lead_harness`. `clear_letter` compares the engine as well as the session |
| `taking`, `TakeSeat`, `SeatDone`, `SeatBack` | `deliver_lead`: `prepare_start_with` seats the new row, the launch, then the old harness is stopped, or `retire` gives the seat back. The two that move the seat hold `lead_clearance` for writing |
| `seen`, `CountRead` | `lead_messages.read_by`, written by `note_letter_read`; `post_next` counts it once that Lead sits again |
| `LeadDies`, `SwitchEngine`, `ServerDies` | the harness exits; `deliver_lead` seats a new row on another engine, in one step; the server is killed. `flight` is a `round`, which is in memory |
| `Answer` | `update_lead_handover`; `done` and `removed` also come from `queue_moved` |
| `Report` | `tell_asker`, in the same transaction |

## Bounds and what it leaves out

- 2 to 4 messages, a cap of 2 or 3 in place of 20, and at most 3 faults. One thread, so
  two threads between the same projects are one here. The count is per pair in both.
- The user's decision is taken from the user's connection. A process that opens the
  server's socket by hand and announces no token looks like the user, as it does to every
  other call only the user may make.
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
2. Break the step on purpose and watch its rule fail, then undo the break.
3. Run `check.sh`. Change `expected.txt` only for the verdicts the change meant to move,
   and say why in the commit.
