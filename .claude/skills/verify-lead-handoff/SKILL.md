---
name: verify-lead-handoff
description: Model-check a project's Lead seat with TLA+. Checks which Lead row sits (newest_lead, replaced_leads), when a message hands the seat to a new row on another engine, that one Lead runs, and that the agents and worktrees a Lead started follow the Lead that sits, through settings changes, launch failures, server crashes, restart wakes, a person stopping, resuming or archiving a Lead, and child reports. Use before merging any change to agent_control/leads.rs (message_lead, send_session_message, deliver_lead, hand_over_lead, take_back_lead, hold_lead_seat, sitting_lead, archived_lead, newest_lead), store/lead_handoffs.rs (replaced_leads, lead_holds), set_session_person_stopped or the person_stopped clear in SessionService::launch, set_archived, revive_session/revive_spawner, the restart waker (sessions/wake.rs), or the Waiter's successor forwarding. Also use whenever a Lead switches engine on its own, two Leads run in one project, or a Lead's agents report to the wrong Lead.
---

# Verify Lead handoff

Each project has one Lead seat. The code decides who sits with `sitting_lead`
(`leads.rs:557`): of the Lead rows that are neither archived nor taken over from
(`replaced_leads`), the one with the latest `started_at`. When the next message
finds that row on an engine other than the Lead engine setting, `deliver_lead`
(`leads.rs:333`) starts a new row on the configured engine, marks the old one
person-stopped, moves its agents and worktrees across, and launches. With no Lead
sitting, the new row takes over from the newest archived Lead that still holds
something (`archived_lead`, `:564`). `LeadHandoff.tla` models one project's Lead rows through those steps and
everything else that touches them.

## The rules

| Rule | In one sentence | The harm when it breaks |
|---|---|---|
| `NoUnaskedHandoff` | A Lead changes engine only when the Lead engine setting has changed since the Lead you last talked to. | The Lead switches engine on its own: a fresh Lead with none of the conversation, on an engine you didn't pick. |
| `OneLiveLead` | Once no handoff or send is in flight, at most one Lead runs per project. | Two Leads act on one project and spawn and merge at once. |
| `HoldingsFollowSeat` | Once no handoff or send is in flight, every agent and worktree a Lead started belongs to the row `newest_lead` returns. | Agents report to a Lead that no longer sits, so the Lead that sits loses track of them, and their reports are dropped or wake the wrong Lead. |
| `SeatedLeadHolds` | The same, whenever a Lead sits. It leaves out the time between archiving the Lead that sits and the next message, which `HoldingsFollowSeat` counts. | The Lead that sits never gets what an archived Lead started. |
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
| `current-resume` | a person reopening any Lead's chat and sending to it | all PASS |
| `current-resume_launchfail` | both | all PASS |
| `current-archive` | a person or an agent archiving an exited Lead (a running one is refused) | FAIL `HoldingsFollowSeat` only: the gap before the next message (open finding A) |
| `current-archive_launchfail` | archiving and launch failures | FAIL `NoUnaskedHandoff`, `HoldingsFollowSeat` (open findings A, B) |
| `current-crash` | one server crash at any await, then restart wakes | FAIL all but `TypeOK` (open finding C) |
| `seat_any-archive` | the seat keeps a replaced row, as before the fix | FAIL `NoUnaskedHandoff`, `IncidentUnreachable`, `SeatedLeadHolds` |
| `archive_live-archive` | a running Lead can be archived, as before the fix | FAIL `OneLiveLead`, `SeatedLeadHolds` |
| `no_adopt-archive` | a new Lead takes over nothing from an archived one, as before the fix | FAIL `SeatedLeadHolds` |
| `no_retire-resume_launchfail` | a failed redirect leaves the replaced row running and unmarked, as before the fix | FAIL `OneLiveLead`, `SeatedLeadHolds` |
| `keep_from-calm` | the old Lead is not stopped after a handoff (`leads.rs:440`) | FAIL `OneLiveLead` |
| `no_move-calm` | `move_holdings` moves nothing (`lead_handoffs.rs:127`) | FAIL `HoldingsFollowSeat`, `SeatedLeadHolds` |

`TypeOK` must PASS everywhere. Each broken design must keep failing the rules
listed: it shows that the rule catches the bug its step prevents. When an open
finding is fixed, its current-config lines move to PASS. Change `expected.txt` in
the same commit.

## Open findings at the sync commit

The model found four bugs; #1 (the user's incident), #2 and #4 are fixed and guarded
by `seat_any`, `archive_live`, `no_adopt` and `no_retire`. These remain:

- **A. Reports in the gap after archiving the Lead that sits.** Until the next
  message seats a Lead that takes over, the agents still belong to the archived row
  (`HoldingsFollowSeat`). A report that finds it `revive_session` refuses, and
  `keep_notice` (`runtime/agent_control/wake.rs:902`) drops it if a person stopped
  that Lead, which the desktop's stop does.
- **B. A failed first start stays seated.** A start with no Lead to take over from
  is not undone when it fails (`leads.rs:446`), so its never-launched row sits. If
  the setting is changed back meanwhile, the next message hands over from a Lead
  that never ran (`NoUnaskedHandoff` in `current-archive_launchfail`). The row is kept
  so the next message retries the start.
- **C. A crash inside a handoff strands the new row in the seat.** `prepare_start_with`
  (`leads.rs:391`) inserts the new row before `hand_over_lead` (`:520`, `:523`) marks
  the old row and moves the holdings, and awaits separate them. After a crash the
  never-launched row sits while the old row holds everything and, not person-stopped,
  is revived by a restart wake next to the new one.

## Model to code

Paths are under `crates/hyprlayer-core/src/` unless they name another crate.

| Model | Code |
|---|---|
| `NewestLead` | `sitting_lead`, `runtime/agent_control/leads.rs:557` → `newest_lead` `:628` over `replaced_leads` (`store/lead_handoffs.rs:73`). `started_at` is `now_ms()` at insert (`store/sessions.rs:394`), so the latest row is the highest. |
| `Successor`, `Replacement` | `lead_successor` and `lead_replacement`, `store/lead_handoffs.rs:100`, `:65` |
| `Adoptee`, `Holds` | `archived_lead`, `leads.rs:564`; `lead_holds`, `lead_handoffs.rs:87` |
| `MessageLead` | `message_lead`, `leads.rs:202` (seat at `:225`), under `lock_lead` (`:459`). `pc = "idle"` stands for the lock. |
| `Deliver`, resume branch | `deliver_lead` `:351`–`:382`. The relaunch with `resume: true` (`:356`) clears person_stopped (`sessions/service.rs:2235`). |
| `Deliver`, new-row branch | the takeover source (`:385`), `prepare_start_with` (`:391` → `sessions/service.rs:1667` insert, `:1687` lead) |
| `MarkPrevStopped` | `hand_over_lead`, `leads.rs:517` (`:520`) |
| `MoveHoldings` | `leads.rs:523` → `Db::hand_over_lead`, `lead_handoffs.rs:26` (one transaction). `reassign_notices` (`:525`) and `relink` (`:526`) change no modeled state. |
| `Launched` | `launch_and_converse` Ok at `leads.rs:421`, the stop of `handoff.from` at `:440`, and send_session_message's stop of the replaced row at `:314` |
| `LaunchFailed`, `TakeBack` | `leads.rs:424`–`:436` and `take_back_lead` `:530` (`revert_lead_handoff`, `lead_handoffs.rs:50`); a failure with no handoff undoes nothing (`:446`); send_session_message still stops the replaced row (`:314`) |
| `PersonResumes` | the client's ResumeSession, `hyprlayer-server/src/streams.rs:1052` |
| `PersonSends`, `Redirect` | `send_session_message`, `leads.rs:242`–`:324`: the seat (`:256`), the replaced row marked person-stopped before delivery (`:282`), delivery (`:289`), its stop on either outcome (`:314`). A plain send unarchives the row (`sessions/service.rs:374`). |
| `Crash`, `RestartWake` | `settle_stale_sessions`, `store/sessions.rs:743`; `check` and `wake_one`, `runtime/sessions/wake.rs:159`, `:207` |
| `ChangeSetting` | `set_lead_harness`, `leads.rs:136`, or the global harness it falls back to |
| `PersonStops`, `LeadExits` | `stop_by_person`, `sessions/service.rs:644`; `kill_session`, `hyprlayer-server/src/dispatch.rs:1851` |
| `Archive` | `set_archived`, `sessions/service.rs:802`, for a person (dispatch) or an agent (MCP `archive_agent`). A starting row is working (`store/sessions.rs:400`) and a running Lead is refused (`:810`). |
| `LeadSpawns` | `hold_lead_seat`, `leads.rs:468` (`:482`) |
| `ChildReports` | `Waiter::run`, `runtime/agent_control/wake.rs:952` (lock `:970`, successor `:979`) → `revive_with` `:1364` → `revive_session`, `runtime/agent_control/spawn.rs:533` |

## Bounds and what it leaves out

- Bounds: 4 Lead rows, 1 child, 2 setting changes, 1 crash, both engines. The model
  covers one project and its main workstream, with `settings.enabled` on.
- Each config turns on one or two actors. All actors at once (archives, crashes,
  launch failures and resumes) was about 126 million states and 9 minutes before
  the fixes, too slow for `check.sh`. TLC gives one path per rule, so a cause that
  needs actors from two configs can hide behind the ones checked.
- A person's resume and send are one gesture taken while no handoff is in flight.
  ResumeSession takes no Lead lock, so a resume can land mid-handoff, and a client
  that resumes an old Lead without sending leaves it running by design. Neither is
  modeled.
- Opencode Leads (`set_lead_harness` refuses them), remote control, held notices'
  contents, `lead_summaries` and `predecessor_context`, the goal runner, and
  permission modes are left out. Wakes after a crash are queued for every running
  row, an over-approximation of mid-turn rows.
- A crash inside one blocking DB closure (`prepare_start_with`'s inserts,
  `take_back_lead`'s two writes) is not modeled. Each is treated as one step.

## Does a change touch the verified code?

Run this from the repo root and read anything it lists against the table above:

```sh
git diff --stat ad230052d7b44842c25a5e50485f38dd185bb54b -- \
  crates/hyprlayer-core/src/runtime/agent_control/leads.rs \
  crates/hyprlayer-core/src/runtime/agent_control/wake.rs \
  crates/hyprlayer-core/src/runtime/agent_control/spawn.rs \
  crates/hyprlayer-core/src/runtime/sessions/service.rs \
  crates/hyprlayer-core/src/runtime/sessions/wake.rs \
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

Last confirmed against: `ad230052d7b44842c25a5e50485f38dd185bb54b`.
