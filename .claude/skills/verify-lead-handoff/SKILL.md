---
name: verify-lead-handoff
description: Model-check a project's Lead seat with klaw. Checks which Lead row sits (sitting_lead_id), when a message hands the seat to a new row on another engine, that one Lead runs, and that the agents and worktrees a Lead started follow the Lead that sits, through settings changes, launch failures, server crashes, restart wakes, a person stopping, clearing, resuming or archiving a Lead, and child reports. Use before merging any change to agent_control/leads.rs (message_lead, send_to_lead, send_session_message, deliver_lead, claim_seat, take_claimed_seat, take_seat, stop_other_leads, retire, hold_lead_seat, sitting_lead, lead_that_left, clear_lead), store/lead_handoffs.rs (hand_over_lead, seat_lead, take_over, retire_unlaunched_lead, revert_lead_handoff, move_holdings, sitting_lead_id, GAVE_UP_SEAT, lead_holds, clear_lead, leads_that_left, give_back), Db::insert_started_session or prepare_start_with's Lead lineage, keep_notice in agent_control/wake.rs, set_session_person_stopped, relist_session, restore_lead, retire_lead or the person_stopped clear in SessionService::launch, SessionService::kill_and_see_out, set_archived, revive_session/revive_spawner, the restart waker (sessions/wake.rs), or the Waiter's successor forwarding (lead_heir, lead_seat, and the hearer in agent_control/notices.rs). Also use whenever a Lead switches engine on its own, two Leads run in one project, or a Lead's agents report to the wrong Lead.
---

# Verify Lead handoff

Each project has one Lead seat. The code decides who sits with `sitting_lead`
(`leads.rs:891`): of the Lead rows that are neither archived, cleared nor taken over
from (`GAVE_UP_SEAT`), the one with the latest `started_at`. When the next message
finds that row on an engine other than the Lead engine setting, `deliver_lead`
(`leads.rs:428`) starts a new row on the configured engine and, in the same
transaction, marks the old one person-stopped and moves its agents, worktrees and
held reports across, then launches. A row on the wrong engine that never ran is
retired first and the seat goes back to the Lead it took over from. With no Lead
sitting, the new row takes over from the newest archived or cleared Lead that still
holds something (`lead_that_left`, `:897`). Reopening an old Lead's chat runs it but does not
seat it. Your send does, when nobody sits or an older reopened Lead does: `take_seat`
(`:599`) gives it the seat and all that other Leads hold, and `stop_other_leads`
(`:619`) stops the rest, both only once the send is accepted. Otherwise the send goes to the Lead that sits. [`lead_handoff.rs`](../../../crates/hyprlayer-verify/src/models/lead_handoff.rs) models one project's Lead rows through those steps and
everything else that touches them.

## The rules

| Rule | In one sentence | The harm when it breaks |
|---|---|---|
| `NoUnaskedHandoff` | A Lead changes engine only when the Lead engine setting has changed since the Lead you last talked to. | The Lead switches engine on its own: a fresh Lead with none of the conversation, on an engine you didn't pick. |
| `OneLiveLead` | Once no handoff or send is in flight, at most one Lead runs per project. | Two Leads act on one project and spawn and merge at once. |
| `HoldingsFollowSeat` | Once no handoff or send is in flight, every agent and worktree a Lead started belongs to the row `sitting_lead` returns. | Agents report to a Lead that no longer sits, so the Lead that sits loses track of them, and their reports are dropped or wake the wrong Lead. |
| `SeatedLeadHolds` | The same, whenever a Lead sits. It leaves out the time between archiving the Lead that sits and the next message, which `HoldingsFollowSeat` counts. | The Lead that sits never gets what an archived Lead started. |
| `ReportsKept` | No child's report to a Lead is thrown away. One the Lead could not take waits on a row nobody has taken over from, and once nothing is in flight no running row still has one waiting. | A child finishes while its Lead is stopped or archived, and no Lead ever hears. |
| `NothingMovesEarly` | Nothing moves for a send that is turned down, the Lead that sits runs on until the new one has started, and restoring an archived chat never unseats it. | A send that fails, or a click on Restore, takes the seat from the Lead that works. |
| `ClearedStaysCleared` | Only in the configs with `clear`: a Lead whose chat you cleared takes no message, wake or restart until you reopen that chat. | You clear the chat, and the next message goes on in the old conversation. |
| `NoResumeWhileStopping` | Only in the configs with `stopping`: no message or resume attaches to or launches beside a Lead whose stopped process is still exiting. | You stop the Lead and message it right away, and the message attaches to the dying process or overlaps it. |
| `IncidentUnreachable` | Only in the `archive` configs: the user's incident (a stale codex Lead, the claude Lead stopped and archived, then a message hands over from codex). | The Lead switches engine on its own. |
| `TypeOK` | Only existing rows are named, a Lead is taken over by a later one, and with nothing in flight no switch or send is left open. | A finished switch still counts as open, and the next one acts on the wrong row. |

## Run it

```sh
.claude/skills/verify-lead-handoff/check.sh
```

It runs on this machine, on half its threads (`HYPRLAYER_VERIFY_THREADS` sets another
number). It checks each config's rules in one walk of its states, prints
`<PASS|FAIL> <design>-<actors> <rule>` lines, compares them with `expected.txt`, and
exits non-zero on any difference. The largest config has about 67 million states, and the whole
run takes about 20 seconds once built, nearly all of it in the `restore` configs. Rows that can only go on alike count as one
(`without_dead_values`); `--audit 300000 --only TEXT` checks that this changes nothing. `--only TEXT` checks the configs whose name
contains TEXT and compares nothing. `--configs` prints each config's constants and rules.

**When a rule fails,** its shortest path is kept in
`target/verify/lead-handoff/<config>.<rule>.txt` (`--out DIR` moves it), in the user's
words, with each action and state. It is printed too when `expected.txt` does not expect
the failure. `say` and `scene` in the model give the words: add a line there for any new
action. The row bound leaves states where nothing can happen, so a deadlock is not an error.

## Configs

The configs are in the model's `checks()`, and the name of each is `<design>-<actors>`. A design is the code, or the code
with one step broken; in the model it is a `Design`, named in brackets below. The actors are the events turned on in addition to the base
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
| `current-crash_launchfail_resume` | a crash, launch failures and reopened chats together | all PASS |
| `current-archive_crash_launchfail` | archiving, a crash and launch failures together | FAIL `HoldingsFollowSeat` only (finding A) |
| `current-archive_launchfail_resume` | archiving, launch failures and reopened chats together | FAIL `HoldingsFollowSeat` only (finding A) |
| `current-archive_restore_resume` | archiving, restoring an archived Lead's chat and reopened chats together | FAIL `HoldingsFollowSeat` only (finding A) |
| `current-archive_crash_launchfail_restore` | archiving, restoring, a crash and launch failures together | FAIL `HoldingsFollowSeat` only (finding A) |
| `current-clear` | a person clearing a listed Lead's chat, running or not | FAIL `HoldingsFollowSeat` only: the gap before the next message (finding A, by design) |
| `current-clear_launchfail_resume` | clearing, launch failures and reopened chats together | FAIL `HoldingsFollowSeat` only (finding A) |
| `current-clear_crash_launchfail` | clearing, a crash and launch failures together | FAIL `HoldingsFollowSeat` only (finding A) |
| `current-archive_clear_launchfail_restore` | archiving, restoring, clearing and launch failures together | FAIL `HoldingsFollowSeat` only (finding A) |
| `current-stopping` | stopping a Lead leaves its process exiting (`Stopping`) until `StoppingExits`, while messages wait and archives refuse | FAIL `HoldingsFollowSeat` only (finding A) |
| `resume_stopping-stopping` (`ResumesStoppingLead`) | messaging a stopping Lead treats it as live instead of waiting for exit, as before the #812 fix | FAIL `NoResumeWhileStopping` |
| `clear_stops-clear` (`ClearOnlyStops`) | clearing only stops the Lead, as before the fix, so it keeps the seat | FAIL `ClearedStaysCleared` |
| `clear_early-clear` (`ClearsBeforeExit`) | clearing gives back the Lead lock while the old harness still exits, as before the fix | FAIL `ClearedStaysCleared`, and `HoldingsFollowSeat` (finding A) |
| `clear_reseats-clear_launchfail` (`ReseatsClearedOnFailure`) | a new Lead that fails to start gives the cleared one its seat back | FAIL `ClearedStaysCleared`, and `HoldingsFollowSeat` (finding A) |
| `seat_any-archive` (`SeatsReplacedRows`) | the seat keeps a replaced row, as before the fix | FAIL `NoUnaskedHandoff`, `IncidentUnreachable`, `SeatedLeadHolds`, and since #510's `lead_heir` also `ReportsKept`: a stopped Lead's report goes to its archived successor, whose heir is the replaced row that still sits, so the report comes back to the replaced row and waits there (the code forwards between the two rows; `hearer` stops after two hops) |
| `archive_live-archive` (`ArchivesRunningLeads`) | a running Lead can be archived, as before the fix | FAIL `OneLiveLead`, `SeatedLeadHolds` |
| `no_adopt-archive` (`AdoptsFromNobody`) | a new Lead takes over nothing from an archived one, as before the fix | FAIL `SeatedLeadHolds` |
| `no_retire-resume_launchfail` (`LeavesReplacedRowRunning`) | a failed redirect leaves the replaced row running and unmarked, as before the fix | FAIL `OneLiveLead`, `SeatedLeadHolds` |
| `keep_from-calm` (`KeepsPreviousRunning`) | the old Lead is not stopped after a handoff (`leads.rs:555`) | FAIL `OneLiveLead` |
| `relaunch_seats-archive_launchfail_resume` (`SeatsOnRelaunch`) | reopening a replaced Lead's chat seats it, and nothing moves to it or stops the others, as before the fix | FAIL `OneLiveLead`, `NoUnaskedHandoff`, `SeatedLeadHolds`, `HoldingsFollowSeat` |
| `early_seat-archive_launchfail_resume` (`SeatsBeforeAccepting`) | a send takes the seat and stops the others before it is accepted, as before the fix | FAIL `NothingMovesEarly`, and `HoldingsFollowSeat` (finding A) |
| `restore_seats-archive_restore_resume` (`SeatsOnRestore`) | restoring a chat only takes it out of the archive, so the newest row sits, as before the fix | FAIL `NothingMovesEarly`, `OneLiveLead`, `NoUnaskedHandoff`, `SeatedLeadHolds`, `HoldingsFollowSeat` |
| `no_move-calm` (`MovesNoHoldings`) | `move_holdings` moves nothing (`lead_handoffs.rs:388`) | FAIL `HoldingsFollowSeat`, `SeatedLeadHolds` |
| `split_start-crash` (`WritesHandoffAfterRow`) | the new row is written before the handoff, two awaits apart, as before the fix | FAIL `OneLiveLead`, `HoldingsFollowSeat`, `SeatedLeadHolds` |
| `from_unlaunched-archive_launchfail` (`HandsOverFromUnlaunched`) | a row that never ran on the wrong engine is handed over from, as before the fix | FAIL `NoUnaskedHandoff`, `HoldingsFollowSeat` |
| `drop_stopped-archive` (`DropsReportsToStoppedLeads`) | `keep_notice` throws away a report to a Lead a person stopped, as before the fix | FAIL `HoldingsFollowSeat`, `ReportsKept` |

`seat_any`, `archive_live`, `no_retire` and `split_start` break the code as it was before `take_seat`
(`predates_take_seat`), which would hide some of what they show.

`TypeOK` must PASS everywhere. Each broken design must keep failing the rules
listed: it shows that the rule catches the bug its step prevents. When an open
finding is fixed, its current-config lines move to PASS. Change `expected.txt` in
the same commit.

## Findings

#1 (the user's incident), #2 and #4 are fixed and guarded
by `seat_any`, `archive_live`, `no_adopt` and `no_retire`; B, C and A's lost reports
are fixed and guarded by `from_unlaunched`, `split_start` and `drop_stopped`; D and E
by `relaunch_seats`.

- **A. Reports in the gap after archiving or clearing the Lead that sits.** Until the next
  message seats a Lead that takes over, the agents still belong to the archived or cleared row
  (`HoldingsFollowSeat`, by design: nothing seats a Lead without a message). A
  report that finds it `revive_session` refuses used to be dropped by `keep_notice`
  (`runtime/agent_control/wake.rs:947`) if a person stopped that Lead, which the
  desktop's stop does. `keep_notice` now holds it for any Lead row, and the handoff
  moves held reports with the agents (`move_holdings`), so the next Lead to sit reads
  them (`ReportsKept`).
- **B. A failed first start stayed seated.** A start with no Lead to take over from
  is not undone when it fails (`leads.rs:563`), so its never-launched row sits and the
  next message on the same engine retries it. If the setting changed meanwhile, the
  next message used to hand over from that row, a Lead that never ran
  (`NoUnaskedHandoff`). `deliver_lead` now retires such a row (`retire`, `leads.rs:794`)
  and reads the seat again.
- **C. A crash inside a handoff stranded the new row in the seat.** `prepare_start_with`
  inserted the new row, and only after two awaits did `hand_over_lead` mark the old row
  and move the holdings. After a crash the never-launched row sat while the old row held
  everything and, not person-stopped, was revived by a restart wake next to the new one.
  `insert_started_session` (`store/sessions.rs:557`) now writes the row, its Lead mark
  and the handoff in one transaction (`take_over`, `lead_handoffs.rs:348`). A crash
  after it leaves the new row seated and holding, which the next message launches, or
  retires if the setting has moved on.

- **D. Two Leads ran after you reopened two old chats.** A replaced Lead is one with a handoff away from it and a
  person_stopped mark, and any relaunch cleared the mark. Switch the engine twice, archive Lead 3, then reopen
  Leads 1 and 2 and send to each: each relaunch seated its row with no handoff, so Lead 1 ran on beside Lead 2
  (`OneLiveLead`) and could start agents. Once Lead 2 was stopped it counted as replaced again, Lead 1 sat, and the
  next message switched engines (`NoUnaskedHandoff`). Now a relaunch keeps the mark while the handoff stands
  (`set_session_person_stopped`), and only a send seats the row: `seat_lead` takes the handoffs away from it back and
  takes over from the Lead that sat, in one transaction, once the send is accepted (`early_seat`). Only the Lead that sits may change anything
  (`hold_lead_seat`, and `authorize` in `hyprlayer-server/src/agent_access.rs`).
- **E. A reopened Lead didn't get an archived one's worktrees.** The archived Lead's agents answered to the one that
  sat, but its worktrees did not (`SeatedLeadHolds`). `seat_lead` moves what every other Lead of the workstream holds.

- **F. Restoring an archived chat took the seat.** Archive Lead 2, lead again from Lead 1, then restore Lead 2:
  the newest row sat, so the working Lead 1 was refused everything. `restore_seats` guards it.

- **G. Clearing the chat kept the conversation.** The desktop's Clear only stopped the Lead, which kept its seat, so
the next message resumed it (`ClearedStaysCleared`). `clear_lead` also takes its seat, with `sessions.lead_waits`.
`clear_stops` and `clear_reseats` guard it.

- **H. A send into a cleared Lead that was still exiting took the seat back.** `clear_lead` asked the harness to stop and
returned. Until it had gone, a tab that still showed the chat could send into it: nobody sat, so the send seated it
(`takes_over`). `clear_lead` now holds the Lead lock until the harness has exited (`kill_and_see_out`), and a send after
that is refused. `clear_early` guards it.

The other writes that could change who sits do not. Deleting takes an archived row and leaves its handoffs, so
what it replaced stays replaced. Archiving the Lead that sits leaves only replaced or waiting rows, so no other
sits before a message. Startup repair (`settle_stale_sessions`, `fail_unlaunched_sessions`) keeps Lead rows, marks
and archive. Nothing imports Leads, and a project has one active Lead workstream at a time. A send with Lead
switched off lists an archived Lead only when no other sits (`relist_session`).

## Model to code

Paths are under `crates/hyprlayer-core/src/` unless they name another crate.

| Model | Code |
|---|---|
| `newest_lead` | `sitting_lead`, `runtime/agent_control/leads.rs:892` → `Db::sitting_lead_id` (`store/lead_handoffs.rs:253`), one query over `GAVE_UP_SEAT` (`:23`); what marks a letter between Leads as read asks the same query (`project_sitting_lead`, `:270`). `started_at` is `now_ms()` at insert (`store/sessions.rs:466`), so the latest row is the highest. |
| `successor`, `replacement` | `lead_successor` and `lead_replacement`, `store/lead_handoffs.rs:234`, `:155` |
| `adoptee`, `holders` | `lead_that_left`, `leads.rs:902`, over `leads_that_left`, `lead_handoffs.rs:173`; `lead_holds`, `lead_handoffs.rs:221` |
| `MessageLead` | `message_lead`, `leads.rs:249`, and `send_to_lead`, a Lead tab's first message with what its bar shows, both through `send_lead` (seat at `:305`), under `lock_lead` (`:731`). `Phase::Idle` stands for the lock. |
| `retire_unlaunched`, `Redeliver` | `deliver_lead` `:450`–`:460`: a previous Lead on another engine with no conversation and no harness is retired (`retire`, `:793` → `retire_unlaunched_lead`, `lead_handoffs.rs:71`, one transaction: the handoff into it taken back, the row archived), then the seat is read again (`leads.rs:459`). |
| `relaunch` | `deliver_lead`, `leads.rs:461`–`:485` → `resume_exited_lead` (`:639`). The relaunch with `resume: true` (`:660`) clears person_stopped (`sessions/service.rs`, `launch_driver` :3321) and any queued wake (`:3215`), under the row's op lock, and the send takes the row out of the archive, with the seat once it is accepted (`send`, `:493`). `Relaunch::Fails` moves nothing. |
| `start_new_lead` | the takeover source (`leads.rs:491`), `prepare_start_with` (`:507` → `sessions/service.rs:2357`) → `insert_started_session` (`store/sessions.rs:557`): the row, its Lead mark and `take_over` (`lead_handoffs.rs:348`: the old row person-stopped, `move_holdings` `:388` moves agents, worktrees and hyprlayer's held reports, the record) in one transaction. `relink` (`leads.rs:536`) changes no modeled state. A send into a reopened chat that would take the seat, on another engine than the setting, hands over from the Lead that sits, not from that chat (`:360`); only the background comes from the chat (`:495`). |
| `MarkPrevStopped`, `MoveHoldings`, `TakeBack` | `split_start` only: the two writes and the two-step take back the code made before the transaction. |
| `Launched` | `launch_and_converse` Ok at `leads.rs:545`, `take_seat` at `:550`, `stop_other_leads` at `:554`, `deliver_held_notices` at `:559` |
| `LaunchFailed` | `leads.rs:549` → `retire` (`:793`), which gives a running Lead the reports it gets back (`:805`); a failure with no handoff undoes nothing (`:562`); send_session_message still stops the row the message was sent into, unless it sits (`:394`) |
| `PersonResumes` | the client's ResumeSession, `hyprlayer-server/src/streams.rs:1016`. It looks at no other Lead, and `launch` keeps the mark of a replaced one (`set_session_person_stopped`, `store/sessions.rs:1011`), so it does not sit |
| `PersonSends`, `Redirect` | `send_session_message`, `leads.rs:309`–`:420`: the seat (`:325`), whether the row takes it over (`:328`), a replaced row marked person-stopped before delivery (`:358`), delivery (`:366`), its stop on either outcome unless it sits again (`:394`). A row that leads goes to `SessionService::send`, which takes the seat and stops the others (`take_claimed_seat`, `leads.rs:583`) once the send is accepted: after the relaunch and `reserve_turn`, before the harness gets it (`sessions/service.rs:497`). A send to a row that has exited is refused (`require_live`) |
| `SendTurnedDown` | `StaleTranscript` from `reserve_turn` (`sessions/service.rs:492`) or `reserve_user_turn` (`leads.rs:346`), or a relaunch that fails (`live_on_current_settings`) or a Lead running above the mode a tab showed (`runs_within`, `LeadModeHigher`) before either: nothing has moved. That mode is checked once more after the seat step, under `lead_clearance`; only `send_to_lead` asks for it, and only of the Lead that already sits and holds everything, so a refusal there moves no seat or holding, though another reopened Lead may have been stopped. That relaunch already opens a codex sandbox for the worktrees the seat brings (`claim_seat`, `leads.rs:568`; `codex_sandbox_roots`); if the send is turned down, the next one narrows it |
| `Crash`, `RestartWake` | `settle_stale_sessions`, `store/sessions.rs:1101`; `check` and `wake_one`, `runtime/sessions/wake.rs:203`, `:258`, which skip a row with no turn cut off (`:223`), an archived one (`:214`) and one a person stopped (`:268`); `sweep_after_restart`, `runtime/sessions/held.rs`, whose `revive_for_held` resumes a row that an agent's message or a report waits for through `revive_session`, save a goal's session and, for a report alone, one whose last turn was stopped |
| `ChangeSetting` | `set_lead_harness`, `leads.rs:183`, or the global harness it falls back to |
| `RestartLead`; (no action) the reload | `restart_lead`, `leads.rs:699`, under `lock_lead` (`:699`) and the row's op lock, for the Lead that sits only (`:711`). An exited row resumes on its own engine whatever the setting says (`resume_exited_lead` `:639`; the launch clears person_stopped and resends its held reports), which `RestartLead` models, under `Resumes`. A running row relaunches in place (`SessionService::restart_lead`, `sessions/service.rs:432`), as does a send that finds the rules changed (`live_on_current_settings`, `:329`), under its op lock and the Lead lock every send to a Lead holds (`send_session_message`, `message_lead`, the notice `Waiter`'s `wait_out_lead_switch`): a stutter step when it comes back, `LeadExits` when its launch fails. |
| `PersonStops`, `LeadExits`, `StoppingExits` | `stop_by_person`, `sessions/service.rs` (`mark_stopping`, process exits asynchronously via `spawn_relay` → `registry.remove`); `kill_session`, `hyprlayer-server/src/dispatch.rs` |
| `Archive` | `set_archived`, `sessions/service.rs`, for a person (dispatch) or an agent (MCP `archive_agent`). Refuses while `has_process` is true (running or stopping) so a dying process cannot hold files open. |
| `Restore`, `Lead::waits` | `set_archived` with `false` → `restore_lead`, `leads.rs:590` → `Db::restore_lead`, `lead_handoffs.rs:122`, one transaction under the Lead lock and `lead_clearance`. While another Lead sits the row is listed with `sessions.lead_waits` set and marked person-stopped, and `GAVE_UP_SEAT` leaves it out of the seat until a send takes it (`seat`, `lead_handoffs.rs:302`). With no Lead sitting it takes the seat and all that others hold, unless it was replaced. Archiving it clears `lead_waits` |
| `Clear`, `ClearedExits` | `clear_lead`, `leads.rs:672` → `Db::clear_lead`, `lead_handoffs.rs:105`, one transaction under the Lead lock, the row's op lock and `lead_clearance`: the row person-stopped with `sessions.lead_waits` set. `kill_and_see_out` (`sessions/service.rs`) then stops a running harness and waits until it has exited, by force after 10 s. `Phase::Clearing` is that wait, with the Lead lock held |
| `SendsToCleared` | `send_session_message` from a tab that hasn't heard of the clear. It takes the Lead lock, so it comes after the exit and `require_live` refuses it: only `clear_early` reaches this action |
| `cleared`, `kept_chat` | only for the rule: which rows were cleared, and whether one ran again without being reopened |
| `reseat` | `give_back`, `lead_handoffs.rs:373`: the handoff's source leads again, unless `lead_waits` is set |
| `take_seat` | `take_seat`, `leads.rs:601` → `seat_lead`, `lead_handoffs.rs:92`, one transaction, for a row that has accepted a send and a new Lead that has started |
| `stop_others` | `stop_other_leads`, `leads.rs:621`: every running Lead row of the project but the one that sits |
| `LeadSpawns` | `hold_lead_seat`, `leads.rs:741`: only the Lead that sits, also while a reopened chat waits for its send |
| `heir`, `hearer` | `lead_heir`, `leads.rs:842`, over `lead_seat` (`:856`): the `lead_replacement`; else none for the Lead that sits or a running row; else the Lead that sits. `hearer` follows a forwarded notice (`forward_to`, `runtime/agent_control/wake.rs:1133`), whose own `Waiter` asks `lead_heir` again: at most two hops. |
| `ChildReports` | `Waiter::run`, `runtime/agent_control/wake.rs:1024` (lock `:1054`, `successor` `:1058` → `lead_heir`) → `revive_with` `:1499` → `revive_session`, `runtime/agent_control/spawn.rs:588`; a refusal → `keep_notice`, `runtime/agent_control/wake.rs:947`, → `held::keep_for_relaunch`. `reports_held` is the rows with such a report. |

Each action is one step where the code makes it one: a write or transaction, or what a send does
under the project's Lead lock between two awaits. An action's `Relaunch::Works` and
`Relaunch::Fails` are the two outcomes of relaunching an exited Lead.

| Value | Stands for |
|---|---|
| `rows`, `leads` | the project's Lead rows in its main workstream, numbered from 1 in insert order |
| `Lead::engine`, `archived`, `person_stopped` | `sessions.harness`, `archived_at IS NOT NULL`, `person_stopped_at IS NOT NULL` |
| `Lead::live`, `has_run` | a running harness (`SessionService::is_live`); `provider_session_id IS NOT NULL`: it has launched once |
| `Lead::handed_to` | the unreverted `lead_handoffs` rows from this row. A later handoff always goes to a newer row, so the latest one is the highest |
| `holders` | the Lead a child agent and its worktree belong to (`parent_session_id`, `pty_agents.spawned_by`, `lead_worktree_owners`) |
| `setting` | `settings.harness(project)`, the Lead engine setting |
| `wakes` | the `pending_wakes` a crash left for the rows it cut off, and the rows the sweep finds a report held for |
| `Lead::has_no_turn` | a person reopened the chat and has sent nothing yet, so a restart does not wake it |
| `phase` | where the project's one `deliver_lead`, or a person's send, is |
| `previous`, `new`, `sent_into` | `deliver_lead`'s previous Lead, the row it started, and the row a person resumed to send into |
| `reports_held` | rows with a child's report in `held_messages`. A row that runs has been given its reports: `held::resend` at a relaunch, `deliver_held_notices` after a takeover (`leads.rs:413`, `:482`, `:558`) |
| `last_engine`, `unasked`, `lost`, `moved_early` | not in the code, only for the rules: the engine of the Lead you last talked to: one that took your message and ran, or the one whose chat you send into, a handoff that began while the setting matched it, a report thrown away, and a seat, holding or running Lead lost to a send not yet accepted |

## Bounds and what it leaves out

- Bounds: 4 Lead rows, 1 child, 2 setting changes, 1 crash, both engines. The model
  covers one project and its Lead workstream (the one marked `lead`, never a user's in-place one), with `settings.enabled` on. With it off a send seats nobody, and `relist_session` (`store/sessions.rs`) keeps an
  archived Lead out of the list while another sits.
- Archives, crashes and reopened chats are never on together: with all four actors there are over 20 million
  states and the check takes over 3 s. The checker gives one path per rule, so a second cause
  of a failure can hide behind the first.
- A person's resume and send are one gesture taken while no handoff is in flight.
  ResumeSession takes no Lead lock, so a resume can land mid-handoff, and a client
  that resumes an old Lead without sending leaves it running by design, able to change
  nothing until the next message to the Lead stops it. Neither is modeled.
- Known limit: when the harness of the chat you send into dies between the reservation and the hand-over, the
  seat has moved and the send still fails. One Lead can act throughout, and sending again relaunches it.
- A restore that seats a Lead counts as talking to it (`last_engine`): if its engine is not the setting, the next
  message hands over from it, as for any Lead that sits.
- Opencode Leads (`set_lead_harness` refuses them), remote control, held reports'
  contents and order (`verify-native-chat`'s `lead_notices.rs` checks those), `lead_summaries` and `predecessor_context`, the goal runner, and
  permission modes are left out. A crash wakes every running row that may have had
  a turn, and every row with a report held; a row the sweep revives for another Lead's message is left out.
- A child's notice picks who hears it twice: once without the Lead lock when it is
  raised (`hearer`, `runtime/agent_control/notices.rs:1311`), and again in its `Waiter`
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
cargo xtask verify diff lead-handoff 6a4d09c34ffb5173294a34c6acb40f27ae031641
```

## When a change is intended

1. Find the changed function in the table above and change the matching action and
   its citation. A new path that starts, stops, archives or revives a Lead row is a
   new action, and it gets a row in the table.
2. Break the changed step on purpose (for example, make `retire_unlaunched` skip
   `move_holdings`: `current-crash` then fails `HoldingsFollowSeat` and `SeatedLeadHolds`) and watch `check.sh` report it. Then undo the break.
3. Run `check.sh`. Change `expected.txt` only for the verdicts the change meant to
   move, and say why in the commit.
4. Move the commit in the `verify diff` above and the line below forward only once
   the model describes the code at the new commit.

Last confirmed against: `6a4d09c34ffb5173294a34c6acb40f27ae031641`.
