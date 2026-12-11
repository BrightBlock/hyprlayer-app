---
name: verify-lead-handoff
description: Model-check a project's Lead seat with TLA+. Checks which Lead row sits (newest_lead), when a message hands the seat to a new row on another engine, that one Lead runs, and that the agents and worktrees a Lead started follow the Lead that sits, through settings changes, launch failures, server crashes, restart wakes, a person stopping, resuming or archiving a Lead, and child reports. Use before merging any change to agent_control/leads.rs (message_lead, send_session_message, deliver_lead, hand_over_lead, take_back_lead, hold_lead_seat, newest_lead), store/lead_handoffs.rs, set_session_person_stopped or the person_stopped clear in SessionService::launch, set_archived, revive_session/revive_spawner, the restart waker (sessions/wake.rs), or the Waiter's successor forwarding. Also use whenever a Lead switches engine on its own, two Leads run in one project, or a Lead's agents report to the wrong Lead.
---

# Verify Lead handoff

Each project has one Lead seat. The code decides who sits with `newest_lead`
(`leads.rs:577`), which picks the unarchived Lead row with the latest `started_at`.
When the next message finds that row on an engine other than the Lead engine
setting, `deliver_lead` (`leads.rs:318`) starts a new row on the configured engine,
marks the old one person-stopped, moves its agents and worktrees across, and
launches. `LeadHandoff.tla` models one project's Lead rows through those steps and
everything else that touches them.

## The rules

| Rule | In one sentence | The harm when it breaks |
|---|---|---|
| `NoUnaskedHandoff` | A Lead changes engine only when the Lead engine setting has changed since the Lead you last talked to. | The Lead switches engine on its own: a fresh Lead with none of the conversation, on an engine you didn't pick. |
| `OneLiveLead` | Once no handoff or send is in flight, at most one Lead runs per project. | Two Leads act on one project and spawn and merge at once. |
| `HoldingsFollowSeat` | Once no handoff or send is in flight, every agent and worktree a Lead started belongs to the row `newest_lead` returns. | Agents report to a Lead that no longer sits, so the Lead that sits loses track of them, and their reports are dropped or wake the wrong Lead. |
| `IncidentUnreachable` | Only in the `archive_any` config: the user's incident, written as a rule that must fail. | Its FAIL trace is the incident. |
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
script exits non-zero on any difference. The whole run takes about 25 s with 4
workers, and `OUT=dir` keeps the logs.

Read every result with the pstack `/statechart` skill and `statechart-view.ts`.
Add `CHECK_DEADLOCK FALSE` under `SPECIFICATION` in the config you hand it: the
row bound leaves end states. A failing rule comes back as its shortest path in
plain words. `current-calm` (236 states) also draws as a full chart.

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
| `current-resume_launchfail` | both | FAIL `OneLiveLead`, `HoldingsFollowSeat` (finding 4) |
| `current-archive_stopped` | archiving an exited Lead (the desktop's tab close) | FAIL `NoUnaskedHandoff`, `HoldingsFollowSeat`, `IncidentUnreachable` (findings 1, 2) |
| `current-archive_any` | archiving a running, idle Lead too (the server allows it) | FAIL all three (findings 1, 2) |
| `current-crash` | one server crash at any await, then restart wakes | FAIL all three (finding 3) |
| `oldest_seat-calm` | `newest_lead` breaks into `min_by` | FAIL `NoUnaskedHandoff`, so the rule catches a wrong seat |
| `keep_from-calm` | the old Lead is not stopped after a handoff (`leads.rs:422`) | FAIL `OneLiveLead`, so the rule catches a kept-alive Lead |
| `no_move-calm` | `move_holdings` moves nothing (`lead_handoffs.rs:90`) | FAIL `HoldingsFollowSeat`, so the rule catches holdings left behind |

Every config also gets `TypeOK`, which must PASS. The three broken designs must keep
failing: they prove each rule can catch its bug. When a finding is fixed, its
current-config lines move to PASS. Change `expected.txt` in the same commit.

## Findings at the sync commit

1. **The incident: a superseded row takes the seat back.** A successful handoff
   only marks the old row person-stopped (`leads.rs:503`). It is never archived, and
   `newest_lead` ignores `lead_handoffs`. The trace starts with a codex Lead. You set
   claude, and a message hands over to a new claude Lead. You stop and archive that
   claude Lead. The next message finds the old codex row in the seat and hands over
   from it to a third, fresh claude Lead (`IncidentUnreachable`, `NoUnaskedHandoff`).
2. **Archive hands nothing on.** An archived Lead keeps its agents and worktrees
   (`set_archived`, `sessions/service.rs:772`). The next Lead starts without them,
   and their reports find an archived spawner. `set_archived` also accepts an idle
   running Lead, so it keeps running, and the next message starts a second Lead.
3. **A crash inside a handoff strands the new row in the seat.** `prepare_start_with`
   (`leads.rs:371`) inserts the new row before `hand_over_lead` (`:503`, `:506`)
   marks the old row and moves the holdings, and awaits separate them. After a
   crash, the never-launched row sits while the old row holds everything. The old
   row is not person-stopped, so a restart wake revives it next to the new one. If
   the setting has changed back, the next message hands off from the stranded row.
4. **A failed redirect leaves a resumed old Lead leading.** Resuming a row clears
   person_stopped (`sessions/service.rs:2205`). If delivery to the seated Lead fails,
   `send_session_message` returns at `leads.rs:296`, before it stops the resumed row
   at `:298`. That row runs with no `lead_replacement`, so `hold_lead_seat` lets it
   start agents.

## Model to code

Paths are under `crates/hyprlayer-core/src/` unless they name another crate.

| Model | Code |
|---|---|
| `NewestLead` | `newest_lead`, `runtime/agent_control/leads.rs:577`. `started_at` is `now_ms()` at insert (`store/sessions.rs:394`), so the latest row is the highest. |
| `Successor`, `Replacement` | `lead_successor` and `lead_replacement`, `store/lead_handoffs.rs:71`, `:63` |
| `MessageLead` | `message_lead`, `leads.rs:194`, under `lock_lead` (`:442`). `pc = "idle"` stands for the lock. |
| `Deliver`, resume branch | `deliver_lead` `:336`–`:367`. The relaunch with `resume: true` clears person_stopped (`sessions/service.rs:2205`). |
| `Deliver`, new-row branch | `prepare_start_with`, `leads.rs:371` → `sessions/service.rs:1637` (insert) and `:1657` (lead) |
| `MarkPrevStopped` | `hand_over_lead`, `leads.rs:503` |
| `MoveHoldings` | `leads.rs:506` → `Db::hand_over_lead`, `lead_handoffs.rs:24` (one transaction). `reassign_notices` (`:508`) and `relink` (`:509`) change no modeled state. |
| `Launched` | `launch_and_converse` Ok at `leads.rs:403`, the stop of `handoff.from` at `:422`, and send_session_message's stop of the replaced row at `:298` |
| `LaunchFailed`, `TakeBack` | `leads.rs:409`–`:419` and `take_back_lead` `:513` (`revert_lead_handoff`, `lead_handoffs.rs:48`); a failure with no handoff undoes nothing (`:429`) |
| `PersonResumes` | the client's ResumeSession, `hyprlayer-server/src/streams.rs:1052` |
| `PersonSends` | `send_session_message`, `leads.rs:234`–`:309`. A plain send unarchives the row (`sessions/service.rs:374`). |
| `Crash`, `RestartWake` | `settle_stale_sessions`, `store/sessions.rs:743`; `check` and `wake_one`, `runtime/sessions/wake.rs:159`, `:207` |
| `ChangeSetting` | `set_lead_harness`, `leads.rs:128`, or the global harness it falls back to |
| `PersonStops`, `LeadExits` | `stop_by_person`, `sessions/service.rs:622`; `kill_session`, `hyprlayer-server/src/dispatch.rs:1811` |
| `Archive` | `set_archived`, `sessions/service.rs:772`. A starting row is working (`store/sessions.rs:400`), so it is refused. |
| `LeadSpawns` | `hold_lead_seat`, `leads.rs:451` |
| `ChildReports` | `Waiter::run`, `runtime/agent_control/wake.rs:952` (lock `:970`, successor `:979`) → `revive_with` `:1364` → `revive_session`, `runtime/agent_control/spawn.rs:532` |

## Bounds and what it leaves out

- Bounds: 4 Lead rows, 1 child, 2 setting changes, 1 crash, both engines. The model
  covers one project and its main workstream, with `settings.enabled` on.
- Each config turns on one or two actors. All actors at once (`Archives = "any"`
  plus crashes, launch failures and resumes) is 126 million states and about 9
  minutes. It was run once at the sync commit, and its shortest paths are findings
  2 and 3. TLC gives one path per rule, so a cause that needs actors from two
  configs can hide behind them. It is not in `check.sh`.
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

## When a change is intended

1. Find the changed function in the table above and change the matching action and
   its citation. A new path that starts, stops, archives or revives a Lead row is a
   new action, and it gets a row in the table.
2. Break the changed step on purpose (for example, make `MoveHoldings` skip the
   move) and watch `check.sh` report it. Then undo the break.
3. Run `check.sh`. Change `expected.txt` only for the verdicts the change meant to
   move, and say why in the commit.
4. Move the commit below forward only once the model describes the code at the new
   commit.

Last confirmed against: `4d9efebb`.
