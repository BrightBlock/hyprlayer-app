---
name: verify-lead-handoff
description: Model-check a project's Lead seat with TLA+. Checks which Lead row sits (newest_lead, replaced_leads), when a message hands the seat to a new row on another engine, that one Lead runs, and that the agents and worktrees a Lead started follow the Lead that sits, through settings changes, launch failures, server crashes, restart wakes, a person stopping, resuming or archiving a Lead, and child reports. Use before merging any change to agent_control/leads.rs (message_lead, send_session_message, deliver_lead, retire, hold_lead_seat, sitting_lead, archived_lead, newest_lead), store/lead_handoffs.rs (hand_over_lead, take_over, retire_unlaunched_lead, revert_lead_handoff, move_holdings, replaced_leads, lead_holds), Db::insert_started_session or prepare_start_with's Lead lineage, keep_notice in agent_control/wake.rs, set_session_person_stopped, retire_lead or the person_stopped clear in SessionService::launch, set_archived, revive_session/revive_spawner, the restart waker (sessions/wake.rs), or the Waiter's successor forwarding (lead_heir, lead_seat, and the hearer in agent_control/notices.rs). Also use whenever a Lead switches engine on its own, two Leads run in one project, or a Lead's agents report to the wrong Lead.
---

# Verify Lead handoff

Each project has one Lead seat. The code decides who sits with `sitting_lead`
(`leads.rs:656`): of the Lead rows that are neither archived nor taken over from
(`replaced_leads`), the one with the latest `started_at`. When the next message
finds that row on an engine other than the Lead engine setting, `deliver_lead`
(`leads.rs:338`) starts a new row on the configured engine and, in the same
transaction, marks the old one person-stopped and moves its agents, worktrees and
held reports across, then launches. A row on the wrong engine that never ran is
retired first and the seat goes back to the Lead it took over from. With no Lead
sitting, the new row takes over from the newest archived Lead that still holds
something (`archived_lead`, `:663`). `LeadHandoff.tla` models one project's Lead rows through those steps and
everything else that touches them.

## The rules

| Rule | In one sentence | The harm when it breaks |
|---|---|---|
| `NoUnaskedHandoff` | A Lead changes engine only when the Lead engine setting has changed since the Lead you last talked to. | The Lead switches engine on its own: a fresh Lead with none of the conversation, on an engine you didn't pick. |
| `OneLiveLead` | Once no handoff or send is in flight, at most one Lead runs per project. | Two Leads act on one project and spawn and merge at once. |
| `HoldingsFollowSeat` | Once no handoff or send is in flight, every agent and worktree a Lead started belongs to the row `newest_lead` returns. | Agents report to a Lead that no longer sits, so the Lead that sits loses track of them, and their reports are dropped or wake the wrong Lead. |
| `SeatedLeadHolds` | The same, whenever a Lead sits. It leaves out the time between archiving the Lead that sits and the next message, which `HoldingsFollowSeat` counts. | The Lead that sits never gets what an archived Lead started. |
| `ReportsKept` | No child's report to a Lead is thrown away. One the Lead could not take waits on a row nobody has taken over from, and once nothing is in flight no running row still has one waiting. | A child finishes while its Lead is stopped or archived, and no Lead ever hears. |
| `IncidentUnreachable` | Only in the `archive` configs: the user's incident (a stale codex Lead, the claude Lead stopped and archived, then a message hands over from codex). | The Lead switches engine on its own. |
| `TypeOK` | The variables stay in their domains. | None, it only guards the model. |

## Run it

```sh
.claude/skills/verify-lead-handoff/check.sh
```

It runs TLC through [`tlc.sh`](../tlc.sh) on the Linux test host (`HL_LINUX_HOST`)
by default. `TLC_HOST=local` runs it here, and `TLC_HOST=<host>` runs it on another
host. Run one TLC job per host at a time: first check `uptime` and
`pgrep -af '[j]ava.*tla2tools'` there. On a shared machine, pass `TLC_WORKERS=4
TLC_HEAP=4g`. Each config is checked once per rule, and the
`<PASS|FAIL> <design>-<actors> <rule>` lines are compared with `expected.txt`. The
script exits non-zero on any difference. The whole run takes about 45 s with 4
workers, and `OUT=dir` keeps the logs.

Once `check.sh` has finished, read a rule that fails, or any output that differs
from `expected.txt`, with the pstack `/statechart` skill and `statechart-view.ts`. A
plain pass needs no statechart run. Add `CHECK_DEADLOCK FALSE` under `SPECIFICATION`
in the config you hand it: the row bound leaves end states. A failing rule comes
back as its shortest path in plain words.

## Configs

The name of each config is `<design>-<actors>`. A design is the code, or the code
with one step broken. The actors are the events turned on in addition to the base
ones. The base events are messaging the Lead, changing the setting, a Lead exiting,
a person stopping a Lead, a Lead spawning an agent, and an agent reporting.

| Config | What it adds | Expected |
|---|---|---|
| `current-calm` | nothing | all PASS |
| `current-launchfail` | launch failures with the server up | all PASS |
| `current-resume` | a person reopening any Lead's chat and sending to it, or restarting the Lead that sits | all PASS |
| `current-resume_launchfail` | both | all PASS |
| `current-archive` | a person or an agent archiving an exited Lead (a running one is refused) | FAIL `HoldingsFollowSeat` only: the gap before the next message (finding A, by design) |
| `current-archive_launchfail` | archiving and launch failures | FAIL `HoldingsFollowSeat` only (finding A) |
| `current-crash` | one server crash at any await, then restart wakes | all PASS |
| `seat_any-archive` | the seat keeps a replaced row, as before the fix | FAIL `NoUnaskedHandoff`, `IncidentUnreachable`, `SeatedLeadHolds`, and since #510's `lead_heir` also `ReportsKept`: a stopped Lead's report goes to its archived successor, whose heir is the replaced row that still sits, so the report comes back to the replaced row and waits there (the code forwards between the two rows; `Hearer` stops after two hops) |
| `archive_live-archive` | a running Lead can be archived, as before the fix | FAIL `OneLiveLead`, `SeatedLeadHolds` |
| `no_adopt-archive` | a new Lead takes over nothing from an archived one, as before the fix | FAIL `SeatedLeadHolds` |
| `no_retire-resume_launchfail` | a failed redirect leaves the replaced row running and unmarked, as before the fix | FAIL `OneLiveLead`, `SeatedLeadHolds` |
| `keep_from-calm` | the old Lead is not stopped after a handoff (`leads.rs:426`) | FAIL `OneLiveLead` |
| `no_move-calm` | `move_holdings` moves nothing (`lead_handoffs.rs:195`) | FAIL `HoldingsFollowSeat`, `SeatedLeadHolds` |
| `split_start-crash` | the new row is written before the handoff, two awaits apart, as before the fix | FAIL `OneLiveLead`, `HoldingsFollowSeat`, `SeatedLeadHolds` |
| `from_unlaunched-archive_launchfail` | a row that never ran on the wrong engine is handed over from, as before the fix | FAIL `NoUnaskedHandoff`, `HoldingsFollowSeat` |
| `drop_stopped-archive` | `keep_notice` throws away a report to a Lead a person stopped, as before the fix | FAIL `HoldingsFollowSeat`, `ReportsKept` |

`TypeOK` must PASS everywhere. Each broken design must keep failing the rules
listed: it shows that the rule catches the bug its step prevents. When an open
finding is fixed, its current-config lines move to PASS. Change `expected.txt` in
the same commit.

## Findings

#1 (the user's incident), #2 and #4 are fixed and guarded
by `seat_any`, `archive_live`, `no_adopt` and `no_retire`; B, C and A's lost reports
are fixed and guarded by `from_unlaunched`, `split_start` and `drop_stopped`.

- **A. Reports in the gap after archiving the Lead that sits.** Until the next
  message seats a Lead that takes over, the agents still belong to the archived row
  (`HoldingsFollowSeat`, by design: nothing seats a Lead without a message). A
  report that finds it `revive_session` refuses used to be dropped by `keep_notice`
  (`runtime/agent_control/wake.rs:902`) if a person stopped that Lead, which the
  desktop's stop does. `keep_notice` now holds it for any Lead row, and the handoff
  moves held reports with the agents (`move_holdings`), so the next Lead to sit reads
  them (`ReportsKept`).
- **B. A failed first start stayed seated.** A start with no Lead to take over from
  is not undone when it fails (`leads.rs:432`), so its never-launched row sits and the
  next message on the same engine retries it. If the setting changed meanwhile, the
  next message used to hand over from that row, a Lead that never ran
  (`NoUnaskedHandoff`). `deliver_lead` now retires such a row (`retire`, `leads.rs:562`)
  and reads the seat again.
- **C. A crash inside a handoff stranded the new row in the seat.** `prepare_start_with`
  inserted the new row, and only after two awaits did `hand_over_lead` mark the old row
  and move the holdings. After a crash the never-launched row sat while the old row held
  everything and, not person-stopped, was revived by a restart wake next to the new one.
  `insert_started_session` (`store/sessions.rs:453`) now writes the row, its Lead mark
  and the handoff in one transaction (`take_over`, `lead_handoffs.rs:151`). A crash
  after it leaves the new row seated and holding, which the next message launches, or
  retires if the setting has moved on.

## Model to code

Paths are under `crates/hyprlayer-core/src/` unless they name another crate.

| Model | Code |
|---|---|
| `NewestLead` | `sitting_lead`, `runtime/agent_control/leads.rs:656` → `newest_lead` `:739` over `replaced_leads` (`store/lead_handoffs.rs:79`). `started_at` is `now_ms()` at insert (`store/sessions.rs:385`), so the latest row is the highest. |
| `Successor`, `Replacement` | `lead_successor` and `lead_replacement`, `store/lead_handoffs.rs:118`, `:71` |
| `Adoptee`, `Holds` | `archived_lead`, `leads.rs:663`; `lead_holds`, `lead_handoffs.rs:105` |
| `MessageLead` | `message_lead`, `leads.rs:203` (seat at `:226`), under `lock_lead` (`:504`). `pc = "idle"` stands for the lock. |
| `Deliver`, retire branch, `Redeliver` | `deliver_lead` `:358`–`:367`: a previous Lead on another engine with no conversation and no harness is retired (`retire`, `:562` → `retire_unlaunched_lead`, `lead_handoffs.rs:49`, one transaction: the handoff into it taken back, the row archived), then the seat is read again (`:366`). |
| `Deliver`, resume branch | `deliver_lead` `:368`–`:381` → `resume_exited_lead` (`:438`). The relaunch with `resume: true` (`:459`) clears person_stopped (`sessions/service.rs`, `launch_driver` :2371), under the row's op lock. |
| `Deliver`, new-row branch | the takeover source (`:383`), `prepare_start_with` (`:389` → `sessions/service.rs:1692`) → `insert_started_session` (`store/sessions.rs:453`): the row, its Lead mark and `take_over` (`lead_handoffs.rs:151`: the old row person-stopped, `move_holdings` `:195` moves agents, worktrees and hyprlayer's held reports, the record) in one transaction. `relink` (`:410`) changes no modeled state. |
| `MarkPrevStopped`, `MoveHoldings`, `TakeBack` | `split_start` only: the two writes and the two-step take back the code made before the transaction. |
| `Launched` | `launch_and_converse` Ok at `leads.rs:419`, the stop of `handoff.from` at `:426`, `deliver_held_notices` at `:430`, and send_session_message's stop of the replaced row at `:319` unless the delivery seated it again (`:315`) |
| `LaunchFailed` | `leads.rs:423` → `retire` (`:562`); a failure with no handoff undoes nothing (`:432`); send_session_message still stops the replaced row (`:319`) |
| `PersonResumes` | the client's ResumeSession, `hyprlayer-server/src/streams.rs:961` |
| `PersonSends`, `Redirect` | `send_session_message`, `leads.rs:243`–`:336`: the seat (`:258`), the replaced row marked person-stopped before delivery (`:286`), delivery (`:290`), its stop on either outcome unless it sits again (`:315`). A plain send unarchives the row (`sessions/service.rs:434`). |
| `Crash`, `RestartWake` | `settle_stale_sessions`, `store/sessions.rs:828`; `check` and `wake_one`, `runtime/sessions/wake.rs:159`, `:197`; `sweep_after_restart`, `runtime/sessions/held.rs`, whose `revive_for_held` resumes a row that an agent's message or a report waits for through `revive_session`, save a goal's session and, for a report alone, one whose last turn was stopped |
| `ChangeSetting` | `set_lead_harness`, `leads.rs:137`, or the global harness it falls back to |
| `RestartLead`; (no action) the reload | `restart_lead`, `leads.rs:471`, under `lock_lead` (`:472`) and the row's op lock, for the Lead that sits only (`:484`). An exited row resumes on its own engine whatever the setting says (`resume_exited_lead` `:438`; the launch clears person_stopped and resends its held reports), which `RestartLead` models, under `Resumes`. A running row relaunches in place (`SessionService::restart_lead`, `sessions/service.rs:395`), as does a send that finds the rules changed (`live_on_current_settings`, `:297`), under its op lock and the Lead lock every send to a Lead holds (`send_session_message`, `message_lead`, the notice `Waiter`'s `wait_out_lead_switch`): a stutter step when it comes back, `LeadExits` when its launch fails. |
| `PersonStops`, `LeadExits` | `stop_by_person`, `sessions/service.rs:718`; `kill_session`, `hyprlayer-server/src/dispatch.rs:1893` |
| `Archive` | `set_archived`, `sessions/service.rs:876`, for a person (dispatch) or an agent (MCP `archive_agent`). A starting row is working (`store/sessions.rs:391`) and a running Lead is refused (`:884`). |
| `LeadSpawns` | `hold_lead_seat`, `leads.rs:513` (`:527`) |
| `Heir`, `Hearer` | `lead_heir`, `leads.rs:605`, over `lead_seat` (`:620`): the `lead_replacement`; else none for the Lead that sits or a running row; else the Lead that sits. `Hearer` follows a forwarded notice (`forward_to`, `runtime/agent_control/wake.rs:1027`), whose own `Waiter` asks `lead_heir` again: at most two hops. |
| `ChildReports` | `Waiter::run`, `runtime/agent_control/wake.rs:952` (lock `:976`, `successor` `:985` → `lead_heir`) → `revive_with` `:1396` → `revive_session`, `runtime/agent_control/spawn.rs:541`; a refusal → `keep_notice` `:902` → `held::keep_for_relaunch`. `held` is the rows with such a report. |

## Bounds and what it leaves out

- Bounds: 4 Lead rows, 1 child, 2 setting changes, 1 crash, both engines. The model
  covers one project and its Lead workstream (the one marked `lead`, never a user's in-place one), with `settings.enabled` on.
- Each config turns on one or two actors. All actors at once (archives, crashes,
  launch failures and resumes) was about 126 million states and 9 minutes before
  the fixes, too slow for `check.sh`. TLC gives one path per rule, so a cause that
  needs actors from two configs can hide behind the ones checked.
- A person's resume and send are one gesture taken while no handoff is in flight.
  ResumeSession takes no Lead lock, so a resume can land mid-handoff, and a client
  that resumes an old Lead without sending leaves it running by design. Neither is
  modeled.
- Opencode Leads (`set_lead_harness` refuses them), remote control, held reports'
  contents and order (`verify-native-chat`'s `LeadNotices.tla` checks those), `lead_summaries` and `predecessor_context`, the goal runner, and
  permission modes are left out. A crash queues a resume for every row, an
  over-approximation of the mid-turn rows and those the sweep finds something held for.
- A child's notice picks who hears it twice: once without the Lead lock when it is
  raised (`hearer`, `runtime/agent_control/notices.rs:914`), and again in its `Waiter`
  under the lock. The model takes only the second. While holdings follow the seat, the
  first names the row that holds the child, so the two agree. `lead_heir` sends to the
  Lead that sits only for a Lead row that holds agents while another row sits (one
  archived by an older server, or one in an archived main workstream). No modeled action
  leads there in the `current` design; broken designs such as `no_adopt` and
  `archive_live` reach that branch.
- A crash inside one SQLite transaction is not modeled: it commits whole or not at
  all. `retire`'s `lead_dirs::remove` after the transaction holds no modeled state.

## Does a change touch the verified code?

Run this from the repo root and read anything it lists against the table above:

```sh
git diff --stat 49f66af266b42c1e08985eb88a2994e3e8208c75 -- \
  crates/hyprlayer-core/src/runtime/agent_control/leads.rs \
  crates/hyprlayer-core/src/runtime/agent_control/wake.rs \
  crates/hyprlayer-core/src/runtime/agent_control/spawn.rs \
  crates/hyprlayer-core/src/runtime/agent_control/notices.rs \
  crates/hyprlayer-core/src/runtime/sessions/service.rs \
  crates/hyprlayer-core/src/runtime/sessions/wake.rs \
  crates/hyprlayer-core/src/runtime/sessions/held.rs \
  crates/hyprlayer-core/src/store/lead_handoffs.rs \
  crates/hyprlayer-core/src/store/sessions.rs \
  crates/hyprlayer-server/src/streams.rs \
  crates/hyprlayer-server/src/dispatch.rs
```

## When a change is intended

1. Find the changed function in the table above and change the matching action and
   its citation. A new path that starts, stops, archives or revives a Lead row is a
   new action, and it gets a row in the table.
2. Break the changed step on purpose (for example, make `MoveHoldings` skip the
   move) and watch `check.sh` report it. Then undo the break.
3. Run `check.sh`. Change `expected.txt` only for the verdicts the change meant to
   move, and say why in the commit.
4. Move the commit in the `git diff` above and the line below forward only once
   the model describes the code at the new commit.

Last confirmed against: `49f66af266b42c1e08985eb88a2994e3e8208c75`.
