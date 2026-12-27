---
name: verify-lead-threads
description: Model-check, with TLA+, what two projects' Leads send each other. Checks that a message reaches the other Lead once, in the order it was cleared, and is never lost across a crash of the server or a Lead or an engine switch; that nothing the user must review is sent, accepted or started before the user decides; and that two Leads left alone stop at the cap. Use before merging any change to store/lead_threads.rs (gate, send_lead_message, decide_lead_review, update_lead_handover, hold_uncleared_lead_message, lead_message_read, mark_lead_message_delivered, queue_moved), agent_control/lead_post.rs (post_next, settle_if_read, round, LeadPost), agent_control/lead_threads.rs (both_bypass, lead_mode, check_sitting_lead), leads.rs's deliver_to_lead or seated, the Lead verbs in hyprlayer-server's agent_access.rs, or how SessionService::send, held.rs or the registry's claim treat an agent's message with a client_message_id. Also use whenever a Lead gets another Lead's message twice, out of order or never, or one is sent that the user should have seen first.
---

# Verify threads between Leads

One project's Lead writes to another's: a message, a handover of work, or a report on
one. Each is a row in `lead_messages`. `gate` decides whether it may go (`sending`) or
waits for the user (`waiting`), in the transaction that stores it. One postman per
receiving project (`lead_post.rs`) hands the oldest `sending` row to the Lead that sits,
with the row's id as the message's nonce, and calls it `delivered` only once that
Lead's own stored log shows it. Until then every crash, exit or engine switch starts it
over.

The model has one thread between two projects. A Lead may be in bypass or not, and the
user approves, declines, allows the thread and changes modes. The server, a harness or a
Lead's engine can go at any step.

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
| `DeliveredWasRead` | Nothing is marked delivered that its Lead has not read |
| `NeverLost` | Every cleared message is settled: read, or held back for the user |
| `OnlyWhatMayGo` | Nothing is handed over that the user's rules don't allow at that moment |
| `WaitsUnread` | A message that waits for the user is with no Lead: not read, and not on its way |
| `NoEarlyStart` | No handover is accepted while it waits for the user |
| `Bounded` | Two Leads left alone stop at the cap |

| Broken design | What it breaks | Fails |
|---|---|---|
| `no_gate` | every message is cleared when it is stored | `OnlyWhatMayGo` |
| `lead_approves` | a Lead can make the user's decision | `OnlyWhatMayGo`, `NoEarlyStart`, `Bounded` |
| `no_recheck` | the modes are not read again before a message is handed over | `OnlyWhatMayGo` |
| `kept_copy` | a message pulled back to the user keeps its held copy, or is pulled back from a running harness that has it | `WaitsUnread`, `InOrder` |
| `accept_waiting` | a sent-back handover can be accepted | `NoEarlyStart` |
| `delivered_on_send` | a message counts as delivered once it is handed over | `DeliveredWasRead` |
| `held_only` | nothing but `held_messages` sends a message again | `NeverLost` |
| `no_claim` | a harness can be handed the same id twice | `ReadOnce` |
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
| `ChangeRules` | `allow_lead_thread`; `SessionService::set_permission_mode` and the Lead's mode setting, read by `lead_mode` |
| `Post` | `post_next`, `runtime/agent_control/lead_post.rs`: `next_lead_message`, `settle_if_read`, `goes_back_to_user` (`SessionRegistry::was_handed`, `hold_uncleared_lead_message`), then `deliver_to_lead` (`leads.rs`) |
| `given`, `claimed` | a harness's queue, and `LiveSession::handed` through `SessionRegistry::claim` |
| `held`, `resent`, `Relaunch` | `held_messages`; `held::resend` through `Db::relaunch_held`, which sends a row again once and then drops it |
| `Read`, `stored` | the harness's echo, stored in `session_events`; `lead_message_read` looks for it in every Lead session of the project |
| `Settle` | `settle_if_read` → `mark_lead_message_delivered` |
| `LeadDies`, `SwitchEngine`, `ServerDies` | the harness exits; `deliver_lead` seats a new row on another engine; the server is killed. `flight` is a `round`, which is in memory |
| `Answer` | `update_lead_handover`; `done` and `removed` also come from `queue_moved` |
| `Report` | `tell_asker`, in the same transaction |

## Bounds and what it leaves out

- 2 to 4 messages, a cap of 2 or 3 in place of 20, and at most 2 crashes. One thread, so
  two threads between the same projects are one here. The count is per pair in both.
- The user's decision is taken from the user's connection. A process that opens the
  server's socket by hand and announces no token looks like the user, as it does to every
  other call only the user may make.
- `replaces`, the text file, a project with no Lead and the retry times are left out.
- `NeverLost` assumes the postman, the harness and the store keep running once the
  crashes stop. In the code a round gives up after its last try and starts again when that
  Lead runs, a message is cleared for it, or the server restarts.

## When a change is intended

1. Change the matching action and its row in the table above.
2. Break the step on purpose and watch its rule fail, then undo the break.
3. Run `check.sh`. Change `expected.txt` only for the verdicts the change meant to move,
   and say why in the commit.
