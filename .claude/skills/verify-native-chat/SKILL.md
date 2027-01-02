---
name: verify-native-chat
description: Model-check the native chat (composer) session protocol with klaw, per provider (claude, codex app-server, OpenCode, antigravity acp): messages reaching the harness exactly once, asks clearing, turns ending, interrupts, restart wakes, and a desktop converging on the event log. Use before merging a change to the desktop's session store in hyprlayer-desktop/src/features/session (store/: dispatch.rs's dispatch, apply_event; delivery.rs's hand_back, confirm, reask, settle_unconfirmed, settle_taken_back, settle_lost_rewind, awaits_answer, deliver_message, put_back, resolve, hand_over, send_into_turn, send_waiting_now; restore.rs's attached, restore, resync; controls.rs's stop_session, rewound; sync.rs's pull_page, revised; mod.rs's unsent; sync.rs's route; model/; tab.rs's SessionTabs::close and SessionTab::build; kept.rs), and hyprlayer-client's session/transcript.rs, sync.rs (merge_entries); to an AgentDriver's send_user_turn, send_next_step, send_now, send_waiting_now, waiting, unread_on_show or rewind_to_ordinal; claude/history.rs, the launch cuts in codex/driver.rs (cut_point, fork_before), antigravity/driver.rs (fork_after) and opencode/driver.rs (revert); claude/driver.rs (Inbox and its shown_unread, Stop, stay_stopped, write_loop, read_and_wait) or claude/protocol.rs's control lines; codex/driver.rs or codex/protocol.rs's Translator (active_turn, requested_turn, steering, restarts, pending_approvals); opencode/driver.rs (Core's send/take/stop/cut/recall/resync, its Stop, spawn_posts, send_post, note_stop, note_again, read_back) or opencode/runtime.rs (spawn_sse, watch_exit); antigravity/driver.rs or antigravity/protocol.rs's Translator (active_prompts, PromptSlot::stopped, held_back, owed, pending_permissions, pending_questions) or antigravity/stop_note.rs; runtime/sessions/ service.rs (send, rewind, launch_driver, claude_start, spawn_relay, list_turns), forwarder.rs, held.rs, delivery.rs, wake.rs (stop_stands), mod.rs (stops_landed); runtime/agent_control/ wake.rs (keep_notice, last_try, deliver) or spawn.rs (send_past_exit, past_exit, revive, revive_for_held); slash.rs's instructs or pipeline.rs's from_hyprlayer; runtime/sessions/registry.rs's remove or service.rs's kill_and_await_exit, end_harness, end_leftover or leftover; runtime/mod.rs's reap_orphans or process/orphan.rs's force_kill_group; store/sessions.rs's settle_stale_sessions, fail_unlaunched_sessions, append_failed_start, record_session_stops, session_rewinds, ask_rewind or knows_message; WorkstreamService::archive; or forward_session; and whenever a message or a child's report is lost, never read or sent twice, an ask won't clear, a session stays working, or a restart wakes one it should not.
---

# Verify the native chat

Seventeen models in Rust, one file each in
[`native_chat/`](../../../crates/hyprlayer-verify/src/models/native_chat), each checked by klaw
over every order of its steps, up to the bounds of each config in its `checks()`. The session turn protocol has one model per provider:
claude's stream-json over stdin with lifecycle frames, codex's JSON-RPC with
turn ids, OpenCode 2's HTTP requests plus SSE events from one shared server,
and antigravity's ACP v1 over stdio JSON-RPC differ too much at the harness
and driver for one model with an adapter. The four share the service, relay,
actor and desktop steps (copied, so they read the same) and the same rule
names, so each rule is checked per provider.

- `session_turns.rs` covers one claude session from the send to the screen: the
  service's sends, answers and interrupts; `ClaudeDriver`'s inbox (`busy`,
  `lifecycle`, held echoes), `write_loop` and `read_and_wait`; the claude
  process (its stdin, its queue of messages sent mid-turn, its asks, its
  exit, and the `control_cancel_request` and tool result it writes when it
  settles an ask itself); `spawn_relay` and the forwarder actor; and the
  desktop's session store in `crates/hyprlayer-desktop/src/features/session/store/`
  (direct sends, steered chips, the hand-back on
  exit, asks closed by an answer or by their tool's result, reloads, resume).
  `SessionTurns-now` (two composer messages) and `-nowagent` (one and an
  agent's) add send now: the message is written, then an interrupt that names it.
  In both, claude may also open the first turn itself (`claude_may_open_the_first_turn`); the main
  config leaves that out: with it the run passed 5 GB.
  `SessionTurns-thirdlaunch` has a third claude process and no ask or stop.
  `SessionTurns-context` and `-contextexit` add the actor's
  `ContextMeter`: a `get_context_usage` in flight across a call, a compaction,
  an ask, an interrupt and a turn's end, and across an exit, a relaunch and a
  timeout.
  `SessionTurns-nowcontext` runs both at once: two composer messages, a send now,
  a relaunch, a turn claude opens itself, and context reads.
- `codex_turns.rs` covers one codex app-server session: `CodexDriver`'s
  `send_user_turn` (held for the turn it knows of and steered in when a step of it
  ends or a tool runs, else an echo and `turn/start`), `interrupt` (sends only for the turn `turn/started` named;
  before that the stop waits for it), `respond_permission`, and the
  Translator's `active_turn`, `requested_turn` (set from the `turn/start`
  response as the reader reads it), `pending_turn_starts`, `deferred_interrupt`, `steering` and
  `pending_approvals`; codex reading requests, answering a `turn/start` as it
  accepts the turn and beginning it (`turn/started`) a step later, refusing
  an interrupt until then, asking,
  committing steers at its next step, and settling its own approvals on an
  interrupt (`serverRequest/resolved` after `turn/completed`); and the shared
  relay, actor and desktop, where a codex ask names the call it gates
  (`tool_use_id`) and is closed by that call's result. `CodexTurns-compact`
  makes the composer's message `/compact` and `CodexTurns-agentcompact`
  the agent's (`commands`): the driver declines one while it knows of a turn
  and otherwise sends it as `thread/compact/start`, whose answer names no
  turn, and codex refuses a steer into the compaction it runs. Every config allows one send
  now: the turn is interrupted and its end starts one with every message codex had not
  committed. `CodexTurns-now` has two typed messages, `-nowcompact` the same with the second a
  `/compact`, and `-three` those two and an agent's, with no ask: only with three can a `/compact`
  sent now find a message waiting.
- `open_code_turns.rs` covers one session on the shared OpenCode 2 server
  (`@opencode/cli` 2.4+): `OpenCodeDriver`'s `send_user_turn` (the echo, or,
  mid-turn, the echo held until OpenCode reads the message), `respond_permission`,
  `interrupt` (drains the asks, withdraws every message OpenCode has not read,
  then stops the run); the driver's one queue of POSTs, each sent once the one
  before is answered; OpenCode's inbox (a prompt into an idle session starts a
  run as it is admitted, one sent mid-run is steered in at the next step), its
  runs reading the inbox, asking, failing, being stopped, being woken by a
  subagent's result, another OpenCode client answering, dying, and events the
  driver never sees; the filter task's `Core::take` (a turn ends on the end of
  the run that read one of its messages, or a stop; a stopped turn's end waits
  for its withdrawals; a parked message is steered again once, then handed
  back) and its read-back after a gap or a stop that found no run (`Resync`),
  at one moment (`reads`) or, in `OpenCodeTurns-moved`, as
  separate requests OpenCode's own steps fall between; and the shared relay, actor
  (including `next_turn`) and desktop, which steers a message sent mid-turn.
  `OpenCodeTurns-now` and `-nowgap` (a lost event) add send now: the cut
  goes out ahead of the message, and a waiting one is withdrawn first and sent
  again under a new id. `OpenCodeTurns-command` and `-commandmoved` make the
  composer's message a `/command` (`commands`), whose inbox item OpenCode names itself:
  what OpenCode says of it means nothing to the driver until it learns that name.
  `OpenCodeTurns-three` has a third message, one sent now and two failed runs.
  `OpenCodeTurns-takeback` and `-takecommand` take a waiting message back as a run fails.
  Where `slow_answers` holds, a prompt's answer reaches the driver a step after
  OpenCode admitted the prompt.
- `agy_turns.rs` covers one antigravity (`agy acp`) session: `AgyDriver`'s
  `send_user_turn` (echoes immediately when idle, holds the echo on an
  `active_prompts` slot when steering into a running turn, or queues in
  `held_back` while a permission or question ask is pending, agy has not shown
  it read a note or another message is held),
  `respond_permission` / `answer_question` (flushes `held_back` once
  the last ask closes unless an active prompt is marked stopped), `interrupt`
  (declines `held_back`, marks every active `PromptSlot` stopped and
  writes `session/cancel`), and `Translator`'s `on_prompt_response` (a head
  `end_turn` while another prompt is active, with or without `usage`, pops
  the prior slot, accumulates its tokens and promotes the steer's echo,
  which waits (`owed_echoes`) while agy finishes the message it is writing,
  without emitting `TurnDone`, guarded by `NoEarlyTurnEnd` and
  `OwedSettles`; ask-open `-32603`
  on an unechoed slot with another prompt active requeues behind pending asks
  or retries up to `MAX_ASK_RESENDS`; generic internal prompt errors fail the
  turn cleanly and withdraw open asks; EOF marks `ended` and declines every
  unechoed prompt before `Exited`, with no turn end agy never gave; after a kill
  a reply ends no turn);
  the owed `STOP_NOTE` (`send_prompt` puts it ahead of the next prompt the model
  reads after a cut, `settle_debt` takes it back when agy refuses or fails that
  prompt, and `debt_after` reads the debt for a relaunch from the stored log and the
  Stops stored as they were pressed, with every prompt agy then held);
  `agy acp` itself (stdio JSON-RPC with
  immediate plain `end_turn` on steer, ask-open `-32603` refusal vs generic
  internal errors, the two measured out-of-order refusals after an answer or
  ahead of a cancel, asks, deny ending the turn immediately, `session/cancel`,
  a cut request left open in its history, and exit); another client that ends the
  session (`Exit::EndedByPerson`) or restarts it under the op lock (`Exit::Restarted`, `OtherRelaunch`); and the
  shared relay, actor and desktop. `AgyTurns-stops` trades the ask, the agent message and the
  reload for a second message, one of agy's own commands and a second stop. Seven more each show what no other
  config does:

  | Config | What only it shows |
  |---|---|
  | `-steered` | Two typed messages and an agent's: a Stop that forgets the steered prompt which has no row yet (`store_stop`), and a stopping server that still takes sends. |
  | `-twice` | Two exits with an ask: `RestartKeeps` past one exit. |
  | `-agents` | Two agent messages with known senders: one is resent, waits behind the other, and is lost again; its sender is told. |
  | `-nosender` | The same with no sender to tell. `NoLostAgentMessage` fails (finding 50). |
  | `-late` | A Stop between two relaunches, with a message of each kind: its note is owed across the second once `launch_driver` settles `Relaunched` before `session_registry.insert` (finding 53). |
  | `-earlypublish` | The old `launch_driver` registration order (`publish_before_relaunch_settles`): publishing the driver before `Relaunched` settles lets a lockless `keep_for_relaunch` notice and a Stop land ahead of `Relaunched`. `StoppedStaysStopped` fails (finding 53). |
  | `-unpaced` | The old unpaced `session/prompt` path (`pace_prompts: false`): two concurrent prompts in `agy 1.6.7`'s pipe can run out of order (`AgyReadLatePrompt`), breaking `NoDoubleSend`, `NoEarlyTurnEnd` and `StoppedStaysStopped`. |

- `restart_wake.rs` covers one session cut off mid-turn by server restarts:
  `settle_stale_sessions` queuing its wake, `wake::check` and `wake_one`, the
  wake turn's echo on its way to the log, archiving the workstream, and a
  person stopping (`kill_session`'s mark) and resuming the session.
- `pty_resume.rs` covers one PTY agent's conversation across server restarts:
  its `pty_agents` row (kept by `PtyAgents::server_stopping`; since #511 kept
  and marked `exited` by `release` on an exit while the server runs, including
  the kill of a person's Restart; deleted by `TerminalService::close`'s
  `end_agent`, by `supersede`, and by archiving the workstream, which kills its
  agents and then `drop_stored_agents` deletes every row of it, a failed delete
  only warning), the startup pass (`resume::resume_after_restart`, which leaves
  an `exited` row down as it reads the rows and, since #541, again under the
  resume lock (`Skip::Exited`), then `restart_skip`: a row
  cut off mid-turn or waiting on background work resumes with its nudge and
  counts a resume; since #429 an idle one, which `restart_skip` reports as
  `Skip::Idle`, comes back as `ResumeCause::Reopen`, as a person's Restart
  brings it: no nudge, no resume counted, the count starting over), a
  spawner's `message_agent` to it while it is exited (an `exited` row
  included, resumed in place since #511), a desktop launch
  resuming the same conversation (`TerminalService::supersede`), and a
  person's Restart (`AgentControlService::restart_pty_agent`, whose
  `end_running` kills a running agent and waits out its exit watcher before
  the relaunch takes the same id). Each resume
  goes through `resume_pty`, which takes the terminal's lock
  (`WorkstreamLocks::lock_terminal`), re-checks the row and liveness, and launches while still
  holding it. `hold_unarchived` then takes the workstream's lock and refuses an archived
  workstream, and the row is read once more under both. The agent's own turns and background tasks move `working`,
  `pending_tasks` and `resumes` as `pty_agents::next_saved` writes them: a
  turn's end zeroes `resumes` only once no task is pending, and a restart
  resumes an agent that was mid-turn or waiting on background work
  (`PtyAgentRow::needs_restart_resume`, since #342). An ended agent's process
  still holds the conversation until it has exited (`dying`): codex 0.174 takes
  `$CODEX_HOME/thread-writer-locks/<thread>.lock` with `flock` in the process
  that loads the thread, an app-server `release` only SIGTERMs (its
  `STOP_GRACE` SIGKILL follows), or an embedded TUI. `Dies` is that exit.
  Every resuming launch first waits in `PtyAgents::let_go` for the thread's
  ended holders (`launch_agent`, right after `supersede`), and a new server's
  `prune_app_servers` waits for the app-servers it reaps. It also has the two locks a launch
  takes, the terminal's and the workstream's, and an archive that ends the agents under the
  second. `PtyResume-nowait` (`Design::LaunchesOverAnEndedProcess`) is the design before that wait, and breaks
  `NoResumeOverHeld`. In `-rolledback` an archive can fail after it dropped the rows.
  `-crossed` (`Design::CrossesItsLocksAndTrustsItsFirstRead`) has the same archive and the design before
  findings 51 and 52 were fixed, and breaks four rules.
- `session_sync.rs` covers one desktop following one session's log: the actor
  storing events under consecutive seqs, `LiveAttachment::deliver` and its
  `Lagged` slot, `forward_session`'s re-attach, and the desktop's
  `route`/hold/flush, `pull_page`, `merge_entries` and `trim_held`; the
  actor's lifetime: the harness ending and resuming, the desktop closing and
  reopening the session, and an idle actor retiring; and a server restart
  with the tab left open: the reconnect's one check of whether the server runs
  the session, the `SessionRevised` events a detached tab hears, and its
  follow when one says a turn runs.

- `lead_notices.rs` covers what hyprlayer holds for a Lead that could not take
  it (its own `held_messages` rows with no sender): `keep_for_relaunch` and
  `recover_late_hold`, a relaunch's `resend`, the registry's claim of each row
  for one harness, a refused send's retry (`retry_notices`), a Lead switch that
  moves the rows to the successor (`hand_over_lead`) or back when it fails to
  launch, harness deaths and server restarts. It also has the reload inside a send
  (`live_on_current_settings`): an idle Lead whose rules changed, or that a person
  asked to restart, is killed and relaunched with resume under the Lead lock
  (`ReloadKill`, `ReloadUp`), and that relaunch can fail.
- `start_crashes.rs` covers one composer session whose harness binary exits
  before it comes up (no `Init`), for any harness: the desktop's queue resending
  on every exit (`hand_back`, `flush_queued_message`, a resume), `launch_driver`'s
  `wait_out_start_crashes`, `spawn_relay` counting a crash before `Init` and
  writing the failed-start card at the limit, a person fixing the binary, and a
  person's Retry or send (`RestartSession`'s `retry_start`).
  `StartCrashes-main` (not `guarded`) is the code before the guard, and
  breaks `StormBounded` and `StopShown`.
- `failed_start.rs` covers a user's start that never runs: the client leaving
  before the launch or the launch failing (`record_failed_start`'s prompt and
  exit, two events through the actor), a harness launched whose `Init` is never
  stored, the server stopping or crashing (its harness outliving it) between any
  two of those steps or during its own startup, `reap_orphans`,
  `fail_unlaunched_sessions`, `settle_stale_sessions` and the wakes a restart
  queues, and a person's Retry (`SessionService::launch` with
  `owes_first_turn`), which ends a leftover harness first and then goes by the
  conversation claude wrote under that id: one that holds the prompt is resumed with a
  line that says to carry on, one that does not is renamed and the prompt sent afresh.
  `FailedStart-main`
  (`Design::StartupSkipsAnyLoggedStart`) is the startup that skipped any row with an event, and
  breaks `RetrySendsPrompt` and `FailureShown`. Each other config leaves one of a Retry's
  rules out (`design`): `-resume` launches under an id claude has already used, `-aside`
  resumes a conversation with no message in it, `-carry` sends the prompt to one that has
  it, `-leftover` launches beside the leftover, and `-alone` is a restart's wake that does not look
  whether the start ever came up.
- `stop_mark.rs` covers how `ClaudeDriver` remembers a stop (`Stop` in `Inbox`), so
  the turn that a background command's end, a child's notice or a restart's wake
  starts is told not to go on with the stopped work: `interrupt` registering the prompt
  hook, with a turn running or not, claude asking it before each prompt it gives the
  model (waiting messages joined into one) and waiting for `read_and_wait`'s answer, a
  cut turn's result setting the mark, a prompt that holds a new instruction clearing it
  (`Stop::instructs`), and a restart's `stay_stopped` and wake, which go by what the log
  says of the stop (`stop_stands`). Each message has an
  origin: an instruction (a person's message, another agent's, a goal's step), a notice
  from hyprlayer, or a command claude answers itself, which asks no hook.
  `StopMark-notice` and `StopMark-command` (`ends_stop`) let a notice, or such a
  command, end the stop too, and break `StopRemembered`. `StopMark-agent` (`log_ends_stop`)
  has a restart miss another session's message in the log, and breaks `NoFalseReminder`.
  `SessionTurns` leaves the hook out: it changes no message, ask or turn there.
- `held_reads.rs` covers an agent's message and a child's report on their way to one
  claude session, across everything that ends its harness: its own exit, a relaunch, a
  person's kill and the server stopping. It has what `SessionTurns` leaves out: the
  report (`Waiter::deliver`, `last_try`, `keep_notice`), a harness on its way out that
  refuses a send (`past_exit`), a detach, a second resend, the transcript's rows and
  the restart sweep. Each broken config puts back one thing the code did before
  (`design`): `-echo` releases the held copy on the echo, `-lasttry` writes to a session while the
  server stops, `-sweep` drops what it holds after a restart, `-refuse` gives up on a
  harness on its way out, `-store` stores a resent message's echo again, `-cut` gives a
  stopped message again, `-wait` waits for a harness's exit past the server's stop, and
  `-stopped` resumes a session for a report alone though its last turn was stopped.
  `-latestop` (`server_stops_before_storing_reads`) is the limit that is left: the server is killed before it
  stored a read.
- `cut_reply.rs` covers the text of an unfinished reply: the actor saving what is new of
  it every 2 s (`partial_replies`), a reply's end, a turn's end or the harness's exit
  dropping those pieces as it stores its own row, a rewind with no harness, or of one that runs,
  in a turn or between two, carried out or refused, the server killed at any step
  or stopped, and the next start storing what was saved as the reply's row
  (`settle_partial_replies`), itself killed before or after. It checks claude, codex and the
  harnesses that refuse every rewind at once, since each sends `Init` at another time.
- `kept_sends.rs` covers two messages a person types into one claude session, from the
  desktop's chip to claude reading them, across a dropped link or a closed app, a server
  that stops or crashes (its claude can read on), another device's rewinds and a Stop. It
  has what `SessionTurns` leaves out: the send that is asked about again under its id, the
  server's row for a person's message (`held_messages.from_person`), and what a desktop that
  was away learns from the log. Each broken config leaves one rule out (`design`): `-row` keeps no row for a
  person's message, `-stop` keeps it past a Stop, `-gate` sends a later message before the
  answer about an earlier one, `-ask` never asks again, `-early` asks while the first reply is
  still to come, `-ahead` lets the one asked about pass one refused before it, `-newid` takes in an
  id the server has, `-held` one only its row still knows, `-spent` one the log shows as declined,
  `-forgets` one whose decline a later rewind cut, `-removed` has a rewind not say what it removed,
  `-unshown` leaves what a leftover read out of the log, `-unstored` drops the row before the log has the
  echo, `-late` clears a stopped message's row some time after the Stop, and `-cutonly` rewinds over a waiting
  message, cutting the log alone, and relaunches claude on the conversation it had. `-reply` has only the
  reply say that a rewind or a Stop took a message back, `-unlogged` leaves a Stop's withdrawal out of the log,
  `-twostep` stores a rewind's boundary some time after its cut, and `-mark` clears the rows of a force-stopped
  session some time after its mark. `-overtaken` is the code itself, with events that can reach the desktop
  before the reply to a send, as they can in the app. `-passed` lets a later message go while a declined one
  waits for that reply, and `-unflushed` has the reply send nothing on (findings 54 and 55).
- `parked_sends.rs` covers the desktop's sends that wait for a read of another device's turns (`deferred`):
  three messages, typed for now or for the turn's end, a handed-back one whose reply is late, and the read
  ending up to date, with more to come, or failing. `-place` is the code before the fix: a message goes back in by
  its place in the queue, not by when it was typed (finding 56).
- `old_harness.rs` covers a Restart or a Stop-then-Resume while the harness it replaces is slow to die or ignores
  its first signal: `kill_and_await_exit`, `kill_as` / `wait_for_stopping_exit` / `stop_seq`, the registry's one entry per session and its
  removal by the old harness's relay, and the op lock. `-gone` launches after the wait
  whether or not the old one ended, `-own` also removes the entry by session id alone (the
  code before the fix), `-lock` leaves the lock out, `-who` force-kills by pid alone, after
  the pid may have gone to another program, `-resume-stop` lets `Resume` treat a stopping
  harness as live (the #812 bug), and `-stop-wait` ignores a Stop that lands while a Resume
  is waiting for the stopping harness to exit.
- `rewind_owed.rs` covers what a rewind leaves the log and the harness holding: one taken in
  place, refused at once or halfway, or never answered; the log's cut, whose `Rewound.owed`
  remembers what the harness still held; the launch that carries the cut out, or fails, and its
  `Init`, logged later; a Restart that read the session before that `Init`; a message the harness
  had read, logged between the ask and the cut; that cut failing while the server goes on; the server killed at any step, and its next start finishing a rewind it died in (`asked_rewinds`). `harness` is
  claude, codex, a harness cut into a fork (older codex threads, antigravity) or OpenCode. `-main`
  remembers nothing, `-half` cuts nothing when claude refuses halfway, `-gap` stores no rewind
  before it asks the harness, `-again` and `-first` store one count over a cut still owed,
  `-undo` puts the log back after half a rewind, `-revert` lets an OpenCode launch fail once it
  has reverted, `-echo` drops a stored rewind once any message was logged after it, `-early`
  lets a Restart launch from the session it read before its turn, and `-uncut` lets the harness go on
  once the log's cut failed.

## The rules

`SessionTurns` (claude), `CodexTurns`, `OpenCodeTurns` and `AgyTurns` each
check the first eight, and all but `AgyTurns` check `NowAnswered`; "the
harness" is claude, codex, OpenCode or agy.

| Rule | In one sentence | The harm when it breaks |
|---|---|---|
| `NoLostUserMessage` | A message you send from the composer and the server accepts is taken in by the harness, still on its way, back in your queue to resend, reported failed, or at least stored in the transcript. | Your message vanishes: the send said OK, the harness never saw it, and a reload drops it from the screen. |
| `NoLostAgentMessage` | The same for a message an agent or a stage follow-up sends (`SessionService::send` with an agent author: `message_agent`, an agent wake; `send_app_turn`), with one more way to be kept: recorded in `held_messages` until claude has read it, for the next relaunch (while the session is not live and quiet), or its sender told it was not delivered. One a Stop cut is settled, read or not: its sender hears no more than of any cut turn. For claude, its row in the transcript does not count. Goal iterations and restart wakes (`send_app_turn_held`) are not in it: their runners send again themselves. | An agent's `message_agent` returns OK and the message is gone; nothing retries it. |
| `NoDoubleSend` | The harness takes in no message twice, across an exit, the hand-back and the resend. | The harness acts on one instruction twice. |
| `TurnProgress` | Once nothing is in flight, the actor is not `in_turn`, the desktop does not show working, and a live driver thinks no turn runs. | "Working" forever after the harness finished or exited; the next send is held behind a turn that is over. |
| `AskResolution` | Once nothing is in flight, every ask the desktop shows open, live or after a reload, is one the harness still waits on. | "Needs approval" stays after the turn ended, and the composer queues your next message instead of sending it (`isBusy`). |
| `AskVisible` | While the harness waits on an ask and nothing is in flight, the desktop shows it. | The harness waits forever on an approval no one can see. |
| `SessionTurns.AskClosesOnAnswer` | Once the driver and relay have caught up, the desktop shows no ask claude stopped waiting on, even while the tool it allowed still runs. | An ask answered on claude.ai keeps its Allow/Deny card and "Waiting for approval" until the tool finishes, and the composer queues your next message (`isBusy`). |
| `SenderTold` | Once an exited session is quiet, no agent message whose sender can be told is still held untold. (`SessionTurns`, `CodexTurns`, `AgyTurns`, there only after an exit that is not the server's own.) | `message_agent` returns sent, the harness had already exited, and the sender hears nothing until the next relaunch or restart sweep. |
| `SessionTurns.ResolvedOnce` | An ask's resolution reaches the log once, whoever answered it. | A card answered here and elsewhere at once records two answers. |
| `SessionTurns-context.OneContextRead` | At most one `get_context_usage` is on its way to claude or back, but for one that timed out. | A long turn piles requests onto claude's stdin, ahead of your message or your stop. |
| `SessionTurns-context.NoStaleContext` | No answer claude gave before a compaction is held once the actor has heard of it. | The meter says 90% after a compaction emptied the chat. |
| `SessionTurns-contextexit.FailedAskLetsGo` | With no request in flight, the answer held is no older than the last call the actor heard of. | Claude's answer times out, or it exits owing one, and the meter keeps 13% while the chat grows to 700k. |
| `SessionTurns-context.ContextFollows` | Once nothing is in flight the meter waits on no answer, and shows the context of a process that has made a call as it now is, however its last turn ended. | The meter stays on an old percent after a stop or a turn's end, until the next turn. |
| `InterruptSafe` | After an interrupt, a live session settles idle: no turn, no held echo, no open ask. | Stop leaves the session looking busy, so the next message does not go out. |
| `InterruptHonored` | An interrupt is never dropped while a message sent before it is still to run (codex: while codex runs or is about to run a turn the driver has no id for). | You press stop and the turn runs to the end anyway. |
| `NowAnswered` | A send now never cuts the turn that is already answering its message. (Only the `-now*` configs send one.) | You press send now just as the harness reads the message: its answer is cut off and nothing runs it again. |
| `SessionTurns.OneUnread` | While claude boots, only the message it boots for shows as sent before claude reads it. | You press Enter twice while claude boots, it exits, and the second message stays in the chat as sent though nothing read it. |
| `CodexTurns.RestartWanted` | A cut turn is followed by a new one only for a send now nobody took back. | You press Enter, send another message now, then Stop: the first message starts a new turn anyway. |
| `OpenCodeTurns.NowSettles` | Once nothing is in flight, no waiting message asked for now still waits on its withdrawal. | A message you asked for now is never answered. |
| `AgyTurns.NoEarlyTurnEnd` | An `end_turn` reply never emits `TurnDone` while another prompt is still active on `agy`. | Steering mid-turn ends the turn early while `agy` keeps running under the steered prompt. |
| `AgyTurns.OwedSettles` | Once no prompt is active or the driver has ended, no echo still waits for the end of a reply. | A message agy took in mid-reply stays "Queued", or comes back to be sent again. |
| `AgyTurns.RestartKeeps` | When another client restarts the session, no message it had accepted from an agent is given up, even if its sender is told. | You change the model, and the message your lead sent just before is never read. |
| `AgyTurns.EndedStaysEnded` | A message queued behind a Stop is not sent into a session another client is ending. | You end the chat on your phone, and the desktop starts it again to send what waited there. |
| `AgyTurns.StoppedStaysStopped` | After a cut, no prompt reaches agy's model without the note, save an app message after a cut only the server made. | You press Stop, and the next message, however unrelated, runs the command you stopped. |
| `AgyTurns.NoteOncePerCut` | agy reads no more notes than there were stops, exits and failed prompts. | A later message is told that work nobody stopped was stopped. |
| `AgyTurns.GoesOn`, `KeptSends.GoesOn` | Until all is quiet, something can happen that is neither a fault nor a person's doing (save, for agy, answering an open ask). | A chat waits for something that will never come, and only a crash or your next click frees it. |
| `SessionSync.GoesOn` | Until everything has landed, the server or the app can take a step of its own, or the ended session can resume. | An open tab stops short of the log until you close it. |
| `OpenCodeTurns.NothingParked` | Once nothing is in flight, OpenCode holds no message unread. | Your message shows as waiting, and nothing ever reads it. |
| `OpenCodeTurns.TakenOrRead` | A message you took back is never read. With `NothingParked`, one you could not take back is. | You take a message back, and the agent acts on it anyway. |
| `OpenCodeTurns.WakeLeavesTaken` | No wake starts a run while a message that run would read is being taken back. | You take a message back in time, and are told that it was too late. |
| `OpenCodeTurns.StopSettles` | Once nothing is in flight, no stop is still asked. | An old stop ends or interrupts a later run. |
| `OpenCodeTurns.EndIsItsRuns` | A turn no stop asked to end ends as the run that read its messages did. | A failed turn reads as done or stopped, or without its error. |
| `OpenCodeTurns.EndClosesSomething` | With no stop pressed, an end follows something shown since the last one: a message, a reply, an ask or a hand-back. | "Turn interrupted" appears with no turn before it. |
| `OpenCodeTurns.ReplyBeforeEnd` | A turn no stop asked to end ends after the reply to each message its run read, and every reply shows once nothing is in flight, one lost in a gap too. | The turn ends with nothing said; the reply lands after it, and the session can stay working. |
| `StartCrashes.StormBounded` | The queue's resends relaunch a harness that keeps exiting before it comes up at most `START_CRASH_LIMIT` (3) times before a person retries. | A crash storm: one queued message relaunches a broken `claude` 80 times a second, each adding a "Session crashed" row. |
| `StartCrashes.StopShown` | A harness that exited at its start as often as the crash limit, in a row, has its failed-start card in the log. | The session goes quiet with no word of why, and no Retry. |
| `StartCrashes.MessageKept` | Until a harness takes it, the message waits in the queue. | The message you sent to a broken harness is gone once it is fixed. |
| `StartCrashes.NoDoubleSend` | The harness takes the message at most once. | After the fix and a Retry, the message runs twice. |
| `FailedStart.RetrySendsPrompt` | A Retry of a start that never came up gives the harness the prompt, or the conversation that holds it. | You press Retry and the agent starts with nothing to do: your prompt is on screen and it never read it. |
| `FailedStart.FailureShown` | Once nothing is in flight, a start that never came up has its failed exit in the log. | A start the server dropped looks idle, with no card and no reason. |
| `FailedStart.PromptOnce` | Wherever the server stopped, the log holds the prompt once, and an exit never without it. | The transcript shows your prompt twice, or a failure with no prompt. |
| `FailedStart.TakenOnce` | No harness conversation is given the prompt twice. | The agent reads your prompt twice in one conversation and does the work again. |
| `FailedStart.NeverAlone` | The server never relaunches by itself a start that never came up. | A restart starts an agent you never retried, in a new conversation. |
| `FailedStart.RetryGoesThrough` | A Retry starts a harness, whatever the last one left behind. | Retry fails with "Session ID is already in use", each time you press it. |
| `FailedStart.OneHarness` | No harness starts while a leftover one runs. | Two agents work in one worktree. |
| `StopMark.StopRemembered` | After a stop cuts a turn, each prompt the model is given carries the reminder, until one holds a new instruction. | You stop a request and it starts again by itself when an earlier command finishes, a child reports or the server restarts. |
| `StopMark.NoFalseReminder` | No other prompt carries it. | The agent holds back work you asked for. |
| `StopMark.HookAnswered` | A turn that waits for the hook has its question or its answer on the way. | Claude blocks the turn after 30 s and drops your message. |
| `CutReply.ReplyOnce` | A reply is in the log at most once, whole or cut, wherever the server died, its next start included. | The transcript shows a reply twice: the cut one and the whole one. |
| `CutReply.SavedIsKept` | What the database held of a reply when the server died is in the log once it is back, all of it and nothing more. | A reply you were reading is gone after a crash, or ends sooner than it should. |
| `CutReply.StopLosesNothing` | A clean stop keeps every word that had reached the chat. | You quit the app, and the last sentence is missing. |
| `CutReply.LetGoStays` | A reply a rewind removed, or a turn's end let go, never comes back to the log. | You rewind while it writes, and half of the reply you removed is back below. |
| `CutReply.LaterTurnsStay` | What a turn says that no rewind removed is in the log, as far as it got. | You rewind, codex goes on with something by itself, and its words and tool calls never show. |
| `CutReply.NoneLeftOver`, `PiecesJoin` | A saved piece never outlives its reply, and the pieces are the reply's start with no gap and no overlap. | Text of an older reply turns up in a later one. |
| `KeptSends.NothingLost` | A message the desktop let go of was read by claude, or a Stop or a rewind took it. | The server stops right after you send, and the message is on screen and never read. |
| `KeptSends.NothingStuck` | Once all is quiet, no message waits for an answer that will not come. | A message and all you type after it wait forever. |
| `KeptSends.ReadOnce` | Claude's conversation holds each message once. | The agent does the work twice. |
| `KeptSends.InTypedOrder` | Claude reads them in the order they were typed. | "Now undo that" is read before "that". |
| `KeptSends.TakenBackStays` | Claude never reads one that a Stop cut or a rewind removed. | You rewind on your phone, and your laptop sends the removed message again. |
| `KeptSends.ReadIsShown` | What claude read is in the chat, or its row is still there to put it there. | The server crashes as the agent starts on your message: the agent acts on it, and the chat never shows it. |
| `KeptSends.RewindReachesClaude` | A rewind that meets a waiting message leaves claude without the turns it cut, or cuts nothing. | You rewind a mistake away, and the agent still acts on it. |
| `ParkedSends.InTypedOrder` | No message goes out while one typed before it has yet to go, or has come back. | "Now undo that" is read before "that". |
| `ParkedSends.GoesOn` | While a message waits, something can happen that is not a person's doing. | A message waits in an idle chat until you send another. |
| `OldHarness.OneHarness` | One session never has two harnesses running. | Two agents work in one worktree. |
| `OldHarness.Reachable` | A harness that runs, and was not told to end, is the one the registry holds. | You press Restart, and every send fails with "No live session". |
| `OldHarness.StrangersLive` | Hyprlayer force-kills only the process it told to end. | The old agent ended, its pid went to your editor, and hyprlayer kills your editor. |
| `OldHarness.ResumeReachesLive` | A Resume that succeeds after a Stop leaves a live (non-stopping) harness in the registry, never attached to the dying one. | You stop a chat and resume it right away, and it attaches to the dying process and drops back to stopped (#812). |
| `OldHarness.StoppedStaysStopped` | A Stop that lands while a Resume is waiting cancels that Resume so no new harness launches for it. | You stop, hit send, then hit Stop again while it is still starting, and the agent starts anyway. |
| `RewindOwed.NothingHangs` | Until the agent runs and the chat knows its conversation, the server has a next step that needs neither a person nor a failure. | A rewind or a Restart never ends, and the chat takes no message. |
| `RewindOwed.AgentForgets` | An agent that can take a message knows no turn a rewind removed. | You rewind a mistake away in a chat that was closed, and the agent still acts on it. |
| `RewindOwed.AgentKeeps` | Nor has it lost a turn the chat still shows. | The agent refuses halfway through a rewind, and has forgotten a message you still see. |
| `RestartWake.WakeBounded` | A session cut off mid-turn is woken at most `MAX_RESTART_RESUMES` (3) times before it finishes a turn. | A crash loop: every restart wakes the session again. |
| `RestartWake.NoWakeWhenArchived` | No restart wake starts a harness in an archived workstream. | An archived workstream's agent comes back and works in a worktree the user put away. |
| `RestartWake.NoWakeWhenPersonStopped` | No restart wake starts a harness a person stopped (`sessions.person_stopped_at`). | An agent you stopped comes back after a server restart and carries on. |
| `PtyResume.NoDoubleResume` | No conversation ever has two live PTY processes: the startup pass, a spawner's message, a desktop relaunch, a person's Restart and a tab close all take the terminal's resume lock, a resume finds a live agent live, and a desktop's relaunch ends the stored agent before it launches its own. | Two claudes write to one conversation and worktree, each thinking it owns the task. |
| `PtyResume.NothingHangs` | Whatever has begun, a launch, a message, a Restart or an archive, always has a next step that waits for no server restart. | A tab's launch and a message to the agent wait on each other for good, with every archive of that workstream behind them. |
| `PtyResume.ResumeBounded` | A restart resumes a PTY agent at most `MAX_PTY_RESUMES` (3) times before it finishes a turn, a person relaunches it, or a restart reopens it idle. | A crash loop: every restart brings the agent that kills the server back. |
| `PtyResume.NoResumeWhenArchived` | No agent runs in an archived workstream: nothing starts one while it is being archived or after. | An archived workstream's agent comes back and works in a worktree the user put away. |
| `PtyResume.NoResumeOverHeld` | No resume launches while an ended process still holds the conversation: a desktop's relaunch, a person's Restart, a spawner's message and the startup pass all wait for it to exit. | A tab's Restart lands on codex's "This conversation is open in another app" and loads nothing until you press `r`. |
| `PtyResume.ExitedStaysDown` | A restart's startup pass never relaunches a PTY agent whose row is marked exited, including one a spawner's message or a person's Restart brought back after the pass read the rows and that then exited again (`restart_skip`'s `Skip::Exited` under the resume lock, #541). | An agent you or its spawner let exit comes back on its own after a server restart. |
| `PtyResume.NoResumeOfIdle` | A restart resumes a turn (a nudge, counted against `MAX_PTY_RESUMES`) only for a PTY agent that was mid-turn, waiting on background tasks, or still owed its nudge; an idle or finished one comes back with no first turn, as a person's Restart brings it (`ResumeCause::Reopen`, since #429). | Every idle agent tab starts working on its own after each server restart. |
| `SessionSync.NoSkippedSeq` | The desktop never folds in a seq with an earlier one missing. | A turn silently missing from the transcript. |
| `SessionSync.ReopenShowsTurn` | Once everything has landed, a desktop that has the session open, with nothing held, shows a turn working exactly when the actor has one open, including after a reopen whose replay carried no row. | A reloaded desktop shows a running turn as idle until it ends: no Stop, and a send goes out as a new prompt instead of queueing. |
| `SessionSync.ClientsConverge` | Once the log stops and every frame and pull has landed, a desktop that has the session open holds every stored seq, or still holds another device's items behind the "behind" strip, including after it closed the session, its actor retired, and it opened the session again. | The desktop never catches up after a lag or a reopen, short of a reload. |
| `SessionSync.FollowsTurn` | Once everything has landed, an open tab whose session runs a turn is attached to it, however the session came back: a restart's wake that lands just after the reconnect checked, an agent's message, another device. | The tab sits detached beside a running turn: no live rows, no Stop, and every turn reads as another device's. |
| `SessionSync.NoPhantomDevice` | The "new from another device" strip shows only when another device stored a row; this desktop's own and unattributed rows (the server's, agents') are read without it. | After a server restart the composer says the session moved on from another client, and your next send stops at the guard. |
| `SessionSync.NoLostEvent` | No event a live harness emits reaches an actor that has retired. | A turn's rows vanish: the relay's send to a retired actor fails and nothing stores them. |
| `LeadNotices.NoLostNotice` | A report kept for the Lead is read, still held for whoever is Lead now, or given up after a harness was given it and never read it. | A child finishes, and the Lead never hears. |
| `LeadNotices.DroppedOnlyAfterSend` | Nothing is given up that no harness was given. | A report is thrown away unsent. |
| `LeadNotices.NoDoubleDelivery` | No Lead reads a held report twice, across a relaunch's resend, a switch and a retry. The pipe counts copies, so a second hand-over to one harness shows. | The Lead acts on one report twice. |
| `LeadNotices.NothingStuck` | What is under way can always go on without a crash or a server restart. | A report's delivery hangs until something else kills the Lead. |
| `LeadNotices.NothingStranded` | Once nothing is in flight, a running Lead was given everything held for it, unless it refused every try. | A report waits on a Lead that is up and idle until something relaunches it. |
| `LeadNotices.DroppedOnlyWhenStale` | Only a notice whose child is no longer asking, or whose session prompt closed, is released unsent. | A child still waits for an answer, and its question to the Lead is thrown away. |
| `LeadNotices.LiveNeverDropped` | A notice is never dropped unread while its child still asks or its session prompt is open. | The same, by any way of losing it. |
| `HeldReads.ReadOrTold` | Once nothing is in flight, a message or report a send accepted was read, its sender heard that it was not, a Stop cut its turn, or it waits for the session's next launch. | A child finishes, or an agent writes to another: the text is in the chat and the model never reads it. |
| `HeldReads.ReadOnce` | No harness, this one or the next, reads it a second time. | The agent does the same work twice. |
| `HeldReads.ShownOnce` | The transcript shows it once, however often it is given. | The chat shows one message twice. |
| `HeldReads.NotRefused` | No send fails because the harness was on its way out. | `message_agent` says `session_not_found` for a child that is still in the list. |
| `HeldReads.CutStaysCut` | A message whose turn a Stop cut is not given to a later harness. | Work you stopped starts again at the next relaunch. |
| `HeldReads.StoppedStaysDown` | Nothing but the person resumes a session a person ended. | A child's report brings back the chat you ended. |
| `HeldReads.NoReportWakesStopped` | A restart doesn't resume a session for a report alone while a Stop of its last turn stands. | You stop a Lead, the server restarts, and a child's report sets it going. |
| `HeldReads.StoppingWritesNothing` | While the server stops, no report is written to a session or relaunches one. | The report goes to a harness that is killed before it reads it. |
| `*.TypeOK` | The variables stay in their domains. | None, it only guards the model. |

Results per provider (`expected.txt`), over all of a provider's configs:

| Rule | claude | codex | OpenCode | agy |
|---|---|---|---|---|
| `NoLostUserMessage` | PASS | PASS | PASS | PASS |
| `NoLostAgentMessage` | FAIL in `-thirdlaunch` | PASS | PASS | FAIL in `-nosender` |
| `NoDoubleSend` | PASS | PASS | PASS | PASS |
| `TurnProgress` | PASS | PASS | PASS | PASS |
| `AskResolution` | PASS | PASS | PASS | PASS |
| `AskVisible` | PASS | PASS | PASS | PASS |
| `SenderTold` | PASS | PASS | not modeled | PASS |
| `AskClosesOnAnswer` | PASS | not modeled | not modeled | not modeled |
| `ResolvedOnce` | PASS | not modeled | not modeled | not modeled |
| `InterruptSafe` | PASS | PASS | PASS | PASS |
| `InterruptHonored` | PASS | PASS | PASS | PASS |
| `NowAnswered` | PASS | PASS | PASS | not modeled |
| `NowSettles` | not modeled | not modeled | PASS | not modeled |
| `ReplyBeforeEnd` | not modeled | not modeled | PASS | not modeled |
| `StopSettles` | not modeled | not modeled | PASS | not modeled |
| `EndIsItsRuns` | not modeled | not modeled | PASS | not modeled |
| `EndClosesSomething` | not modeled | not modeled | PASS | not modeled |
| `StoppedStaysStopped` | not modeled | not modeled | not modeled | PASS |

The two `NoLostAgentMessage` failures are one behaviour, finding 50. codex and OpenCode have no config
with a third process, so there the same code (`relaunch_held`) is simply not reached.

`InterruptSafe` follows from `TurnProgress` and `AskResolution` together in `SessionTurns`, `CodexTurns`
and `AgyTurns`. It is kept for its plain message. A rule that a config cannot break is not listed for it:
`CodexTurns-now` and `-nowcompact` have no agent, `-three` no ask, and the one typed message of
`-compact` is a `/compact`, which codex never holds for the turn's end.

In `OpenCodeTurns` a stored echo keeps a message only while OpenCode does not
hold it parked and unread with nothing on its way to run it: an echo stored at
send for a message no run ever reads would otherwise pass the rule. A message the
composer still shows as waiting does pass it, so `NothingParked` asks OpenCode's inbox;
the main config, `-death` and `-twogaps` leave that rule out.

## A message sent mid-turn

What every native chat driver owes the desktop, a new provider's included.
`AgentDriver` has one method per way to send (contract/driver.rs), each `Ok` only once the
driver holds the message:

- `send_user_turn` (an agent's message, a stage follow-up, a goal iteration) takes
  a message as its provider always has. It never cuts a turn.
- `send_next_step` (Enter): the harness reads it at its next step, in the same
  turn, in the order sent. It never ends a running command. Where the harness can
  move one to the background it does (claude, OpenCode); where it cannot (codex)
  the message is read when the command ends, or sooner if codex's shell tool returns
  with it still running. A slash command waits for the turn's
  end, as in Claude Code, and never reaches the model as text.
- `send_now` (Cmd+Enter): the turn is cut and the message answered next. It
  settles every open ask as withdrawn, and moves a running command to the
  background first where the harness can.
- `send_waiting_now` (Cmd+Enter with an empty box): the same for a person's
  messages the driver still holds; `Ok` with nothing to do when none is.

Antigravity has Enter but no send now, since its `session/cancel` kills running
commands, background ones too (agy 1.6.4). Its Cmd+Enter does what Enter does
(`can_cut_to_send` in store/delivery.rs), and `send_waiting_now` does nothing. Its
differences:

- agy takes a prompt in as it arrives but first finishes the message it is writing,
  so the echo comes at once, or at that message's end when agy is writing, and the
  message stays in the chat when Esc follows. Don't send it again: agy keeps it. In the run
  measured it answered once the command passed the 10 s wait the model gave it, and
  the command's result still reached the model.
- The desktop holds a message that starts with `/` for the turn's end, and every
  later one behind it, and sends nothing into a turn a built-in (`/compact`,
  `/usage`) opened: nobody has checked that agy runs a command sent mid-turn.

All four keep these rules:

1. Echo a message sent into a turn only when the harness says it read it. Until
   then it is a chip the person can cancel.
2. Cut only for a message the harness has not read (`NowAnswered`). A harness that
   can check does so itself (claude's `message_uuid`); otherwise keep the message
   out of the turn being cut (codex holds it, OpenCode sends the cut first), or
   withdraw it and see it come back before cutting (OpenCode's `recall`).
3. A message the cut turn did not read runs next, once (`NoDoubleSend`), with any
   others waiting. One the turn did read is not sent again.
4. If the turn ends by itself first, the message still opens the next one, and the
   cut must not land on that one.
5. After an `interrupt` (Esc), a send now still pending cuts nothing more. Its message
   runs next, or is handed back if the driver withdrew it (OpenCode).

The desktop hands Enter over at once unless an ask is open: then it waits, since an
OpenCode ask that is refused ends the run with its inbox unread. A server without
the `send_now` feature gets `send_next_step`'s behaviour for Cmd+Enter.

## Run it

From the repo root:

```sh
.claude/skills/verify-native-chat/check.sh
```

It runs on this machine, on half its threads (`HYPRLAYER_VERIFY_THREADS` sets another number).
It prints `PASS`/`FAIL` per rule, compares the list with `expected.txt` (a `#` starts a note to
the end of the line), and exits non-zero when they differ. `check.sh --only CodexTurns` checks the
configs whose name contains that text and skips the comparison; `--configs` lists every config
with its bounds and rules, and `--config CodexTurns-now` runs exactly one.

A state where nothing can happen prints ERROR for every rule still unresolved. Each model's `Done`
action marks its real end states, and is offered only there. A step that changes nothing is no step,
since one that is always possible would hide every stuck state. Where a person or a fault can nearly
always act, that check sees little, so those models have a rule instead: `GoesOn`, `NothingHangs` or
`NothingStuck`.

One search checks every rule of a config still unresolved. It is breadth-first and stops at the
shortest path that breaks any of them; that rule is FAIL, and the search runs again without it, so
each FAIL's path is its own shortest and the passing rules share one full search.

The whole area peaks under 3 GB on 8 threads; the main `OpenCodeTurns`
config is the only one over 10 M states. The search keeps 16 bytes and up for each state and the whole
of the level it is on. A run that ends with `Killed` ran out of memory and says nothing about the rules.

States of each config:

| Model | States |
|---|---|
| `SessionTurns` | 3,461,081, `-thirdlaunch` 7,795, `-context` 2,350,898, `-contextexit` 1,881,853, `-now` 1,643,595, `-nowagent` 3,400,201, `-nowcontext` 2,881,715 |
| `CodexTurns` | 6,632,880, `-compact` 4,591,582, `-agentcompact` 6,941,984, `-now` 6,678,272, `-nowcompact` 5,598,904, `-three` 5,368,556 |
| `OpenCodeTurns` | 19,452,553, `-command` 2,099,334, `-commandmoved` 7,318,151, `-death` 1,122,043, `-gap` 541,623, `-moved` 4,049,225, `-now` 2,226,374, `-nowgap` 476,780, `-stop` 699,346, `-takeback` 796,837, `-takecommand` 1,030,478, `-three` 1,905,908, `-twogaps` 626,324 |
| `AgyTurns` | 5,468,411, `-stops` 5,502,226, `-steered` 232,197, `-twice` 92,429, `-agents` 120,392, `-nosender` 20,062, `-late` 222,863, `-earlypublish` 429,485 |
| `RestartWake` | 1,010 |
| `PtyResume` | 1,327,877, `-nowait` 3,426,326, `-rolledback` 1,702,644, `-crossed` 2,621,124 |
| `SessionSync` | 3,926,831, `-restart` 6,783,584 |
| `LeadNotices` | 487,668 |
| `StartCrashes` | 227, `-main` 506 |
| `FailedStart` | 550, `-main` 872, `-leftover` 1,229, `-resume` 962, `-aside` 1,022, `-carry` 741, `-alone` 623 |
| `StopMark` | 2,933,576, `-agent` 3,004,882, `-command` 3,022,401, `-notice` 2,995,858 |
| `HeldReads` | 67,858, `-echo` 51,420, `-lasttry` 79,668, `-sweep` 61,172, `-refuse` 60,223, `-store` 85,593, `-cut` 69,598, `-wait` 70,120, `-stopped` 70,107, `-latestop` 118,327 |
| `CutReply` | 1,261,129 |
| `KeptSends` | 13,563, `-overtaken` 27,676, `-passed` 55,556, `-unflushed` 27,844, `-ahead` 24,500, `-ask` 6,594, `-cutonly` 14,219, `-early` 151,893, `-forgets` 680,982, `-gate` 22,051, `-held` 164,807, `-late` 24,339, `-mark` 17,237, `-newid` 483,665, `-removed` 64,603, `-reply` 39,254, `-row` 269,955, `-spent` 46,703, `-stop` 17,497, `-twostep` 80,332, `-unlogged` 39,646, `-unshown` 43,962, `-unstored` 231,613 |
| `ParkedSends` | 1,726, `-place` 11,693 |
| `OldHarness` | 260, `-gone` 878, `-lock` 1,384, `-own` 1,358, `-who` 456, `-stop-resume` 822, `-resume-stop` 1,035, `-stop-wait` 1,048 |
| `RewindOwed` | 242,215, `-again` 242,610, `-early` 432,367, `-echo` 340,812, `-first` 239,097, `-gap` 288,733, `-half` 254,676, `-main` 210,225, `-revert` 269,282, `-uncut` 377,494, `-undo` 344,037 |

`session_turns.rs` and `lead_notices.rs` drop values nothing reads again (`without_dead_values`), and
so do the other models that set `DROPS_DEAD_VALUES`. Two states with the same key count as one, so a
key is sound only when states that share it break the same rules and take the same steps to states
that share a key again. `--audit` checks just that.

`session_turns.rs` drops:

- what the log and the bookkeeping say of a message that is safe whatever happens next, and how
  often claude took it in once nothing can give it to claude again;
- the sends left to a message that can't go out again, and its chip once nothing reads it;
- whether you pressed Stop, once no chip waits for a hand-back;
- whether a sender can be told, and the resend mark, of a message no longer held;
- the stored row and the resolutions of an ask that can't open or resolve again;
- the state of a driver whose process ended, and what claude asked before once no process follows.

It also swaps the two asks, and the two composer messages, into one order. Nothing in the code
compares their ids, every action treats them alike, and no rule names one, so a state and its swapped
twin behave the same. The order is by all that is known of each: its fields and its places in every
queue.

`lead_notices.rs` sorts its notices for the same reason, and forgets everything about one that is
settled (not held, not recovering, no unread copy) and broke no rule, since no step reads it again.

`open_code_turns.rs` drops what no step reads again: the log once no read-back can come, an ask that is
over, a message that is done, the last read-back and the last stop. The audit refused three that looked
right, one of them only on `-death`, so audit a change there on every config:

- a harness's `Exited` queued ahead of an echo still hands the message back, so `stopped` is read (`-death`);
- `woken` is still read for a message whose delivery is on its way (`-stop`, `-twogaps`, `-takecommand`);
- `streaming` cannot go while a queued event will set it: a reload would then change nothing on one side only.

`agy_turns.rs` leaves out prompt ids beyond their order, which of `First` and `Second` is which, a turn end's
details once no launch can follow, `Delivered` against `Unechoed` once the send has landed, and `Returned`
against a send known to have failed. `kept_sends.rs` renumbers ids and compares rewinds only by order, which
is what keeps its states finite: drops, crashes, turns, Stops and rewinds have no limit there, so
`--every-value` never ends and only `--audit` proves its key. Its two messages are not interchangeable: they are typed in order.
`pty_resume.rs` and `session_sync.rs` drop dead values too. The other models keep every value.

**A key never erases a value that breaks a rule.** `resolutions` and `delivered` are dropped only
while they are at most 1. Dropped at 2, the state that breaks `ResolvedOnce` has the key of a good
state seen earlier, its rules never run, and the break passes. That happened while this key was
written, and `--audit` on the correct model does not show it. So after a change to a key, plant the
breaks below and compare each with and without `--every-value`: both must fail the same rules.

Other reductions are in a model's steps, not in its key, so `--audit` can't check them. In
`session_turns.rs`:

- `skip_answers_to_settled_asks` takes an answer out of claude's stdin once its ask is settled there.
  Claude reads such a line and does nothing, an ask never opens again, and while the line is unread
  no rule can fail that does not fail once it is read: the rules that look at stdin ask whether it is
  empty, or for a message. So each state without the line is one the longer pipe reaches by reading.
- `Interrupt.sent_before` forgets a message once claude read it, since only an unread one can have
  been overtaken.
- Events nobody acts on (an `init` after our own frame, a withdrawn ask's later outcome) are not sent.

In `agy_turns.rs`, `skip_idle_news` takes `Relaunched` and `OtherToolResult` off the queue in the last
launch, where storing them changes only the queue. `kept_sends.rs` has one of the same name, for news that
changes nothing on arrival. Both are argued, not checked.

In `open_code_turns.rs`, `skip_what_changes_nothing` leaves out of the three queues what would change
nothing when read. The skipped state is one the full model reaches too, by reading that entry, and a
rule broken before the read is broken after it. Those entries are:

- events: one about an old id, a `Started` or `Step` when a run is known to go, a delivery or withdrawal of
  a message no longer waited for, whatever a read-back under way will tell anyway;
- requests: an answer to an ask no longer open, a cancel of a message not in the inbox, a wake that finds no
  message, all but prompts to a dead OpenCode;
- what the server tells the app: `Resolved` for an ask not shown that cannot open again, `Reply` or
  `Error` when the app already shows the turn working.

That was checked on the twelve smaller configs, with skipping off and on: the states reached, each with its
skippable entries taken out, are the same set, no skip hides a broken rule, and five planted bugs broke the
same rules both ways. The main config is too big to run without skipping, so there it rests on the argument
and the twelve. Repeat this for any change to those functions.

In `session_turns.rs` and `lead_notices.rs` the bounds are on what is in the pipe, not on a total: at most two unread stops in `SessionTurns` and
one or none in its other configs, any number of app reloads and, in `LeadNotices`, of deaths, restarts, reloads and
refusals. That is more behaviour than a total allows, and there is no counter to multiply the states.

After a change to `without_dead_values`, or to what a step reads, run
`check.sh --only <Model> --audit 300000`: it proves, on the first 300,000 states of each config, that states
which share a key behave the same.

**When a rule fails,** its shortest path is printed in the user's words, with each action and
state, and kept in `target/verify/native-chat/<Model>.<Rule>.txt` (`--out DIR` moves it). `say` and
`scene` in each model give the words: add a line there for any new action.

## How to read the models

- An action that writes to claude's stdin is `Action::Writes(act, stdin)` in `session_turns.rs`.
  `Stdin::Closes` is the case where claude is dead and this write is the one that finds out: until
  then `write_line` succeeds and the line is lost.
- `Driver.heard` in `session_turns.rs` is `Inbox.lifecycle`. `Nothing`: claude has written no line,
  so every waiting message is unwritten, and none is after that. `AFrameOfOurs`: claude sent a
  lifecycle frame of one of our messages. `OnlyItsOwnTurn`: claude has only opened a turn of its
  own, whether it sends frames is not known yet, and a message goes out and echoes at once.
- `Driver.now` is the waiting message a send now is for, while a command moves to the background.
  `Message.delivered`, `Ask.resolutions`, `dropped_stop` and `cut_own_answer` are what only the rules
  read.
- `Interrupt` disarms a send now, and after its own line denies every ask still pending, each with a
  withdrawn resolution (`ClaudeDriver::interrupt`). `first` is which of two asks goes first, since
  the code drains a `HashMap`.
- `Relay` is one step from the relay through the actor to the desktop: the fan-out reaches the
  desktop in order, and no rule needs the desktop to lag the actor. It lags the harness through
  `Claude.stdout` and `Driver.bus`.
- `ClaudeOpensOwn` stands for background work that ended while no claude ran, or a CLI that greets
  as it starts. It is only the first turn of all, so a relaunch after an earlier turn that opens
  with one is not covered.
- `Interrupt` marks a message on show as failed so that `kept` holds: its sender hears no more
  than of any cut turn. A notice of hyprlayer's own has no sender and stays held.
- An agent's message counts as kept by its transcript row only where claude may open a turn itself
  before its first frame of ours, whose output `read_by` takes for a reading.
- Messages are numbered with the composer's first and the agent's last. What waits is written and
  echoed in the order it was sent (`Inbox.waiting` is a `Vec`). A queue that outgrows its places stops the check with a panic: give
  `Seq` more room.
- In `stop_mark.rs`, `Kind::Person` stands for what a person types or a goal's step, and
  `Kind::Agent` for another session's message, which the log holds only as claude taking it in.
  `Kind::Command` is one claude answers itself, asking no hook (`/context`, `/compact`, `/cost`).
  A resumed claude has no background command until its first turn starts one.
- In `lead_notices.rs` a harness reading a notice and the relay releasing its row are one step,
  since `HeldReads` covers what can come between. While a reload holds the Lead lock
  (`reloading`), only steps that take neither that lock nor the op lock run. `unread_copies` counts
  the copies in a harness's pipe, so a hand-over that ignores `handed` (`SessionRegistry::claim`) shows
  as a second reading.
- In `old_harness.rs` a harness is a number, given in the order they start; 0 in `live` is none.
- A config that puts back what the code did before, or leaves one thing out, names it in its file's
  `Design`. `checks()` at the end of each file has the config with its design.

`codex_turns.rs`:

- The driver's fields have the `Translator`'s own names. `can_be_told` is picked at the start, one initial state per choice.
- `Stdin::Holds` and `Stdin::Closes`: a line reaches codex while `write_loop`'s receiver lives. A dead
  process loses it, and the write may or may not be the one that shows the driver its stdin is closed.
- `DriverRelease`: any moment of a running turn stands for the end of a step or a running command. A
  turn being cut takes none.
- `ClientNow`: the message is held and never steered, so the turn it cuts cannot have read it. A
  `/compact` sent now is declined, and its sender resends it at the end the cut brings. With no turn it is a plain send.
- `Interrupt { by_composer }`: only the composer's own Stop makes a handed-back message come back to the
  composer (`Returned`) and not to the queue. A stop by `stop_agent` or a goal leaves that as it was.
- `CodexRead`: before `turn/started` codex answers an interrupt with "no active turn to interrupt" and
  runs the turn. `settled_first` is the approvals whose item completes (a declined result) before
  `turn/completed` when an interrupt settles them; whether each does is left open.
- `CodexOtherTool` is a command that needed no approval ending while others wait on theirs.
- `DriverRead` of `Eof`: replies still pending fail, and their tasks' events trail `Exited`, which ends
  the relay, so the model leaves them out. Of a refused `turn/start`: what was held for that turn is
  declined before the failed `TurnDone`, and only when no other turn is coming.
- `Relay` waits until `resend_due` is empty: `send_dropped` runs after the turn's `TurnDone` reaches the
  actor and before the next event. A relaunch hands no chip back: the exit did, and what was sent since is
  the new process's.
- `NowAnswered`: codex would not run again a message whose turn was cut after it was read.

`cut_reply.rs`:

- `Kind::OpenCode` stands for antigravity too: `Init` comes as the thread opens, as codex's does, and it
  never carries out a rewind.
- `TurnEnds`: a turn can end with no reply stored after deltas (the harness took it back). `told: false`:
  claude may say nothing of the end of a turn a rewind interrupted.
- `SaveDue`: a saved piece takes the place of one that starts where it does, so `pieces` is indexed by
  where each starts.
- `Killed`: a stop the server did not live to finish owes nothing (`owed` goes back to 0). What the harness
  writes after a SIGKILL of the server reaches no one.
- `Promise` is the rules' bookkeeping: the deltas the database has held (`held`), those the server had read
  or been sent when it was asked to stop (`owed`), those of an ended reply no rewind removed (`due`), and
  whether a rewind or a turn's end let the reply go (`let_go`).

`failed_start.rs`:

- It starts with the start prepared (`prepare_start`) and waiting in the server's memory for its launch call.
- `Stop` can come at any step, a restart's own included: what the actor had not stored is gone. A clean stop
  kills the harness; a crash can leave it running (`harness_outlives_it`).
- `Recover { harness_outlasts_the_kill }` keeps the harness as a leftover: `PromptUnread` when the prompt was
  still in its pipe. An orphan comes up too, with the prompt in its pipe, and nobody reads its `Init`.
- The wake decides by the row's conversation id (`conversation_known`), which the actor stores with `Init`, and
  so does a Retry. `NeverAlone` looks at the log instead.
- `RetryRefused` is claude's "Session ID ... is already in use" (`-resume`) or "No conversation found"
  (`-aside`). `FailureShown` and a Retry's guard share one condition, `at_rest_unstarted`.

`held_reads.rs`:

- An idle inbox echoes a message as it is written; one sent into a turn echoes once read. What a harness was
  given and had not read dies with it (`end_harness`).
- `Stop`: the message on show is the turn it cuts, read or not. A report stays, to be read with the reminder
  that the stop stands (`StopMark`). The turn cut may be one a person's own message opened.
- `ServerRestarts`: `hand_on_all` has waited for each `Waiter`, up to `TEARDOWN_BUDGET`, before every harness is
  killed. What the relay has not stored is gone, and so is a report whose `Waiter` still waits.

`start_crashes.rs` starts after the first crash: one crash counted, its card in the log, the message back in
the queue. It rests once the message is delivered, or detached with launches refused or used up:
`max_launches` (8) only bounds the search. A refused resume puts the message back at the head of the queue,
which changes nothing, so it is no step.

`pty_resume.rs`:

- `acts` (messages, desktop launches, Restarts and closes) only bounds the model. `received` counts restart
  resumes since the last finished turn or a person's relaunch; it is the rule's own count, beside the row's
  `resumes`.
- `NoResumeWhenArchived` reads only the outcome: no process in an archived workstream.

`rewind_owed.rs`:

- `Harness`: claude cuts only its memory while it runs, codex cuts its thread, `CutIntoAFork` is older codex
  threads and antigravity, OpenCode is cut at rest.
- `launch_brings_back` is what the harness's own file holds, `in_mind` what the running one knows. `log.owed`
  holds every length the harness can have, since a cut it has not told of carrying out.
- `Refuses { a_message_waits: true }`: a rewind refused at once cuts nothing when a message waits.
- `Echoes`: the message joined a turn the rewind removes, so it is no turn of its own.
- `before_the_first_removed`: claude resumes at the row before the first one a rewind removed.
- `Restarts`: its turn comes once no other launch or rewind runs, and what the harness said is logged by then.

`open_code_turns.rs`:

- `Driver` is what the driver knows, `Core` its steps over that, and `Books` what only the rules read.
- `Reads::AtOneMoment` is a read-back whose two ends agree; `Reads::WhileOpenCodeMoves` one past its bound,
  whose requests are separate steps. With `AtOneMoment` a reply comes with its message's delivery: a read-back
  that falls between the two only has less to fold in.
- `Interrupt { returns_messages: true }` is a stop pressed in this app, whose handed-back messages go back to
  the box (`Returned`); `false` is anyone else's, and they wait to be sent again (`Queued`).
- `OcPostReply` is `OcPost` on an answer to an open ask: taken, refused with the run ending, refused with
  another run starting (2.4), or lost.
- A message sent again has a new id in the code, so `hides` turns every queued event about the old one into
  `OfAnOldId`, and an `Answered` for one says nothing about the new one (`Prompt::OfAnOldId`).
- After the OpenCode server dies its durable inbox stays for a resume, which the model leaves out: a message in
  it counts as kept.
- A message handed back with no turn open still needs a turn's end after it: the relay resends an agent's at one.
- `SseDrop { loses_an_event: false }` is a stream that reconnects having lost nothing.

`agy_turns.rs`:

- agy answers a prompt in one of four ways. Idle: it starts the turn, or fails the prompt with a generic
  internal error without taking the message. Busy with an ask open: it refuses (`RefusedWhileAsking`, the
  ask-open `-32603`), or fails it. Busy with no ask open: it ends the prompt before with a plain `end_turn` and
  goes on under the new one, or fails the new one.
- An allow answer closes only its ask, and the turn goes on. A deny answer closes every open ask and ends the
  turn with `end_turn`. The answer goes into the pipe ahead of the prompts it releases, so agy closes the ask
  before it reads them (but for `AgyRefuseAfterAnswer`).
- A message is held back behind an unread note because a refusal of the prompt that carries the note would let
  the message run ahead of it.
- `Write::BreaksPipe`: a write to an agy that has died may or may not find the pipe broken, so both are tried.
- `Debt`: `ServerCut` is a turn the server itself cut, and only a person's typed message then says it was
  stopped; `Stopped` is one a person cut, and any message says so. `left_open` holds the same for agy's own history.
- `StopLog.turn`: `OwnCommand` holds only one of agy's own commands, `Sent` a prompt agy has not answered yet,
  `Read` one it has. `marks` holds the stopped prompts that have no row yet.
- A crash and a person's end from another device are logged as an exit. The server's own stop and another
  client's restart are not, and their cut counts as a Stop only when a cancel was already on its way to agy.
- The desktop's queue waits when another client ends the chat: its own send would start agy again (`flushed_into_end`).
- `RestartKeeps` looks only at messages given up while the last exit was a restart (`restart_gave_up`). A row
  recorded after a crash is released and its sender told once (`recover_late_hold`), and no later launch sends it again.
- The server's own stop first makes the driver refuse sends and decline what is unread (`shutdown`,
  `decline_unread`), then kills agy.
- With its stdin closed the driver declines each held-back message instead of echoing it
  (`flush_queued_prompts`). Declines go out in queue order.
- An exit does not hand back a message whose send is still unanswered; the desktop waits for the reply (`defer_hand_back`).
- No desktop attaches, reloads or restarts while another client's end or restart is still on its way to the
  log, so a tab opened in that moment is not covered.
- An agent's send and a relaunch may overlap here, although both take the op lock in the code. That only adds behaviour.

`kept_sends.rs`:

- Each message has one owner at a time: the desktop until the log shows the message, then the server's row until
  claude has read it.
- Each send has an id of its own (`Id`: message and attempt). Asking again keeps the id; sending anew makes another.
- A message for an idle claude is echoed, and stored, as it is written. One for a busy claude is echoed when claude reads it.
- The desktop can hear that a message was given back after it hears that the turn ended.
- `LosesTrack`: a reservation lapses, or the actor that kept it retires, and only the row still says the message is there.
- `Rewind`: with nothing waiting, a claude that refuses is relaunched on the conversation it had, and the desktop
  says so. What a leftover read unshown came later than the cut, so it is cut too. The boundary carries on what
  an earlier boundary it cuts said was declined or taken back.
- `events_pass_replies` (`-overtaken`, `-passed`, `-unflushed`): in the other configs every reply comes first, so there the desktop never
  needs its second ask, and forgetting it breaks no rule. In `-overtaken` it breaks `NothingStuck`.
- `StopKind::LinkLost`: the desktop never hears what was taken back, so it does not interrupt the turn.

`session_sync.rs`:

- `stored`, `applied`, `queued` and `heard` count rows, so each is one more than the last seq it covers.
- An unattributed row (the server's or an agent's) routes like this desktop's own while the tab is attached,
  except that it waits behind held rows. So `Store` tries it only for a stranded tab, where it differs.
- `queue` is an attachment's room without the slot kept free for `Lagged`.
- A harness ends only outside a turn, since its exit row closes any open turn.
- Someone else can resume the session: another device, an agent's message, or the wake after a restart.
- A page that reaches the last row a revision named clears the strip.
- `skipped` checks every folded row against the one before it; `folded` holds all of them, to catch a gap at the end.

## Known findings (the baseline in `expected.txt`)

One is open: 50, by design. The rest are fixed.

Findings 1 to 5 and 17 are claude's (`SessionTurns`) and the shared models'; 6 to
11, 19 and 33 are codex's; 21 to 30 and 36 are OpenCode 2's; 51 and 52 are the PTY agents'; 53 is antigravity's; 54 to 56 are the desktop's (`KeptSends`, `ParkedSends`). Each path was walked step by step against the
code. A provider FAIL counts as confirmed only once it has been reproduced live
in a debug instance; each says "reproduced live" (by whom, and the evidence) or
"model only". Findings 2 and 5 are fixed, and each was reproduced live
before and after its fix in a debug build with the window widened by a
scratch delay (the PR that fixed them has the evidence).

1. **Fixed: `AskResolution`, `InterruptSafe`: an ask claude settled itself reopened on a reload.**
   Claude writes `control_cancel_request` for a `can_use_tool` it settles
   without us (answered on claude.ai over Remote Control, allowed by a hook,
   cut off by an interrupt), then the tool's result. Until #520,
   `parse_line` made the cancel a `System` line and `pending_permissions`
   kept the id for the life of the process. The live card closed on the
   tool's result (`settle_answered_prompt`), but every later tail read named
   the id in `open_request_ids`, so `list_turns` re-sent the ask and
   `settle_unwaited_asks` kept it: the reopened session showed "needs
   approval", `isBusy` held back your next message, and the composer's stop
   could not decline an ask claude no longer had. Shortest path (18 steps):
   you send, someone presses stop, claude asks, reads the interrupt,
   withdraws the ask and ends the turn; the desktop shows the ask, then its
   result, then `TurnDone`; you reload and the ask is back. #520 (56dd7016)
   parses the cancel as `ParsedLine::ControlCancel` and drops the id from
   `pending_permissions`. The model follows the fixed code and passes; with
   the cancel ignored again it fails both rules.
   An earlier version of this skill, without tool results in the model,
   said the live view stayed stuck too. It does not: real claude 2.1.330
   writes the tool's result right after the cancel (the interrogate
   workstream's trace), and that closes the card.
2. **Fixed: `NoLostUserMessage`: a direct send could vanish when claude exited.**
   `deliver_message` sent with no chip, so nothing handed the message back on
   `exited`. Two paths:
   - The exit window (4 steps): claude exits; `read_and_wait` broadcasts
     `Exited`; you send before `spawn_relay` forwards it and calls
     `registry.remove`. `require_live` still found the driver,
     `send_user_turn` broadcast the echo behind `Exited`, and `write_line`
     returned Ok because `write_loop`'s receiver was still open. The relay
     forwards `Exited` and stops, so the echo was never stored.
   - The held echo (6 steps): an agent's message starts a turn and the
     driver reads its lifecycle frame; your view still shows idle, so you
     send directly; the inbox is not `idle()` and `lifecycle` is set, so the
     echo waits in `Inbox.waiting`; claude exits before its next step. No
     echo, no chip, no error: the optimistic row stayed until a reload
     dropped it.
   Fixed on both sides. `deliver_message` keeps each direct send in the
   entry's `unechoed` list until its echo; `exited`, a `cancelled`
   `commandLifecycle` naming it, and a fold or pull that brings in an exit or
   relaunch newer than the send (`settle_folded`, by `held_after_seq`) take its
   optimistic row out and put the message back at the front of the queue.
   A live `relaunched` does not: it follows the exit that already handed
   them back, and a later one may be this send's own resume (the model finds
   a double send in 20 steps if it does). `read_and_wait` marks the inbox
   `ended` before it declines the held echoes, and `send_user_turn` then
   refuses with `session_not_found`, which `deliver_message` turns into a
   queued message. The server keeps no copy of a desktop's send, so a
   steered or direct message is resent by the desktop only.
3. **Fixed: `NoLostAgentMessage`: an agent's message to a session whose claude exits before taking it in was lost.**
   The same two paths, and no sender retries: `message_agent` and agent wakes go
   through `SessionService::send`, restart wakes and follow-ups through
   `send_app_turn_held`, and none keeps a copy to resend. The common case is
   the held echo: an agent messages a session mid-turn, then the session is
   stopped, crashes or is killed before claude's next step.
   Fixed by recording each such message in `held_messages` (`held::hold`,
   from `SessionService::send` for an agent author and from `send_app_turn`)
   until claude has read it (`held::release`; until finding 38, until its echo). After a crash or kill the
   relay tells each sender it can (`message_agent`'s caller) with a wake turn
   ("Your message to session … was not delivered: the session exited before
   reading it") and forgets those; a message with no one to tell stays. A
   relaunch (`launch_driver` with `resume`, including a server restart's
   wake) sends what is left once more, in order (`held::resend`); one
   already resent is reported instead. Ending a session quietly (archive)
   reports and forgets the rest, and so does the restart sweep
   (`sweep_after_restart`) for a session it can't resume, save a report. `read_and_wait` also declines
   each echo still waiting when the process ends (`commandLifecycle`
   `cancelled`). e2e: `agent_spawn_and_message`, steps "a message its
   harness held when it crashed goes back to its sender" and "the restart
   resends the held message once".
4. **Fixed: `NoWakeWhenArchived`: a wake checked before an archive still resumed the session.**
   `wake::check` reads the workstream's status once (wake.rs:170), and
   `wake_one` re-reads neither it nor `ended_at`; `archive`'s
   `end_quietly_and_await_exit` does nothing for a session with no live
   harness. Path at 3e779f61: the server restarts, the waker checks the
   session, you archive the workstream, the waker resumes claude and sends
   the wake turn. #517 (08e0c131) fixed it: `launch_driver` now takes the
   workstream's lock and refuses an archived workstream (`hold_unarchived`),
   and archive holds the same lock while it stops sessions and writes the
   status. The model follows the fixed code and passes.
5. **Fixed: `WakeBounded`: a restart before the wake turn was stored did not count.**
   `unanswered_restart_wakes` counted stored restart-wake `UserMessage` rows since
   the last `TurnDone`. A wake whose echo was still between `send_user_turn`
   and the actor when the server stopped again was not stored, the row was
   `Running` again (`launch_driver` set it), and its last turn kind was still
   the cut-off `userMessage`, so `settle_stale_sessions` queued another
   wake. Four restarts that each landed in that window woke the session a
   fourth time. Fixed by counting attempts on the session row:
   `wake_one` calls `record_restart_wake` after the resume and before
   `send_app_turn_held`, and `check` reads `unanswered_restart_wakes`, which
   counts from zero again once a `TurnDone` is stored after the last
   recorded wake (`restart_wake_seq`).

6. **Fixed: codex `AskResolution`: an approval codex settles itself stayed open.**
   Reproduced live by the "Interrogate codex and opencode chat" workstream in
   the debug app with real codex: after an interrupt, "Turn interrupted" sits
   under a live Allow/Deny card, the status bar keeps "Waiting for
   approval" and Stop, `openRequestIds` keeps naming the ask, and a message
   queued after it never sends. `pending_approvals` lost an id only in
   `respond_permission`, and the Translator dropped the
   `serverRequest/resolved` codex 0.171 sends after `turn/completed` for a
   request it settled itself, so the card and every reload kept it.
   Shortest path (15 steps): an agent's message starts a turn, codex asks,
   someone presses stop, codex ends the turn with the approval settled; the
   desktop shows the ask after `TurnDone`. Fixed: `serverRequest/resolved`
   removes the approval or question with that rpc id and emits
   `PermissionResolved {allow: false}` or `QuestionAnswered`; an ask the user
   already answered is gone and emits nothing. `InterruptSafe` failed on
   finding 8's stale turn id until that was fixed too.
7. **Fixed: codex `NoLostAgentMessage`: a steer codex never committed was dropped while the session stayed live.**
   The mechanism was reproduced live by the interrogate workstream (a steer
   codex drops on an interrupt is never resent or reported); the
   end-of-turn path below is model only. An agent's message to a busy session
   goes out as `turn/steer` with its echo in `steering` and the message in
   `held_messages`. If codex accepts it and then completes the turn before
   its next step, `turn/completed` runs `decline_steers`: a `cancelled`
   `CommandLifecycle`, and no echo. Nothing on the server reacted to it, so
   the agent's message stayed held, unread and untold, until the next
   relaunch (13 steps). A refused steer (`expectedTurnId` no longer running)
   declines the same way. The relay now keeps the ids cancelled during a
   turn and, once that turn's `TurnDone` has gone to the actor, sends each
   held one again as the next turn (`held::send_dropped`, `RelayResend`); a
   refused resend is reported. e2e: `agent_spawn_and_message`, step "a
   message its harness dropped when the turn ended is sent as the next
   turn". The rule passes with finding 8 fixed, and fails again (14 steps)
   with the resend removed; before finding 8's fix it still failed on that
   finding's path, where the stale `requested_turn` made the agent's first
   send a steer into a finished turn that codex refused with no `TurnDone`
   after it.
8. **Fixed: codex `TurnProgress`, `InterruptSafe`: a stale `requested_turn` (model only).**
   The `turn/start` task set `requested_turn` from the response whenever it
   ran, after any `turn/completed` the reader had already handled. The
   driver then believed a turn ran: the next message was sent as
   `turn/steer` into the finished turn and declined, and a stop waited for a
   `turn/started` that only the next turn sends. Shortest path (11 steps):
   you send, codex answers, starts and finishes the turn, the reader reads
   all of it, then the task runs. Not reproduced live: in the probe
   transcripts codex 0.171 wrote the response 4 to 33 ms before
   `turn/started` in all 26 turns and `turn/completed` came hundreds of ms
   or more later, so only the task's scheduling could open the window.
   Fixed: `observe_response`, which `route_incoming` calls for every
   response before its waiter, records the turn id (`turn_start_answered`)
   in the order codex wrote the lines; the task only reports a failed
   `turn/start`. A driver test reads the response, `turn/started` and
   `turn/completed` before the task runs.
9. **Fixed: codex `NoLostUserMessage` (model only).** The shortest path (4
   steps) was claude's exit window from finding 2: codex exits, `Exited` is
   broadcast, you send before the relay drops the driver; the echo trails
   `Exited`. Finding 8 added a codex-only path: a direct send steered into a
   stale turn is declined with no chip to hand back. The desktop side of
   finding 2's fix covers both, since `deliver_message` and `handed_back_by` are
   the same for every harness: the unechoed send goes back to the queue on
   `exited` and on the decline (`declined_message` names its id for codex as
   for claude). `CodexDriver::send_user_turn` does not refuse after its
   stdout ends as claude's does, so codex's window still returns Ok; the
   desktop resends. Not replayed against a live codex.
10. **Fixed: codex `AskVisible`: another command's result closed the card.**
    Reproduced live on the Mac debug app (codex 0.170, gpt-6.2-sol): in Auto
    mode, of two parallel Bash calls `curl` waited on approval while `sleep 3;
    ls -la` ran unasked, and ls's result closed the curl card: no card,
    "Running curl · 45s", `openRequestIds` still naming the ask, codex
    waiting. Denying one of two parallel asks closed the other card too.
    codex's `PermissionAsk` had `tool_use_id: None`, so `settle_answered_prompt`
    decided the newest undecided card with the result's tool name. Shortest
    path (11 steps). Fixed: command, file-change and permissions approvals
    name the call they gate (`tool_use_id` is the request's `itemId`, the id
    of the call's `toolUse` and `toolResult`), and the desktop already
    matches a card by `tool_use_id` when it has one. An MCP tool approval
    names no call and is still matched by its `mcp__` name (outside the
    model).
11. **Fixed: codex `InterruptHonored`: a stop before codex started the turn was dropped.**
    Reproduced live on the Mac debug app (codex 0.170, gpt-6.2-sol):
    `interrupt_session` 16 ms after `send_user_message` was dropped and the
    turn ran to completion (about 41 s). `CodexDriver::interrupt` returned
    Ok and sent nothing when neither `active_turn` nor `requested_turn` was
    set: from `turn/start` until its response or `turn/started` is read
    (2 steps: you send, you press stop). A turn id alone is not enough:
    codex 0.171 refuses a `turn/interrupt` sent after the `turn/start`
    response and before `turn/started` ("no active turn to interrupt",
    probe p13) and runs the turn to `completed`; a first fix that sent the
    stop on the response's id failed live that way (13 ms, a 30 s turn), and
    the model now has codex refuse it. Fixed: `interrupt` sends at once only
    for `active_turn`. Before it, while a `turn/start` is unanswered
    (`pending_turn_starts`) or its response named the turn
    (`requested_turn`), the stop reserves an rpc id (`deferred_interrupt`)
    and `route_incoming` sends `turn/interrupt` right after the
    `turn/started` it reads; a refused `turn/start` that leaves no turn and
    no other start drops the waiting stop.
12 to 16, and the first 17, described the OpenCode 1 driver (the v1 server
API: `prompt_async`, `session.idle`, message anchors and deletes). They went
with it when hyprlayer moved to OpenCode 2; this file's git history keeps them.
One of them carries over unchanged: when `opencode serve` dies, its
`watch_exit` sends every driver on it `Exited` (crashed), about 0.1 s after a
SIGKILL in the e2e (`ServerExited`; `OpenCodeTurns-death`).

17. **Fixed: `AskClosesOnAnswer`: an ask answered elsewhere stayed open until its tool finished.**
    After #520 the cancel took the id out of `pending_permissions` and emitted
    nothing, so nothing was recorded and the live card closed only on the
    tool's result. A deny writes that result with the cancel; an allowed
    Bash command writes it only once the command has run. Reproduced live
    (a PermissionRequest hook answering after 4 s, standing in for claude.ai;
    a 20 s command): the card and "Waiting for approval" stayed 24 s, and the
    log held no resolution. The cancel now emits the same event
    `respond_permission` or `answer_question` would, once: an id already
    answered here is no longer pending, and a later click finds none. A
    permission answered elsewhere is recorded as withdrawn (`withdrawn: true`,
    whose `allow` claims nothing), which removes the card. When the tool's
    result shows it ran (no error) or was refused (claude 2.1.330's rejection
    or "Permission to use … has been denied" text), a second
    `PermissionResolved` after the result records that outcome; an interrupt
    writes the rejection text, so it logs as denied. #561 first logged every
    withdrawal as `allow: true`, which `long_session_open` caught. The actor also
    sets the row back to running once the last open ask is resolved
    (`settles_last_ask`), and `wait_agent`'s `asks_after` and the goal gate end
    their wait on a resolution as on a tool result; before, both paths read
    "needs you" until the turn ended.

18. **Fixed: an ended session's actor lived until the server stopped.**
    Every read of a session (a reopened tab, `list_turns`, a tail read)
    spawned its actor, and nothing ever stopped one. Reproduced live: reading
    1,000 ended sessions left 1,003 actors (with the run's own three) four
    minutes later, and the server's RSS went from 68.9 MB to 92.8 MB. An actor
    now retires after `ACTOR_IDLE` (60 s) with nothing attached and no relay
    feeding it, and keeps its revision state in `sessions.actor_state` for the
    next one.

19. **Fixed: `CodexTurns.SenderTold`: an agent's message recorded just after the relay's report went untold.**
    `SessionService::send` checks `require_live`, then records the row and
    sends. If the harness exited in between, the relay's report ran before the
    row existed. Claude's driver refuses a send after eof (#527), so the row
    is released and `message_agent` returns the error; codex's
    `send_user_turn` returns Ok after its stdout ends, so the row stayed until
    the next relaunch or restart sweep and the sender heard nothing.
    Reproduced live with codex and a scratch 10 s delay after `require_live`:
    `message-agent` returned "sent" 10 s after codex was killed, the row
    stayed and no wake reached the sender. The send now settles its own row
    when the driver it used is no longer registered (`recover_late_hold`):
    sent to a relaunched driver if one came up in between (`launch_driver`
    takes no op lock, so a resume can run between `require_live` and the
    hold, and its resend then found no row), else reported to a sender who
    can be told, else kept for the next relaunch. Splitting the model's agent
    send at `require_live` found that relaunch path (`NoLostAgentMessage`, 7
    steps) before the resend branch was added.

20. **Fixed: `NoLostUserMessage`: a desktop reload dropped the sends it had not seen stored.**
    Queued chips, steered chips and direct sends waiting for their echo lived
    only in the entry's memory. Reproduced live: a message queued behind an
    open ask was gone after a reload, and a steered message whose claude was
    killed right after a reload was never resent; the log held only its
    `commandLifecycle cancelled`. They are now kept in `localStorage` per
    session and handed back by the first fold after the reload. With
    `ClientRestart` dropping every chip, `NoLostUserMessage` fails.

21. **Fixed (found by the model): OpenCode `NoLostAgentMessage`: a failed run left a steer parked.**
    A run that read the turn fails while an agent's message steered into it
    waits in the inbox; OpenCode leaves the rest of a failed run's inbox
    parked (the model assumes it, not probed), the turn ends as failed, and
    the agent's message is neither read nor handed back. Now the
    end of any run that was not a stop steers each undelivered message again
    (`PATCH /inbox/:id {delivery: steer}`, which starts a run for it).
22. **Fixed (found by the model): OpenCode `NoLostAgentMessage`: a stopped turn ended before its hand-back.**
    The stop withdraws the steered messages OpenCode has not read, but
    OpenCode ends the run first, so the driver's `TurnDone` reached the
    relay ahead of the `cancelled` hand-back, and the relay, which resends a
    handed-back agent message at the next `TurnDone`, never sent it again. Now a stopped turn's end waits for each withdrawal of a held
    message to come back (`Turn.stop_cancels`, `done_owed`), on every path
    that ends it: a run's end, a stop that found no run, a stop pressed with
    no turn open, and the read-back.
23. **Fixed (found by the model): OpenCode `InterruptHonored`: a stop left for the next run stopped the wrong one.**
    A first version kept a stop that found no run (`interrupted: false`) for
    the next run to start. A stale `started` event of a run that had already
    ended took it, and the stop landed on the run answering a message sent
    after the stop. OpenCode starts a run as it admits a prompt
    (the race probe: a stop sent right after the prompt's answer found the
    run 5 of 5 times), so a stop that finds none ends the turn and keeps
    nothing; a stop asked while a run is starting is still sent again when the
    driver reads that run's `started`.
24. **Fixed (found by the model): a run that keeps failing was woken forever.**
    With finding 21's wake, a message no run can read (a model OpenCode no
    longer offers fails each run before delivery) was steered again at every
    failed end: the model's states grew without bound. Now each message is
    steered again once (`Turn.woken`); one a second run also leaves unread is
    withdrawn and handed back, as a stop would.
25. **Fixed (found by the model): OpenCode `InterruptHonored`: a subagent's result ran a stopped message.**
    The stop interrupted the run and then withdrew the messages it left; a
    subagent's result woke the session in between, and the woken run read a
    stopped message and answered it. Now the stop withdraws every
    undelivered message first and interrupts after, so a woken run finds none
    of them.
26. **Fixed (e2e): a retired OpenCode server never exited.**
    The driver's POST queue held its core, which holds the queue's sender, so
    the task never ended and kept the server it posts to alive after a
    provider key change retired it (`opencode_resume`'s "the replaced opencode
    serve exits once no session runs on it"). The queue now holds the core
    weakly. Not in the model.

27. **Fixed (found by the model): OpenCode `NoLostUserMessage`, `NoDoubleSend`: a read-back took a prompt still on its way for withdrawn.**
    A message whose prompt POST OpenCode has not answered is in no inbox yet,
    so the read-back after a gap took it for cancelled and ended its turn;
    the prompt then landed. Now the read-back judges only messages
    OpenCode admitted (`Turn.admitted`, set when the prompt is answered), and
    only those are steered again or given up.
28. **Fixed (found by the model): OpenCode `TurnProgress`: a turn ended while a run went on.**
    A turn whose last message is withdrawn ends then, a run going or not
    (one that never read it), and that run goes on outside any turn: its end
    sends a `TurnDone` of its own (`Turn.shown_since_end`), as a run a subagent's
    result starts does. Without it the run's later asks and text landed after
    the turn's end.
29. **Fixed (found by the model): OpenCode `NoLostUserMessage`: a stop meant for no turn ended the next one.**
    A stop pressed during a subagent's run stayed asked; a message sent right
    after opened a turn the stop then ended, and the stop kept that message
    from being steered again. Now a send that opens a turn clears a
    stop asked with none open, and a stop withholds the wake only from the
    messages it is withdrawing (`Turn.stop_targets`).
30. **Fixed (found by the model): OpenCode `TurnProgress`, `AskResolution`: events queued before a read-back undid it.**
    The read-back after a gap reads OpenCode's state at once, so the events
    queued behind it are older than what it read. An older ask it found gone
    opened a card nothing closed; an older `started` re-marked a run it had
    found over. Now events queued before a read-back
    (`older`, counted from the receiver when the read-back starts) never open
    an ask nor start or end a run; deliveries and cancels match by id and stay
    idempotent. A read-back that finds a run going with no turn open marks it
    foreign, one that finds none settles a pending stop, and one that finds a
    message parked steers it again. (Finding 37 replaced `older`.)

Not in the models and found by the interrogate workstream (reproduced live):
a stopped Ship turn still sends its follow-up, on every provider. Fixed and
not in the models: a failed codex turn ended twice (`error` {willRetry:
false}, then a failed `turn/completed` 11 ms later, each a `TurnDone`); `error`
now posts only its text and `turn/completed` ends the turn once (a
`codex::protocol` test). Codex auto-declined an MCP tool's approval request
(`mcpServer/elicitation/request` with `_meta.codex_approval_kind`
`mcp_tool_call`) in `auto_decline`, so no card showed and the tool failed; it
is now a `PermissionAsk` named `mcp__<server>__<tool>`, answered `accept` or
`decline` (a `codex::driver` test). Other elicitations are still declined. An
OpenCode 2 ask is answered under the session that owns it, a subagent's under
the subagent's (`Ask.owner`); OpenCode answers 404 to a reply under another.

31. **Fixed (reproduced live): `SessionSync.FollowsTurn`, `NoPhantomDevice`: a restart's wake read as another client's.**
    A server restart ends every stream; on the reconnect a tab attaches only
    if one `list_active_sessions` finds its session live. The restart's wake
    (`wake_stopped`) waits for a client's environment overlay, which the
    desktop sends as it reconnects, so the wake's resume lands moments after
    the desktop's check: in the incident (dev profile, 2026-12-03 20:32 UTC)
    the desktop reattached at 20:32:05.184 and the wake started claude at
    .203. The tab stayed detached beside a running session, and `revised`
    counted the wake's unattributed turn as another device's: "1 new from
    another device", then the guard card ("This session moved on from another
    client") on the next send. Path (8 steps): a cut, the reconnect finds no
    harness, a resume, an unattributed `open` row, its revision, quiet.
    Fixed in GPUI: an unattributed revision is `own` (pulled when detached,
    as `route` applies it live when attached), and a working revision or a
    non-terminal lifecycle makes a detached tab check again and attach
    (`follow`). With either half undone the model fails the rule it covers.
    e2e: `gpui_session_restart`, which fails its last three guards without
    the fix.

36. **Fixed (reproduced by `opencode_resume`; the rest found by the model): OpenCode `ReplyBeforeEnd`, `NoDoubleSend`, `TurnProgress`: a read-back mixed two moments.**
    The read-back asked for the inbox, `/session/active` and the messages at
    once and took the answers for one moment. The model of that (`Reads =
    "together"`, gone since finding 37) broke three rules. A run that ended between the
    messages' answer and `active`'s ended its turn without its reply, which
    then arrived outside any turn. A message delivered between the messages'
    answer and the inbox's was in neither and was handed back as withdrawn
    while OpenCode answered it. A first turn can hit both with no lost event:
    `spawn_sse` connects on its own, so the first `server.connected` can
    arrive after the driver subscribed. Now each read follows the last one's
    answer, inbox, `active`, messages, asks (then `Reads =
    "ordered"`), and the messages are folded in oldest first, an
    `idle` ending its own turn. The model found four faults in the first
    version of that: a streamed end the read-back had already shown steered no
    parked message again (13 steps), closed a later run's ask (21 steps); a run
    read back with no turn open left its text in a turn nothing ended (37
    steps); and a refused ask's end, stored nowhere, ended the turn of a message
    the read-back had since found delivered (20 steps, with one subagent wake).
    OpenCode's ids sort by age whatever their prefix (`Identifier.ascending`),
    so an end closes only the asks made before it, and one made before an end
    the read-back showed never opens; an end whose `created` is before the
    stored message's ended another run (`predates`). (Finding 37 replaced all of
    these guesses.)

37. **Fixed (reproduced by `opencode_resume` and the model): OpenCode `ReplyBeforeEnd`, `TurnProgress`, `StopSettles`, `EndIsItsRuns`, `EndClosesSomething`, `AskVisible`: a read-back guessed which events it had already seen.**
    Findings 30 and 36 told an old event from a new one by queue length, ids and
    timestamps. That left a failed turn without its own error, an end with no
    turn before it, a stop that outlived its run and hit a later one (12 steps
    on the model at finding 36, with a gap, a wake and a stop), and an ask whose
    answer was lost hidden for good. Every stored event carries `durable.seq`,
    counted per session, and `GET /api/experimental/session/:id/log` read past
    its end answers the last one stored (2.4.0, 2.4.2 and 2.6.7). The read-back
    now reads it before and after its requests and tries again until it stood
    still, so what it read is one moment, and an event is old exactly when its
    number is not past the one read. The stored messages after the last run it
    knows ended stand for the events it missed, a run's `idle` for its end, with
    its own outcome and error. After ten tries the last read stands as of its
    first number, and later events repeat harmlessly
    (`OpenCodeTurns-moved`). A stop that found no run settles after a
    read-back, and a run's start no longer sends the stop again. The model found
    two more in the first version: an ask queued from a run the read-back found
    over left the session working (21 steps), and an end owed for a hand-back
    went out though OpenCode had read the message instead (26 steps).

39. **Fixed (reproduced by `opencode_resume`; the model assumed otherwise): OpenCode `NoLostUserMessage`, `NoLostAgentMessage`: a message sent during an ask stayed unread after a refusal.**
    Finding 21's wake steered a parked message again, and this model took from the
    API's description that a steer starts a run. It does not: OpenCode 2.6.7 answers a
    `PATCH /inbox/:id {delivery: steer}` of a message that already steers with 409 and
    changes nothing, so every message a refused ask, a failed run or a gap left parked
    waited for the next one you sent. The wake now changes the newest to `queue` and
    back to `steer`, which starts one run that reads all that waits, in order
    (measured offline on 2.4.2 and 2.6.7, 280 rounds). A wake is also sent for a message
    whose prompt is still unanswered, since a run may have left it parked before the answer
    came (`slow_answers`).
40. **Fixed (reproduced by `opencode_resume`; the last found by the model): OpenCode `TurnProgress`, `NoDoubleSend`, `InterruptHonored`: a `/command` near a gap lost its place.**
    OpenCode names a command's inbox item itself and says nothing of which command it is. A gap that
    took the item's `enqueued` left the driver with its own id only, so a read-back took
    the command for withdrawn, or its turn never ended. The driver now takes the oldest
    user item it does not know, of the event or of the read-back, for the command
    (`Core::adopt`). A stop could not withdraw a command with no known name either, and
    the next message's run read it: the stop now looks it up in the inbox first.
41. **Fixed (reproduced by `streaming_attach` and `gpui_session_restart`): `CutReply.SavedIsKept`, `StopLosesNothing`: a reply the server died in was lost.**
    The actor kept a reply's text only in memory until its end, so a killed server, and a stopped
    one, lost all of it, and the wake told claude to carry on as if you had read it.
    New text is now saved every 2 s (`partial_replies`) and at a stop, and the next start
    stores it as the reply. The wake of a turn that was cut quotes where the chat ends: a claude that
    outlived a killed server (measured on 2.1.358) finishes the reply and has all of it in its own history.
    No harness gives the cut reply back: claude replays none on a resume (measured), codex's driver takes
    only turn ids from its answer, antigravity's replay is dropped (`replaying`), and OpenCode stores it under the message it began, never
    behind the newest one the resumed driver takes as shown (`Core.settled`; measured offline on
    2.4.2 and 2.6.7, killed, ended, stopped and left to finish).

42. **Fixed (found by the model): OpenCode `NoLostAgentMessage`: a stop with no turn open handed a message back with no end after it.**
    A run fails while an agent's message waits, and a stop is pressed before the driver has woken
    that message. The turn is over, so the stop only withdraws the message and finds no run, and nothing
    sent the `TurnDone` the relay resends it at (finding 22): it waited for a later turn
    to end. `Core::stop_missed` now sends one if a message was handed back. It was hidden while
    the model let any steer start a run (finding 39).

43. **Fixed (reproduced by `opencode_resume`; the first path found by the model): OpenCode `NothingParked`: a wake that changed nothing left a message unread.**
    The wake picked the newest waiting message the driver knew by name. A `/command` that reached OpenCode
    while a read-back's requests straddled the end of a run was still unnamed, so nothing was woken, and
    the event that named it came behind an end already shown (22 states). A message sent now goes out again
    under a new id but keeps its place in the driver's list, so when the run it went to failed too, the wake
    picked the one behind it, which was being handed back (30 states). The wake now asks OpenCode's
    inbox, names any command in it, and takes the next message if one has left it. A withdrawal
    names commands from the stored messages too, and says so when it finds none, so the turn's end no
    longer waits on it. `NoLostUserMessage` hid both: the message still showed as waiting.
44. **Fixed (reproduced by `streaming_attach`): `CutReply.LetGoStays`: a rewind while the agent wrote brought part of the removed reply back.**
    A rewind cuts the log while the harness still runs. What it had sent, and what it sent until the kill, filled the
    text in flight again, and its exit stored that behind the rewind (finding 41's own doing). The actor now
    reads what was sent before it cuts, and drops the harness's words until that turn ends, the harness exits, or it starts another turn.
    The first version told that turn by an `Init` with nothing after it. That is right for claude, which opens every turn with one, its
    own turns too. The other drivers send one as they start, with no turn, so after a rewind of a codex just resumed the next turn it
    started itself lost its words (`LaterTurnsStay`). codex's `turn/started` shows nothing, so its driver is asked
    (`has_silent_turn`), and a harness that refused the rewind is killed next, so all it still says goes. A second rewind in one
    turn cleared the mark, and that turn's words came back.
45. **Fixed (reproduced by `opencode_resume` and the model): OpenCode `WakeLeavesTaken`: a wake ran a message you were taking back.**
    A run that failed as you took a waiting message back was followed by a wake, whose run reads all that waits,
    so the take-back lost a race it had won. A `/command` with no name yet lost it every time: the wake looks
    its name up and its withdrawal queued behind that wake. The wake now holds until no take-back is going, and goes out then,
    so a message OpenCode would not give back is read (`NothingParked`). It goes out with a run open too: after a gap, a late
    event of a run that has ended reads as one going, and its end wakes nothing.

When one of these is fixed in the code, change the model to match, run
`check.sh`, and change that rule's line in `expected.txt` to `PASS`.

32. **Fixed (found by the model): `LeadNotices.NoDoubleDelivery`, `NothingStranded`:**
    two paths in the first version that moved held reports to a successor
    before it launched. The old Lead, still up during the launch, read one and
    its echo released `(old, nonce)`, so the successor was given it again (8
    steps): a row with no sender is now released by its nonce wherever it is
    held. A report recorded while a switch was launching came back to the old
    Lead with the failed switch, with nothing to send it (5 steps):
    the way back now starts a delivery (`deliver_held_notices`, leads.rs:576).

33. **Fixed (found by the model): `CodexTurns-compact.InterruptHonored`, `-agentcompact`: a stop before codex begins a `/compact` is dropped.**
    #394 (9af81487) sends a composer's or agent's `/compact` as
    `thread/compact/start` through `command_turn` (codex/driver.rs:454), which
    puts its rpc id in `pending_turn_starts` as `turn/start` does. codex
    answers it with an empty result (`ThreadCompactStartResponse` is `{}` in
    0.174's generated protocol), so `turn_start_answered`
    (codex/protocol.rs:215) sets no `requested_turn`, and with no other start
    and no turn it clears `deferred_interrupt`. Shortest path (4 steps): you
    send `/compact` while idle (echo, `thread/compact/start`); you press Stop
    before the answer, and `interrupt` (codex/driver.rs:639), finding
    `pending_turn_starts` not empty, reserves `deferred_interrupt`; codex
    accepts the compaction and answers `{}`; the reader reads the answer and
    drops the stop. A Stop pressed after the answer and before `turn/started`
    finds neither id nor start and returns Ok, sending nothing. Either way the
    compaction runs to its end and the session shows working until then. An
    agent's `/compact` (`message_agent`) loses a stop the same way, in 6 steps.
    A scratch `codex app-server` run (0.174, 2026-12-11) showed the protocol:
    the answer is `{}`, then `turn/started` names the compaction's turn, and
    `turn/interrupt` on that id ends it `interrupted`. Fixed: an accepted start
    that names no turn sets `unnamed_turn_started`,
    which `turn/started` and `turn/completed` clear; `interrupt` and
    `turn_start_answered` count it as a start (`turn_starting`), so the stop
    waits and goes out on the compaction's `turn/started`. A refused start
    still drops it. The model covers both stops and the refusal; no automated
    test drives them in codex/driver.rs.

34. **Fixed (reproduced live): `StartCrashes.StormBounded`: a harness that exits at start relaunched in a storm.**
    `StartCrashes-main` (not `guarded`) breaks it in 8 steps: the
    queue resumes, the harness exits before `Init`, and so on, past the limit.
    Each exit handed the queued message back, the idle view flushed it, the
    resume relaunched the harness, and nothing remembered the crashes. A
    live check saw 165 launches in two bursts from one queued send to a
    `claude` that exits 1. `launch_driver` now waits out the crashes before
    `Init` the relay counts and refuses at three; a person's Retry or send
    goes through `RestartSession`, which forgets them. The expected FAIL in
    `expected.txt` is that config.

35. **Fixed (reproduced by `failed_start` on Linux): `FailedStart.RetrySendsPrompt`, `FailureShown`: a start stopped between its prompt and its failed exit was lost.**
    `FailedStart-main` (`Design::StartupSkipsAnyLoggedStart`) breaks `FailureShown` in 5
    steps and `RetrySendsPrompt` in 6: the app leaves before the launch, the
    actor stores the prompt, the server stops, and `fail_unlaunched_sessions`
    skipped the row because it had an event. It settled to idle, and Retry
    started the harness without the prompt, since `owes_first_turn` wants a
    failed exit. Startup now also takes a `Starting` row whose only event is
    its prompt and adds the exit, and `append_failed_start` writes in one
    transaction, so a stop during startup leaves the row for the next one.
    claude stopped after it was given the prompt and before its `Init` was
    stored leaves the same row, and is failed the same way. If it died with the
    server, a Retry starts it with the prompt. If the server crashed, claude
    lives on until the next server reaps it and writes its conversation, and a
    Retry is refused ("Session ID ... is already in use", 2.1.358): not fixed,
    and so on main, since both launch under the row's id. codex and OpenCode emit `Init` before they take a
    prompt. A goal's or an agent's start in that state keeps its row and is
    settled as before; only one with no events is discarded. A mode switch
    before `Init` (`RestartSession`) is outside this model.

38. **Fixed (reproduced by `agent_person_stop` and the model): `HeldReads.ReadOrTold`, `NotRefused`, `StoppingWritesNothing`: a message or a report was shown in the chat and never read.**
    Three causes. An idle claude's message is echoed as it is written, and the
    relay forgot the held copy on that echo, though claude reads its stdin up to
    seconds later when it is still booting: a relaunch, a restart or a server
    stop in between lost it (`HeldReads-echo`). The driver now
    remembers what it echoed unread (`Inbox.shown_unread`) and tells the relay once
    claude's `started` frame names it, or, from a claude without those frames,
    once its next output shows it. A report raised as the server stops was
    written to an idle spawner, or relaunched an exited one, just before every
    harness is killed (`-lasttry`), and the next server dropped what a session that is no
    Lead still held (`-sweep`). `land_stops` now says the server is
    stopping before it lets the last turns end, a report is then only held, and the
    sweep resumes whoever still holds something. And a child between its stdout's
    end and the registry letting it go refused a send with `session_not_found`
    (`-refuse`): the sender now waits for that harness to go or be replaced
    (`past_exit`), resumes the session and sends again. A child's report waits
    without its Lead's lock, so a person can restart the Lead meanwhile, and stops
    waiting once the server is stopping, which holds it instead (`-wait`). The sweep
    leaves a goal's session to the goal, whose launch gives it what is held with its
    spend cap on, and a session whose turn was stopped down when only a report
    waits (`-stopped`). Two guards came with it: a resent message the log already shows is
    reserved as a replay, so it is stored once (`-store`), and a Stop counts the
    message on show as read, so a stopped message is not given again (`-cut`).
    e2e: `agent_person_stop`. Left: a server killed between claude's frame, or a Stop,
    and the row's delete gives the message again (`-latestop`). Since 47 a Stop deletes the
    row before claude hears of it, so by reading only the first half is left; the model still has both.

46. **Fixed (reproduced by `crash_keeps_messages`, `gpui_mid_turn` and the models): a chat did not survive a crash, a restart or a reconnect.**
    Five causes. The desktop let go of a message on its echo, which claude's driver writes
    before claude has read it, and the server kept a row only for an agent's message
    (`KeptSends-row`): it now keeps one for a person's too, until claude reads it. A
    message sent mid-turn whose reply was lost waited forever or passed another
    (`-ask`, `-gate`), and a desktop that was away sent again what a rewind had removed
    (`-removed`): the send is asked about again under its own id, later ones wait for
    its answer, and `Rewound` names what it removed. A message a leftover claude read before the chat
    showed it is now stored at the next start (`-unshown`): claude 2.1.358 answers a uuid it has
    with `completed` and no `started` or result, which the driver takes for a decline. The model then found three more on
    that path, none seen live: asking while the first reply is still to come (`-early`),
    a refused message passed by the one after it (`-ahead`), and a declined id taken in again (`-spent`). A Retry reused an
    id claude had written a conversation under (`FailedStart-resume`). A restart read
    only a person's message as the end of a stop (`StopMark-agent`). And a Restart
    launched after its wait, whether or not the old harness had ended, whose exit then
    dropped the new one's registry entry (`OldHarness-own`).

47. **Fixed (a review of 46 by reading; reproduced by `crash_keeps_messages`): five holes the model had missed.**
    Each was a step the model took for granted. It never forgot an id, while the actor kept 32: the
    33rd waiting message was given twice when the desktop came back, so the server now also looks for
    its row (`-held`). Reading a message and storing it were one step, so a crash between them lost it
    from the chat (`-unstored`). A Stop cleared its rows at once, while the code left them until claude
    answered, and a crash brought the stopped message back (`-late`). A relaunch counted as cutting
    claude's conversation; `--resume` brings the cut turns back, so a rewind with a message
    waiting left claude knowing them (`-cutonly`). And no pid was ever reused (`OldHarness-who`).
    The model then found one more in the fix: a second rewind cut the decline of a message
    the first had handed back, and its old id was taken in again (`-forgets`), so `Rewound` carries
    those too. Claude 2.1.358 refuses `rewind_conversation` while a message is queued, so what waits is taken
    back first.

48. **Fixed (a second review of 46 by reading; reproduced by `gpui_mid_turn` and `crash_keeps_messages`): two writes that only make sense together, and results only the reply carried.**
    The model let the desktop hear what a rewind took back, made the cut and its boundary one step, and
    had no force stop. So it missed a rewound message sent on its own when the link dropped before the reply
    (`-reply`), and the same for a Stop's withdrawal (`-unlogged`): `Rewound.taken_back` and a `withdrawn`
    `CommandLifecycle` now say so in the log, and the desktop that wrote the message puts it in its composer
    once. It missed a crash between a second rewind's cut and its boundary, which lost the ids the first had
    declined (`-twostep`), and one between a force stop's mark and the end of its rows, which gave a stopped
    message back (`-mark`). Each pair is one transaction now, as is a refused relaunch's undo.
    A message taken back counts as `away` now, so `-early`, `-held` and `-newid` no longer break `ReadIsShown`;
    `ReadOnce` still catches each.

49. **Fixed (reproduced by `rewind_reaches_agent`): `RewindOwed.AgentForgets`, `AgentKeeps`: a rewind the harness did not take in place never reached it.**
    The log was cut and the same conversation resumed, so the agent still knew the removed turns:
    with no process running, back to claude's first message, on OpenCode, antigravity and older codex threads,
    and after a crash behind claude's own rewind, which it keeps in memory alone (`-main`). Refused halfway
    with a message waiting, claude had lost turns the chat kept (`-half`), and a crash between codex's cut and
    the log's did the same (`-gap`). The model found two more in the fix: a second rewind before any launch
    needs every length the harness can have (`-again`, `-first`), and a launch that fails after OpenCode reverted
    must not put the log back (`-revert`). A review found two more, which the model could not see while a
    launch, its id and its debt were one step: the next start took a steer's late echo for an older server's new
    turn and dropped the stored rewind (`-echo`), and a Restart waiting behind the fork's launch went back
    to the old thread (`-early`). A second review found one more: after a cut the log refused, the chat went on
    with the rewind still stored, and the next start cut the new messages too (`-uncut`).

50. **By design, open to a decision: `SessionTurns-thirdlaunch.NoLostAgentMessage`, `AgyTurns-nosender.NoLostAgentMessage`: a message with no sender to tell is lost at the third launch.**
    `held::resend` (held.rs) sends each held message again once, not once per launch:
    `relaunch_held` (store/sessions.rs:1986) deletes a row already marked `resent`. `report` (held.rs) then
    tells the sender, but a follow-up, a letter or a notice has none, and only a log line says that
    it was dropped. Path (12 steps, claude): the message is sent and shows in the chat; claude exits
    before it reads it; you resume, and it is sent again; claude exits again before it reads it;
    you resume. The chat shows a message that the agent never read. The same code serves every
    harness. Model only.

51. **Fixed (reproduced by `restart_crosses_a_relaunch`): `PtyResume.NothingHangs`: a launch and a resume waited for each other's lock.**
    A desktop that relaunched a terminal agent's conversation took the workstream's lock
    (`launch_agent`), then the terminal's (`supersede`). `resume_pty` and `restart_pty_agent` took the terminal's,
    then the workstream's. When they crossed, both hung until the server restarted, and so did everything else that
    needed that workstream, its archive included. Now the terminal's comes first everywhere:
    `hold_for_launch` (terminals.rs) finds the conversation's row, takes its terminal's lock, then the workstream's,
    and reads the row again. If another terminal holds the conversation by then, it lets both go and starts over.
    `PtyResume-crossed` keeps the old order.

52. **Fixed (reproduced by `restart_after_a_failed_archive`): `PtyResume-rolledback.NoDoubleResume`, `NoResumeOfIdle`, `ExitedStaysDown`: a resume went by a row that was gone.**
    `resume_pty` read the agent's row before it waited for the workstream's lock, and never again. An archive that
    held that lock could drop the row and then fail and roll back. A desktop started a new agent on the
    conversation, and the resume started a second one beside it, or nudged or brought back an agent that was idle or
    had exited. Now `relaunch` (agent_control/resume.rs) takes the workstream's lock itself, reads the row
    again under both and refuses when it is gone. `PtyResume-crossed` keeps the old read.

53. **Fixed: `AgyTurns-earlypublish.StoppedStaysStopped`: a relaunch could forget a Stop stored ahead of `Relaunched`.**
    Before antigravity could run a Lead, `keep_for_relaunch` (the only send that skips the op lock) never reached an
    antigravity session, so `Relaunched` settling inside `stay_stopped` (`settle_arrivals`) kept sends and Stops from
    landing ahead of it. Now that antigravity can run a Lead, `keep_for_relaunch` does reach antigravity: under the
    old `launch_driver` order (`session_registry.insert` before `Relaunched` settled), a lockless Lead notice and a
    Stop could land ahead of `Relaunched` in the log, and `Ledger::after` (antigravity/stop_note.rs) then settled
    that Stop's mark (`all_logged`), dropping the owed note across the next relaunch. `launch_driver`
    (runtime/sessions/service.rs) now sends `Relaunched` and settles it in `stay_stopped` / `settle_arrivals` before
    `session_registry.insert` publishes the driver. `AgyTurns-late` models the fixed order (settling `Relaunched` in
    `stop_log` before `live = true`) and passes; `AgyTurns-earlypublish` (`publish_before_relaunch_settles`) plants
    the old registration order by queuing `Event::Relaunched` on `bus` and fails `StoppedStaysStopped`.

54. **Fixed (found by the model, reproduced by `gpui_mid_turn`): `KeptSends-unflushed.GoesOn`: a message declined before its send is answered waited for no reason.**
    The server answers each request in a task of its own (hyprlayer-server/src/lib.rs) and streams events
    from another (streams.rs), so an event can reach the desktop before the reply to a send. The desktop
    keeps what the event says about that message until the reply (`defer_hand_back`). The turn
    ended and the message was declined; the flush that followed found it still unanswered and sent nothing
    (`awaits_answer`). The reply then put it back in the queue (`reask`, store/delivery.rs) and flushed
    nothing. The message sat in the queue of an idle chat until another event, a reconnect or a new send.
    Now `reask` flushes once it has settled the message, back in the queue or in the composer, unless the
    chat crashed or was ended.

55. **Fixed (found by the model, reproduced by `gpui_mid_turn`): `KeptSends-passed.InTypedOrder`: a later message went ahead of one handed back before its reply.**
    The same early event, from a rewind on another device while the turn runs on, or from codex, which declines
    `/init`, `/compact` and `/review` during a turn. `hand_back` returned nothing yet, so `Hold::HandedBack` was
    not set, and the next message went into the turn. Now nothing is sent while a handed-back message waits for its
    reply (`awaits_hand_back`, read from `send_receipts`), by a send now either, and `hand_back` itself sets the
    hold, whenever the message comes back. Codex's commands also crossed with no race: sent on together after an
    approval, `/init` was declined and the note behind it joined the turn. The desktop now keeps such a command,
    and all behind it, until the turn ends (`opens_its_own_turn`), unless you send it now. No model has that part.

56. **Fixed (found in review and by the model): `ParkedSends-place.InTypedOrder`: messages parked for a read came back in the wrong order.**
    `resolve` put each one in front of the first waiting chip. While a handed-back message A waited for its reply
    the parked ones were not sent, so C went in front of B. The model found more: with A already back, B and C were sent
    ahead of it; as a read ended with the turn over, the flush sent a message typed for the turn's end ahead of a parked
    one; and one typed in an idle chat went behind a later one. Each message now carries when it was typed
    (`QueuedMessage.typed`), `put_back` goes by it, and none leaves while an older one waits or is parked
    (`waits_before`). `resolve` takes the oldest first and leaves the rest in sight. One that is held keeps the choice to
    cut the turn or to go into it (`timing`).

## The GPUI client's desktop side

The GPUI client implements the models' desktop steps in
`crates/hyprlayer-desktop/src/features/session/` (pure steps in `store/` and
`sync.rs` that return effects, run by `model/`) over `hyprlayer-client`'s
`session/` reducer. `store.rs`, `model.rs` and
`composer.rs` became the `store/`, `model/` and `composer/` directories in
#349 (c50c3fd48), a move with no change to a modelled step. Key details walked
against the models at that commit:

- A send while a resume is in flight waits for the stream to attach
  (`Link::Resuming`, `deliver_message`). The models' `ClientResume` is one
  step, so no modelled step moves.
- Stop returns the composer's own queued messages at once and the withdrawn
  ones once `cancel_queued_message` answers (`stop_session`, `withdrawn`); a
  failed withdraw still interrupts. The models leave the withdraw out.
- A flushed message whose send fails, other than as stale, goes back to the
  composer (`send_failed`). `ClientSend`'s `"err"` counts it kept either way
  (reported failed, or returned).
- An attach's replayed frames land before its sends: on `Msg::Attached` (model/frames.rs:271) `received`
  (model/effects.rs:516) takes the frames already on the stream, and `attached`
  (store/restore.rs:285) dispatches them
  after `show_open_turn`, as `Reopen` has it, and before `settle_folded`, the
  flush and the deferred sends (`resolve`). A replayed `Exited` from a process
  that died between a resume's catch-up read and its attach now ends the
  stream first, so a deferred send resumes again instead of reaching the
  relaunched driver and being handed back and sent twice (`NoDoubleSend`).
  A replayed frame not yet received when the attach is handled
  lands after the sends: the server answers the resume before it replays, and
  marks no end to the replay. The models' `ClientResume` and `Reopen` are one
  step each, so that window is outside them.
- A closed tab ends its session: `SessionTabs::close`
  (tab.rs:117) kills it through the server (`Shared::end`, 219), and `tab.archive`
  also archives it, retrying while the server reports it busy. An agent-spawned
  session detaches, as does one the tab adopted (`TabSpec.adopted`: running before
  this client opened it; `tab.archive` still ends it), and so does one whose origin
  nothing names: a tab the shell never built, with no listed row and no persisted
  `TabSpec.origin`, since ending another desktop's session is the worse miss.
  A detach also asks the server to withdraw the session's relayed asks
  (`Shared::withdraw_relays`, tab.rs:238, #377), which no model covers. The
  model saves its entry's queued, deferred and unechoed
  sends (`unsent`, store/mod.rs:309)
  to `native-unsent.json` (`Kept`, kept.rs) after every step and the open read
  (`SessionModel::keep_unsent`, model/actions.rs:575), dropping them once both lists are empty, and
  `Desktop`'s quit handler flushes a pending write. A close of either kind
  leaves that copy. The session's next tab (`SessionTab::open`, tab.rs:1337,
  after a close, a relaunch or a failed open) hands the saved sends to `restore`
  (store/restore.rs:133) in `Meta.unsent`, whose `settle_folded` settles each against
  the folded log. That is `ClientRestart`, which `NoLostUserMessage` covers. A
  tab switch keeps the model, so nothing is restored; the `gpui_session` E2E
  switches tabs with one queued, and `gpui_session_followups` quits with one
  queued behind a held turn and sees it sent once after the relaunch.
- What goes back to the composer (`Effect::Returned`) is put ahead of the
  draft (`take_returned`, composer/input.rs), so a returned message is kept. It leaves the saved
  queue for `Unsent.returned`, which is never sent, and leaves that once the draft is on disk. A crash in
  between is settled at the next open: what the draft already holds is not added again.
- A reopen refolds the whole log and attaches at its end, so nothing held
  survives it; that is a superset of `Reopen`'s replay and `SessionSync`'s rules
  keep. A dropped stream (`stream_lost`, then `resync` on reconnect) keeps the
  entry and reads past its cursor, as `Reopen` does.
- Rewind ("Rewind to here": `SessionModel::rewind`, then store/controls.rs's
  `rewind` and `rewound`) is outside every model (`RewindOwed` has the server's side). It
  detaches the old stream and holds the link `Resuming` until `RewindSession`
  answers, so a send meanwhile waits as it does on a resume. It then cuts the
  view before the rewound message and gives what waited back to the composer; when the reply is
  lost, the next read does that (`settle_lost_rewind`, `SessionEntry.rewinding`). It dispatches the new stream's frames, whose `Rewound` boundary routes
  to a reset and a whole reload, and resolves the waiting sends. A failure is
  a failed restart (`attach_failed`, attempt 0). Rewinding to the first message
  ends the session and unbinds the tab (`SessionTab::reset`). So does Clear. For a Lead both first ask the
  server to `clear_lead`, a `StopKind::Forced` stop that also takes its seat (`verify-lead-handoff`).
  The Lead's chat in the board's panel then waits, 5 s at most, until that chat has ended and nothing it sent is still undecided (`store::settled`),
  puts what the chat never read ahead of the draft (`SessionTab::take_unsent`), and only then unbinds. A Send meanwhile
  waits in the composer. The session is over by then, so nothing goes back into it.

## Does a change touch the verified code?

Run this from the repo root (the sync commit):

```sh
cargo xtask verify diff native-chat 6a4d09c34ffb5173294a34c6acb40f27ae031641
```

Anything listed means: read the diff against the tables below. A change to
event content, prompts, titles, attribution, partial-text coalescing on the wire,
elicitations (declined in `read_and_wait`), the order of queued questions, the
`rev`/reservation arithmetic, codex's tool-call translation, OpenCode's part
handling (opencode/translate.rs), catalog or skill routing does not move the models, nor
does a sent message's attachments (#535: `SentDocs` in sent_docs.rs, recorded before
`send_user_turn` and taken by the actor as it stamps the echo, and the
`held_messages.attachments` column a resend reads back: neither decides whether, when
or how often a message is sent, echoed, released, resent or reported; `plain_docs`
refuses a control character in a path before the op lock, as any refused send). A
change to when an echo is emitted or held, when a message counts as read, what `write_line` returns, what
`read_and_wait` emits for a line, when the relay ends or the registry drops a
driver, what opens or closes `in_turn`, which events hand chips back, how an
ask is opened, closed or reloaded, what `check` or `wake_one` read, how a lag
re-attaches, or how the desktop skips, holds or merges seqs does move them;
so does, for codex, when a turn id is set or cleared, what declines a steer,
or what settles an approval, for OpenCode, which event ends a turn,
when an echo is held or a message steered again or withdrawn, what closes an
ask, or what reports the server's death, and, for antigravity, when a prompt
slot is echoed, promoted, requeued behind an ask or failed, what withdraws
open asks or settles `held_back`, when a stop ends a turn, or what owes, sends,
settles or reads back the stop note. For `CutReply`: when a reply's text is saved, what
drops it, what a rewind does with a harness that runs (`has_silent_turn`), or what a start does with it. For `RewindOwed`: what
`rewind_to_ordinal` answers, what the cut stores, how a launch finds and makes the cut it owes, or when a failed one puts the log back. For `StopMark`: what registers claude's prompt hook,
sets or clears `Stop.stands`, or counts as a new instruction.

`stop_mark.rs`:

| Model action | Code |
|---|---|
| `Stop` | `ClaudeDriver::interrupt` → `hook_prompts` (`Stop::hook`, once per process), then the interrupt line |
| `DriverReads` | `read_and_wait`: a `Result` that ends interrupted → `Stop::turn_ended`; a `PromptHook` → `Stop::reminder` (`Stop::instructs` takes hyprlayer's own notices out of the prompt), then its answer. `FromClaude::CommandStarted` changes the mark only in `StopMark-command` |
| `Send` | a message, a notice or a command written to claude's stdin |
| `ClaudeReads`, `TakeIn`, `BackgroundEnds`, `BeginBackground`, `RunCommand`, `EndTurn` | claude's own: measured on 2.1.358 |
| `Restart` | `SessionService::stay_stopped` (wake.rs `stop_stands` over the stored log, which counts instructions with slash.rs `instructs`) → `ClaudeDriver::stay_stopped`, then `wake_one` |

`kept_sends.rs`:

| Model action | Code |
|---|---|
| `Send` | `hand_over` → `send_into_turn` in a turn, else `flush_queued_message` → `deliver_message`, which waits while `awaits_answer`. All wait while `awaits_hand_back`; store/delivery.rs. Each mints an id (`Id.attempt`) |
| `Serve` | `SessionService::send`: `took_in` or `held::is_known` (`Db::knows_message`: held, shown or declined) ignores one it has, `reserve_turn` refuses a stale `base_rev`, `held::hold` writes the row before the driver has the message |
| `LosesTrack` | `took_in` forgets: the actor retired, or an older server's cap on lapsed reservations |
| `ClaudeReads` | claude's `started` frame → `Inbox::frame` → `spawn_relay`. The wire uuid is the message's id (`Inbox::wire_id`) |
| `Stores` | the actor's `handle_event` stores the echo, then `held::read` (behind `settle_arrivals`) finds it in the log and releases the row. Where the echo is itself the read (`echo_is_read`), both are one transaction (`SessionRowMutation.reads`), but for a message between Leads that is still `sending`: its row goes in `held::read`, with the note that it was read (`Db::mark_held_read`, verify-lead-threads) |
| `TurnEnds` | the turn's result; a decline is a `cancelled` `CommandLifecycle`, which releases the reservation and the row |
| `DeskReads` | `dispatch`, `hand_back`, `send_failed`, and `reask` on a reply that `send_receipts` says to look at again, which then flushes |
| `Reload`, `Reconnects` | `settle_folded` (`settle_taken_back`, `settle_delivered`, `drop_removed`, `HandBack::Logged`), `confirm`, then `settle_unconfirmed`, from `attached` and `pull_finished` |
| `EventPassesReply` | an event about a message arrives before the reply to its send: `defer_hand_back` keeps it in `send_receipts` |
| `Type` | you type a message |
| `LinkDrops` | a disconnect, or a quit, after which `kept.rs` gives the chips back with their ids |
| `ServerStops`, `LeftoverReads`, `ServerStarts` | a kill or a clean stop; claude reading on; `reap_orphans`, then `held::settle_read`: a held message claude's own conversation has (for another harness, one the log shows) goes into the log if it was not shown, and its row goes |
| `Wake` (`launch`) | `launch_driver` → `held::resend`: drops a person's row the log does not show (the desktop still has the message), and gives the rest again |
| `Rewind` | `SessionService::rewind`: `waiting`, `cancel_queued_message` for each, then `ActorState::rewind` asks the driver. Refused with something waiting: `RewindRefused`, nothing cut. Refused with nothing waiting, or halfway: the log is cut and the harness relaunched without the removed turns (`RewindOwed`). `rewind_session_events` cuts, stores `Rewound` (`removed`, `declined`, `taken_back`) and deletes the rows in one transaction; the declines after it are for older apps |
| `RewindTorn` | only in `-twostep`: the cut and the boundary were two commits |
| `Stop` | `stop_session` and `ClaudeDriver::interrupt`. `cancel_queued_message` logs `withdrawn`, whose transaction deletes the row. `record_stop` deletes the cut rows (`unread_on_show`) with the stop marks, before the harness hears of it. `StopKind::Forced` is `kill_session`: `set_session_person_stopped` sets the mark and deletes the rows in one transaction, and `relaunch_held` drops what a session still marked had on show (a replaced Lead keeps its rows until then, since a switch can be taken back). `StopKind::LinkLost` drops the link before the desktop hears of the withdrawal |
| `Releases` | only in `-late` and `-mark`: the rows went when claude's own answer to the Stop came back, or when the killed harness's exit was handled |

`parked_sends.rs`:

| Model action | Code |
|---|---|
| `Type` | `send_message`: into the queue and `hand_over`, or parked as `Later::Deliver` while `can_send` is false, or `deliver_message` |
| `PullStarts`, `PullEnds` | `pull_now`, or a revision from another device; `pull_finished` (`flush_unless_ended`, then `resolve`), or `pull_failed`, which only resolves |
| `Replies` | the reply to a send: `reask` when `send_receipts` says so |
| `Declines` | a `cancelled` `CommandLifecycle` → `hand_back`, kept for the reply by `defer_hand_back` |
| `Reads` | the echo → `settle_delivered`, then `dispatch`'s `hand_over` |
| `TurnEnds`, `TurnStarts` | `TurnDone` → `flush_queued_message`; a turn the desktop did not open |

`lead_notices.rs`:

| Model action | Code |
|---|---|
| `Keep` | `keep_notice` → `keep_for_relaunch`: the row is written, then `recover_late_hold` runs. A waiter waits out a switch |
| `RecoverLate`, `RecoverLateSends` | `recover_late_hold`: a claimed send to the Lead's live harness, which takes the text, or refuses it and a retry is scheduled |
| `Relaunch` | `launch_driver` with resume: the harness is registered, then `held::resend` runs |
| `Resend` | `relaunch_held` marks every row resent and drops those already marked; each of the rest is claimed and sent, and one this harness already has is unmarked |
| `DeliverSends`, `DeliverRevives`, `DeliverEnds` | `deliver_notices`: one try, on a live idle harness, for one notice it has not been given; an exited Lead is relaunched (`revive`); a try that finds its Lead replaced, or nothing left, ends the task |
| `DeliverCannotRevive` | `Waiter::send_notices`: `revive` fails, and the try is spent |
| `TakeIn` | the harness reads a notice and the relay releases the row, by its nonce, wherever it moved meanwhile |
| `Die` | the harness exits: the registry drops it, with its claims and what it had not read |
| `Restart` | everything in memory goes; `sweep_after_restart` resumes the Lead, or keeps its rows |
| `SwitchStart` | `hand_over_lead`, before the successor launches: the rows move to it |
| `SwitchUp` | the successor is up (a fresh launch resends nothing), the old Lead is stopped, and `deliver_held_notices` starts the successor's task |
| `SwitchFail` | the launch failed: `retire` takes the handoff back, rows included, and starts the old Lead's task |
| `ReloadKill` | `live_on_current_settings`, inside a send under the Lead lock and the op lock: a Lead whose rules changed, or that a person asked to restart, is killed once idle (nothing given is still unread, its resend done) by `kill_for_relaunch` |
| `ReloadUp`, `ReloadFails` | `relaunch_in_place` → `launch_if_exited_held`: the harness is registered and `held::resend` is due, or the launch fails |
| `Resolve` | the child is no longer asking, or its session prompt closed. A new prompt id while it still asks is no `Resolve`: the notice stays live until the child stops asking |
| `DropStale` | `send_notices` / `send_again`: a held notice whose child no longer asks (`is_stale_notice`) is released before any claim, whether or not a harness holds it. The model allows it at any time, which is more than the code does |

`old_harness.rs`:

| Model action | Code |
|---|---|
| `Restart` | `RestartSession` under the op lock → `kill_for_relaunch` → `end_harness` |
| `Kill` | `kill_as` → `SessionRegistry::mark_stopping`, which bumps `stop_seq`, marks the entry `Stopping`, and signals the process without waiting |
| `Resume` | `ResumeSession` / `launch_if_exited_held` → `begin_resume` (snapshots `stop_seq`), `wait_for_stopping_exit`, and `launch_checked` (`insert_if_unstopped`) |
| `Gone`, `GivesUp` | `await_exit` / `wait_for_stopping_exit` true, or false after both waits: `HarnessStillRunning`, and nothing starts |
| `Launch` | `launch_driver`, which registers its driver |
| `Force` | `end_harness`, `CodexRemote::stop` and `kill_now`, `reap_orphans`: `force_kill_group` compares the pid's start time (`Identity`) right before the kill; `reap_orphans` the command line too |
| `PidReused` | the system gives a dead process's pid to another. On Windows a harness is ended through its job's handle, so no pid is involved |
| `Dies` | the old process ends, by itself or as it was told |
| `RelayEnds` | `spawn_relay`'s end → `SessionRegistry::remove`, only of its own driver (`Weak::ptr_eq`) |

`held_reads.rs`:

| Model action | Code |
|---|---|
| `Send`, `Revive` | `message_agent` (`send_message` → `send_past_exit`) and `Waiter::run` → `deliver`: `SessionService::send`, and on `session_not_found` `past_exit` (`await_exit` on the driver that refused, or the server stopping), `revive` (`admit_revive`, then `revive_session`, which refuses a session a person stopped) and another send. The `Waiter` drops the Lead's lock for that wait and looks at the seat again after it; refused again by the same driver, whose process hangs, it stops trying (`give_up` → `keep_or_drop`). That is `Status::GoneTwice`, a report dropped; a Lead's is kept, which is `LeadNotices`. `send` in `SessionTurns` has the send itself |
| `launch` (in `Revive`, `PersonResumes`, `Relaunched`, `Sweep`) | `launch_driver`, then `held::resend` → `send_again`: `is_shown` reserves a message the log holds as a replay. `Inbox` writes a booting claude only the first; the rest follow it |
| `LastTry` | `Waiter::run`'s `server_stopping` arm → `last_try` → `held::keep_across_restart`; a `Waiter` in `past_exit` comes back to that arm, and one already past it is refused by `revive` and held by `keep_notice`, which sends nothing while the server stops |
| `RefusedAsItStops` | the same refusal, returned to `message_agent` |
| `ClaudeReads` | claude's `started` frame → `Inbox::frame`; `Inbox::read_by` for a claude without frames → `read_message` |
| `Relay` | `spawn_relay` → `read_id` → `held::read`; an echo → `handle_event`, which stores no replay; `Exited` → `registry.remove`, `held::report_undelivered` |
| `Stop` | `ClaudeDriver::interrupt`: the interrupt line and `Inbox::read_by_stop` under one `Inbox` lock, so no send lands between them |
| `Exit` | the harness exits by itself |
| `Relaunch`, `Relaunched` | a relaunch with new settings: the old harness is detached (`kill_for_relaunch`), then a new one starts |
| `PersonKills`, `PersonResumes` | `kill_marking` (`person_stopped_at`) and `ResumeSession` |
| `ServerStops`, `ServerRestarts` | `HyprlayerRuntime::shutdown` → `land_stops`: `ChildNotices::server_stops`, `stops_landed`, `hand_on_all`; then every session is killed |
| `Sweep` | `held::sweep_after_restart`: `waiting`, `stays_stopped` (the model's `stop_stands`) → `revive_for_held`, else `report_undelivered`, which keeps a report; it skips a goal's session (`is_a_goals`, `GoalSessionLeftToGoal` in verify-goal-runners) |

`session_turns.rs`:

| Model action | Code (line numbers are older than the sync commit: go by the names) |
|---|---|
| `echo_or_hold`, `send` | `ClaudeDriver::send_user_turn`, driver.rs:389 (refuses with `session_not_found` once `Inbox.ended`, 408; `Inbox::idle`, 97; while `lifecycle` is `None`, claude still boots and a mid-turn message is neither written nor echoed: `Waiting.unwritten`; after an `init` with no frame of ours before it, `Some(false)`, both happen at once; echo before `write_line`; `take` on Err); `SessionService::send` releases the reservation on that refusal |
| `write` | `write_line` → `stdin_tx`, and `write_loop`, driver.rs:749 (breaks on the first failed write) |
| `ClientSend` | `store/delivery.rs`: `send_message`, 207, `deliver_message`, 241 (direct: optimistic row and `unechoed` until its echo; `session_not_found` back to `queued` in `send_failed`, 375), `hand_over` → `send_into_turn` (Enter mid-turn: chip with a `client_message_id`, not while an ask is open); `handed_back_by`, 16, `hand_back`, 29, and `take_unechoed`, 77 (a live `relaunched` hands back steered chips only); `settle_folded`, 154; `flush_queued_message`, 470; server side `SessionService::send`, service.rs:413. A Lead's send to a server with `lead_chat_handoff` records a receipt (`send_receipts`), and `defer_hand_back`, 64, keeps that message out of a hand-back until its reply says whether a successor took it (`SessionModel::sent`, model/actions.rs:426): no successor hands it back then; `handed_over` lets the next send skip the resume. Lead-only, outside the models |
| `ClientNow` | `store/delivery.rs`'s `deliver_waiting` → `send_waiting_now` → `send_into_turn` with `now` → the `send_message_now` RPC → `ClaudeDriver::send_now` → `Inbox.armed`. A send now that opens its own turn is a plain send |
| `ClientNowWaiting` | the same `send_waiting_now` with nothing left on the desktop: `Effect::SendWaitingNow` → `send_queued_now` → `ClaudeDriver::send_waiting_now`, which arms a waiting message |
| `ClientWithdraw` | `cancel_queued_message` → `Inbox::withdraw_unwritten` for a message claude was never written; a written one's cancel (`cancel_async_message`) is not modelled |
| `DriverNow` | `Inbox::due`: nothing while claude boots; with a message armed it asks claude to move each reported call to the background (`background_tasks`) and, once no movable call runs in the foreground or `MOVE_TIMEOUT` passes, writes `interrupt {send_now, message_uuid}` (`cut_for`). Claude ignores one whose message it already took in. The model lets the interrupt go at any later point, so the move is not a step of its own |
| `AgentSend` | one step. When the process that `require_live` found ends before the send, the send is refused and its sender hears so; no step or rule tells that message from one never sent, so the model leaves the refusal out. In the code it is `SessionService::send` with an agent author (agent_control/wake.rs, `message_agent`) and `send_app_turn` (follow-ups), split at the awaits between `require_live` and `send_user_turn` (the reservation, the archive flag, `held::hold`); each releases the row on Err. `launch_driver` takes no op lock, so a resume can come between. Since #280 a held send first claims its nonce for the driver it found (`SessionRegistry::claim`, registry.rs:113) and sends nothing when that driver was already given it, as `held::send_again` does; that makes `launch_driver`'s register-then-resend one step here, whichever of the two claims first. A Lead whose codex sandbox no longer matches its worktrees, whose rules changed since it launched (`lead_relaunch_due`), or that a person's Restart left due, is relaunched inside the send once idle (`live_on_current_settings`, service.rs:297). `LeadNotices` models that relaunch for held reports; the other models leave it out. After an Ok send whose driver is no longer the registered one, `held::recover_late_hold` settles this send's own row, if unsent: sent again to a relaunched driver (`send_again`), else reported to a sender who can be told, else kept for the next relaunch. In `SessionTurns` claude's driver refuses once its stdout ended, so that branch is unreachable and left out |
| `ClientAnswer` | `respond_permission`, service.rs:651 → driver.rs:462 (emits `PermissionResolved` only when `pending_permissions` held the id; `answer_question` the same with `QuestionAnswered`); a card is answered once |
| `AgentAnswer` | `ClaudeDriver::reply_as`, driver.rs:525: a spawner's `answer_prompt`/`answer_question` (agent_control/prompts.rs:267) or the server answering the question that relays a child's ask once the child's is settled (notices.rs:1312); it takes the ask only while `pending_permissions` holds it, emits the resolution, then writes, and otherwise writes nothing |
| `Interrupt` | `SessionService::interrupt`, service.rs:674 → `interrupt_marking`, 680 → `SessionActors::cut`, sessions/mod.rs:290, which sends the actor `Control::Cut` so it calls the driver's interrupt between events (`ActorState::cut`, forwarder.rs:1319; with no actor it calls it at once) → driver.rs:570 (`Inbox::read_by_stop` counts the messages on show as read, save hyprlayer's own); `stop_session`, store/controls.rs:140 (`withdrawn`, 169, then `stop_interrupt`, 186), `interrupt_session`, 131 |
| `ClaudeRead`, `ClaudeAsk`, `ClaudeTakeQueued`, `ClaudeRemoteAnswer`, `ClaudeToolDone`, `ClaudeFinish`, `ClaudeStartQueued`, `ClaudeOpensOwn`, `ClaudeExit` | claude's own behaviour on stream-json (see the assumptions below); `ClaudeRemoteAnswer` is an answer on claude.ai or from a PermissionRequest hook: a deny writes the cancel and the error result together, an allow writes the cancel and `ClaudeToolDone` writes the result once the tool has run |
| `DriverRead` | `read_and_wait`, driver.rs:824 (`Init` 849, `CommandLifecycle` → `Inbox::frame` 114, which also tells the relay the message was read and leaves a frame that is not ours to `parsed_to_events`: a wakeup's `started` is stored with its cause, any other foreign frame is dropped; `Inbox::read_by` guesses it from the next output of a claude without frames, `Result` 866, `CanUseTool` 889, `ControlCancel` 914, `Exited` 1010); `control_cancel_request` → `ParsedLine::ControlCancel`, protocol.rs:218, which takes the id out of `pending_permissions` and, when it was there, emits the event the answer path emits with `withdrawn: true` (`QuestionAnswered` for an `AskUserQuestion`, else `PermissionResolved`), and the ask's tool use id joins `withdrawn_tools`; a tool result passes through as `ToolResult`, followed by the outcome when it is a withdrawn ask's and `withdrawn_outcome` reads one (`withdrawn_settle`: `PermissionResolved` with it, or `QuestionAnswered` when the question's tool ran, answered over Remote Control) (left out of the model: no rule reads it); at the end of stdout it sets `Inbox.ended`, 985, and declines every echo still in `Inbox.waiting` before `Exited` |
| `Relay` | `spawn_relay`, service.rs (its reader stops at `Exited`; its forwarder releases a held message once claude read it (`read_id`: `read_message` of one it saw echoed, which it does not send on; on the echo itself for a driver whose `tells_reads` is false), keeps the ids of `cancelled` lifecycles, sends each other event on, after a `TurnDone` sends the held ones among those ids again before reading on (left out here: this model's claude declines a message only as its stdout ends), and after a reportable `Exited` calls `registry.remove` then `held::report_undelivered` for the messages whose sender can be told); `ActorState::handle_event`, forwarder.rs:993 (`author_for` 1251, `close_turn` 1347); desktop `apply_event`, store/dispatch.rs:148 (`handed_back_by`, store/delivery.rs:16, `hand_back`, 29, which returns them as `Effect::Returned` while `SessionEntry.stopped`, store/mod.rs:212, is set by `stop_session` and cleared by `send_message`); `reduce_event`'s arms in hyprlayer-client's `transcript.rs`: `PermissionAsk` 917, `PermissionResolved` 969 (`close_ask` 1386), `ToolResult` 872 (`settle_answered_prompt` 480), `TurnDone` 998 (`parked_state` 354), `Exited` 1018; an open card is counted (`SessionView.open_permissions`, kept by every path that opens or closes one and recounted by `retain_items`/`truncate_items`) instead of scanned, #335 |
| `ClaudeContext`, `ClaudeReadContext` | claude's own behaviour: a call (`usage` on its assistant message), a tool result or a message it reports no usage for, a compaction; and its answer to `get_context_usage` as it reads it, mid-turn, idle or with an ask open (measured on 2.1.358: 6 to 29 ms, 230 to 265 ms for the first at an open ask) |
| `DriverReadContext` | `read_and_wait`'s `ControlResponse` arm: the reply goes to its waiter in `pending_controls`, never to the bus; a waiter that gave up took its id out (`ControlReply`'s `Drop`) |
| `measure` (in `meter_hears` and `settle_context`) | `ContextMeter::measure`, runtime/sessions/context.rs, from `heard` on a new call's `Usage` and on `TurnDone`: nothing before this process's first call, one request at a time, `again` for one owed after it; `ClaudeDriver::context_usage` writes the line and returns at once, so the actor never waits on it; a request that can't be sent lets go of the answer held |
| `Relay`'s meter steps | `ActorState::handle_event`: `ContextFate::Forgotten` (a compaction, a new model, a new harness session) → `ContextMeter::forget`, which outdates the request in flight; `Exited` → `release`, which lets go of the answer held when the next one is owed |
| `ContextAnswered`, `ContextTimesOut` | the actor loop's `state.context.reply()` arm → `context_answered` → `ContextMeter::settle`; `CONTEXT_TIMEOUT` (10 s) answers `None`, as an unreadable answer does, and that lets go of the answer held |
| `ClientReload` | `SessionService::list_turns`, service.rs:1150 (re-sends the stored asks `pending_requests` names; `open_request_ids`); the attach's `turn_started_at` (`ActorState::turn_started_at`, `StreamResponse::Session`); desktop `restore`, store/restore.rs:129 (`settle_unwaited_asks`, `transcript.rs`:1429, on the open read's `open_request_ids`; `restored_view`, `transcript.rs`:366), then `attached`, store/restore.rs:267 → `show_open_turn`, 334 (shows the forwarder's open turn working unless an ask parks the view) |
| `ClientRestart` | an app relaunch, or a tab's close and reopen: `SessionModel::keep_unsent` saves the entry's queued, deferred and unechoed sends (`unsent`, store/mod.rs:252) to `native-unsent.json` (kept.rs) whenever they change, and the quit handler flushes a pending write; the session's next tab (`SessionTab::open`) hands them to `restore`, store/restore.rs:129, in `Meta.unsent`, which folds the log (`settle_unwaited_asks` when live, prompts expired when not) and whose `settle_folded` hands back those an exit or relaunch newer than the send dropped (see "The GPUI client's desktop side"). Not bounded; `CodexTurns` has it bounded at one (`max_restarts`) |
| `ClientResume` | `ResumeSession` → `launch_driver`, service.rs:2179 (fresh driver and inbox, `Relaunched`, then `held::resend`, held.rs:171: each held message once more, in order, as a replay when the log already shows it, unless the registry's claim says this driver has it; one already resent is reported) |

`codex_turns.rs` (the service, relay, actor and desktop rows are as in `SessionTurns`):

| Model action | Code (line numbers are older than the sync commit: go by the names) |
|---|---|
| `send_to_driver`, `write` (in `ClientSend`, `ClientNow` and `AgentHold`) | `CodexDriver::send_user_turn`, codex/driver.rs:408 (`Translator::in_turn`, a start still unanswered included: `hold`, unsent, in `steering`; none: echo, then `start_turn`, 457 → `command_turn`, 475: the rpc id into `pending_turn_starts`, then `turn/start`), `write`, 808, `write_loop`, 1065. A built-in command (`slash::protocol`, 430; `commands` in the model, `/compact`) is declined at once with `declined_message` while a turn is known, and otherwise echoed and sent through `command_turn` as `thread/compact/start` (`/review` as `review/start`, `/init` as `turn/start` with codex's init prompt) |
| `AgentCheck`, `AgentHold` (`AgyTurns` too) | the agent's send, split at the awaits between `require_live` and `send_user_turn` (see `AgentSend` in `SessionTurns`). codex's `send_user_turn` still returns Ok after its process has gone, and its echo reaches no relay. The relay's report and a relaunch's resend both ran before the row existed, so the send settles its own row (`held::recover_late_hold`) |
| `DriverRelease` | `Translator::release` (after a send) and `release_after` (after each notification): the held messages go out as one `turn/steer` each once a step ends or a tool is open, never into a turn being cut (`restarts`) |
| `ClientNow`, `ClientNowWaiting` | `CodexDriver::send_now`, `send_waiting_now` → `cut` (`cut_for_waiting` marks all that wait): each `Steer.now` still unread makes `restarts` true. The message is held, `turn/interrupt` goes out (or waits as `deferred_interrupt`), and nothing is steered meanwhile. `turn/completed` → `take_restart` → `restart`: one `turn/start` with everything codex had not committed, each echoed first. `send_waiting_now` cuts only when a message is still held unsent; what codex was already steered it reads by itself |
| `ClientWithdraw` | `cancel_queued_message` for a held message, which clears its `now` mark (`wants`): with none marked, `Translator::restarts` is false |
| `ClientAnswer` | `respond_permission`, codex/driver.rs:559 (an id not in `pending_approvals` returns Ok and writes nothing) |
| `AgentAnswer` | `CodexDriver::reply_as`, codex/driver.rs:613, called as claude's is: takes the approval only while `pending_approvals` holds it |
| `Interrupt` | `CodexDriver::interrupt`, codex/driver.rs:662 (`active_turn`: sends `turn/interrupt`; none while `turn_starting` (a start unanswered, or answered with or without a turn id and not yet begun): reserves `deferred_interrupt`; neither: returns Ok, sends nothing); it clears every `now` mark, so what codex left unread goes back to its sender. It also closes every approval the driver holds (`PermissionResolved`, withdrawn) and answers codex with a decline |
| `CodexRefusesStart` | codex answers one `turn/start` or `thread/compact/start` with an error, at any time: `turn_start_answered`, then `watch_start`'s task, which declines what was held and ends the turn as failed. Left out: a send that lands between the reader taking the refusal and that task running |
| `CodexRead`, `CodexBegin`, `CodexAsk`, `CodexOtherTool`, `CodexCommitSteer`, `CodexFinish`, `CodexExit` | codex app-server's own behaviour (see the assumptions below) |
| `DriverRead` | `read_and_wait`, codex/driver.rs:1090 → `route_incoming`, 1154 → `Translator`: `observe_response`, protocol.rs:265 → `turn_start_answered`, 218, sets `requested_turn` from a response that names a turn, or `unnamed_turn_started` from an accepted one that names none (`thread/compact/start`'s `{}`), in line order, and drops its rpc id from `pending_turn_starts` (and `deferred_interrupt` when a refusal leaves no turn and no other start: `turn_starting`); after each notification, `started_turn_interrupt`, 248, sends the deferred stop once `turn/started` named the turn (`write_line`, driver.rs:1182); `turn/started`, 377; `item_completed`'s `userMessage` releases a steer's echo, 911; a refused steer's task takes it and sends `declined_message`; a failed `turn/start`'s task sends a failed `TurnDone`; `turn/completed`, 392, clears both ids and `unnamed_turn_started` and runs `decline_steers` (after a send now `take_restart` instead); `server_request`, 512 (`pending_approvals`); `serverRequest/resolved`, 356 → `settle`, 479 (drops the approval with that rpc id, `PermissionResolved {allow: false}`); `Exited`, driver.rs:1147. A child thread's notifications (`accepts_notification` false) go to `child_notification` and never touch the turn ids |
| `Relay` | as `SessionTurns`, with `settle_answered_prompt`, `transcript.rs`:480, deciding a codex card by its `tool_use_id`, the approval's `itemId` (`Translator::gated_call`, protocol.rs:868; a child thread's is scoped by its thread) |
| `ClientResume` | `thread/resume` in a fresh app-server and driver, then `held::resend` |

`open_code_turns.rs` (the relay, actor and desktop rows are as in `SessionTurns`):

| Model action | Code |
|---|---|
| `send` (in `ClientSend` and `AgentSend`) | `OpenCodeDriver::send_user_turn`, opencode/driver.rs → `Core::send` (no turn open: the echo goes out and opens it; open, with a client message id: the echo waits in `Turn.undelivered`), then the prompt (`/session/:id/prompt` with the driver's `msg_` id, `delivery: steer`) on the POST queue. A message sent for the next step also moves a running shell to the background (`Core::move_shells`, `Post::Background`), which no rule reads |
| `ClientSend` | as `SessionTurns` |
| `ClientNow` | `OpenCodeDriver::send_now`: `Core::cut` (withdraws the held asks, posts `Post::Cut`: `/background`, then `/interrupt?resume=false`), then the prompt, all on the one queue, so the run it stops cannot have read the message |
| `ClientNowWaiting` | `OpenCodeDriver::send_waiting_now` → `Core::recall`: a `DELETE /inbox/:id` for each waiting message of a person's (`Turn.recalled`, the model's `asked_for_now`). One that comes back joins `Turn.returned` (`brought_back_for_now`); one that was read is dropped from the set |
| `ClientTakeBack`, `OcTake`, `TakeEnds` | `OpenCodeDriver::cancel_queued_message`: the message joins `Turn.withdrawing` (`taking`) and its `DELETE` goes out beside the queue; a command with no name yet is withdrawn by `adopt_or_withdraw`. It returns once the message is withdrawn or read, at `STOP_WAIT`, or as the `DELETE` fails, and `Core::taken_back` sends the wake held for it (`Turn.wake_held`). The model lets the deadline pass at any time, and takes a failed `DELETE` for one OpenCode never got |
| `ClientAnswer` | `respond_permission` / `answer_question` → `Core::take_ask` (closes a held ask at once), then the reply under the ask's owner session on the queue |
| `AgentAnswer` | `OpenCodeDriver::reply_as`, opencode/driver.rs:2279, called as claude's is: only an ask `Core.asks` holds is taken (`take_ask`) and replied to (`reply_permission`, `reply_form`) |
| `resend_now`, `renew_ids` (in `DriverRead` and `Resync`) | `Core::resend_recalled`: once no withdrawal is outstanding, cuts for the messages that came back and posts them again under new ids (`Post::renewed`), so nothing said of the old id matches |
| `Interrupt` | `OpenCodeDriver::interrupt` → `Core::stop`: hands back what a send now had brought back, withdraws every held ask (`withdrawal`: `PermissionResolved` or `QuestionAnswered` with `withdrawn: true`), marks the stop (`Turn.stopping`, whenever a turn, a run or an undelivered message exists), queues `DELETE /inbox/:id` for every undelivered message (held ones join `stop_cancels`), then `/interrupt?resume=false` for the session and for each subagent that holds an ask |
| `OcPost`, `OcPostReply` | `spawn_posts` and `send_post`: one queue per driver, each POST once the one before is answered; the first waits for a stop an ended driver of the session still has in flight (`OpenCodeServer::stop_in_flight`). A dead server fails a prompt (`Core::post_failed`: a held echo is handed back, an echoed one's turn fails); `interrupted: false` → a read-back, then `Core::stop_missed`; a failed DELETE → `cancel_failed`. `cancel` of a command with no known name asks for the inbox and the stored messages first (`waiting` → `Core::name_commands`, the model's `look_up_commands`); `wake` is `Post::Wake`: the same, then the newest item the inbox holds that is ours to run (`Core::wakes`), `PATCH` to `queue`, then to `steer`, and the next one if that is refused |
| `Answered` | the POST's answer → `Core::admitted` |
| `adopt_or_withdraw` | `Core::adopt_or_withdraw` on `inbox.enqueued` of a user item past the read-back, and in `resync` on the stored messages and then the inbox, oldest first |
| `OcWake`, `OcDeliver`, `OcReply`, `OcAsk`, `OcElsewhereReply`, `OcFinish`, `OcDown` | OpenCode's own behaviour (see the assumptions below) |
| `ServerExited` | `OpenCodeServer::watch_exit` (polls the child every 250 ms; `end_sessions` publishes one `Exited`, crashed), forwarded by each driver's filter task |
| `SseDrop` | `spawn_sse` (reconnects after a gap; OpenCode starts the new stream with `server.connected`), or the filter task's receiver lagging (`RecvError::Lagged`) |
| `DriverRead` | the filter task → `Core::take`: a session's own events and, of the subagent sessions under it (`session.created` with a `parentID` in the family), only their asks and run ends. An event is `covered` when its `durable.seq` is not past the one the last read-back read for its session (`Core.family`); the model counts the events queued then (`covered_events`). `inbox.delivered` → `delivered` (an owed end, then the held echo; opens a turn), `inbox.cancelled` → `cancelled` (a held one handed back; the last echoed one of a turn nothing of ran ends it), `execution.started` and `step.started` past the read-back → a run is going, `execution.succeeded/failed/interrupted` past it → `execution_end` (drops the run's asks; steers parked messages again once, withdraws them the second time; ends the turn, or owes its end until the withdrawals come back), unless the read-back showed that end (`Core.settled`, the model's `folded_ends`) → `end_folded`; a covered end only closes asks the read-back did not list; an ask of the session's own with no run going and no turn open is stale |
| `RbStart`, `RbRead` | the filter task on `server.connected` or `Lagged`, or on `Post::Interrupt` answered `interrupted: false` (`stop_missed`) → `read_back` → `ReadBack::read`: `log_end`, then `GET /session/:id/inbox`, `/session/active`, `/session/:id/message?limit=50&order=desc`, each family session's `log_end`, `/permission` and `/form` (a deleted subagent session answers 404 and holds none), then `log_end` again. Equal ends are one moment, the model's `Reads::AtOneMoment`, one step. Otherwise it tries again, `RESYNC_TRIES` times; after the last, `Reads::WhileOpenCodeMoves`. An unanswered request is asked again for up to `READ_BACK_WAIT`, with every later event waiting behind it. What was admitted is noted before the first |
| `Resync` | `Core::resync`: a message that had left the inbox and is not stored was cancelled; then the stored messages newer than the last run known to have ended (`Core.settled`), oldest first: a user message of the driver's as its delivery, assistant content not yet shown (`Translator::replay`), an `idle`, or a step stored `aborted`, as its run's end with its own outcome and error; parked messages are steered again if a run ended; with no run going at that one moment, a turn or run still open ends interrupted; asks listed and held are reconciled. Then, for a stop, `Core::stop_missed`. A read-back that fails leaves what the driver knew and live events go on; for a stop it takes the run for over, so the stop still ends the turn |
| `Relay` | as `SessionTurns`, plus `author_for`'s `next_turn` and `opens_turn` (text opens a turn whether or not a message was parked); OpenCode's permission actions (`read`, `shell`) never equal a normalized tool name (`normalize_tool`, translate.rs), so no tool result decides a card |
| `RelayExited` | `spawn_relay` on `Exited`: the registry drops the driver, what is held is reported, and the desktop takes back what no echo confirmed |
| `RelayResend` (`CodexTurns`, `AgyTurns` too) | `held::send_dropped`, held.rs (unclaims each nonce first) → `send_again`: the driver's claim, `reserve_user_turn` and `send_user_turn` with the held nonce; an Err reports a sender who can be told and drops its row, and keeps one no one would hear about (OpenCode's `send_user_turn` never fails) |

`agy_turns.rs` (the service, relay, actor and desktop rows are as in `SessionTurns`):

| Model action | Code |
|---|---|
| `send`, `record` (in `ClientSend`, `Land` and `AgentHold`) | `AgyDriver::send_user_turn`, antigravity/driver.rs -> `Translator::enqueue_user_turn`, protocol.rs (refuses once `ended`, queues in `held_back` while `!can_send_prompt()` or `held_back` is non-empty so at most one unacknowledged prompt sits on the wire, echoes immediately when `active_prompts` is empty, otherwise holds the echo on its `PromptSlot`) |
| `send_prompt` | `Translator::send_prompt`, protocol.rs:393 (writes `session/prompt`, the note its own first block when `take_debt`, 431, owes one; `stop_note::is_own_command` goes alone and leaves the debt) |
| `ClientAnswer` | `AgyDriver::respond_permission` / `answer_question`, driver.rs:537/558 -> `Translator::respond_permission` / `answer_question`, protocol.rs:729/764 (`flush_when_clear`, 967, flushes `held_back` into `active_prompts` once the last ask closes and `has_stopped_prompt()` is false, up to an unread note) |
| `AgentAnswer` | `AgyDriver::reply_as`, driver.rs:573 -> `Translator::reply_as`, protocol.rs:784 (takes the ask only while pending and flushes `held_back` the same way) |
| `Interrupt` | `AgyDriver::interrupt`, driver.rs:590 -> `Translator::on_interrupt`, protocol.rs:820 (declines every message in `held_back`, marks `slot.stopped = true` on every active slot, and writes `session/cancel` when `active_prompts` is non-empty) |
| `store_stop` | `ActorState::cut` -> `record_stop`, forwarder.rs:1722, ahead of the interrupt or the kill: `open_prompts`, protocol.rs:869, into `session_stops` at the actor's next `seq` |
| `ClientQueue`, `ClientFlushMoving`, `Land` | the desktop's `send_message` while `stop_unsettled`, `flush_queued_message` and `deliver_message` (store/delivery.rs), and `SessionService::send` waiting on the session's op lock |
| `AgyExit` with `Exit::EndedByPerson` or `Exit::Restarted`, `OtherRelaunch` | `kill_session` / `kill_and_await_exit` and `launch_driver`, for another client |
| `AgyRead`, `AgyReadLatePrompt`, `AgyRefuseAfterAnswer`, `AgyRefuseCancelling`, `AgyAsk`, `AgyOtherTool`, `AgyFinish`, `AgyPromptErr`, `AgyExit` | `agy acp` 1.6.7 behaviour on ACP v1 stdio JSON-RPC, including concurrent `session/prompt` goroutine reordering when two prompts share stdin (`AgyReadLatePrompt`) |
| `DriverRead` | `route_incoming`, driver.rs:857 -> `Translator::on_prompt_response`, protocol.rs:599 (a head `end_turn` while `active_prompts.len() > 1`, with or without `usage`, accumulates its tokens, removes the prior slot and runs `take_in_head`, 1006, without `TurnDone`: the echo goes out at once, or into `owed_echoes` while a message is being written; ask-open `-32603` on an unechoed slot with another prompt active declines when the slot or a remaining slot is stopped, requeues behind pending asks, or resends up to `MAX_ASK_RESENDS`; generic prompt errors decline an unechoed steer when a head remains and otherwise run `finish_prompt_turn`, 894, which calls `withdraw_open_asks`, 939, and declines `held_back` when stopped or flushes it after `TurnDone`), `on_server_request`, 569 (`handle_permission_request`, 1200), `on_notification`, 468 (`handle_tool_update`, 1095), and `on_eof`, 844 (sends the owed echoes, then `decline_unread`, 856: marks `ended`, declines unechoed `active_prompts` and `held_back`; `Exited` follows), and, once killed, `on_prompt_response_killed`, 705 (no turn end) |
| `settle`, `mark_head_acknowledged` | `Translator::settle_debt`, protocol.rs, and `mark_head_acknowledged` (agy's first chunk, tool call or request for the head prompt marks `acknowledged = true`, clears `note_unread` and flushes one held prompt) |
| `StopLog::after`, `StopLog::cut_off` | `stop_note::debt_after`, stop_note.rs:43, over `session_turn_log` and `session_stops`, as `launch::antigravity::owed_stop_note` (`runtime/sessions/launch/antigravity.rs`) reads it before a relaunch |
| `ClientAttach` | the desktop attaches to a session another client brought back |
| `DriverStepEnds` | `begin_chunk`, protocol.rs:1050 (a chunk under another `messageId`) and a new call in `handle_tool_update`, 1095, through `flush_buffers` |
| `ClientResume` | `session/load` in a fresh `agy acp` process and driver (reapplying model, effort and mode, and starting from the debt the log shows), settling `Relaunched` before `session_registry.insert`, then `held::resend` (`publish_before_relaunch_settles` models the old order where `Event::Relaunched` stays queued on `bus` after `live = true`) |

`pty_resume.rs`:

| Model action | Code |
|---|---|
| `StartTurn` | `PtyAgents::apply` / `save`: a prompt, or the owed nudge landing, starts a turn. `next_saved` writes the live entry's pending tasks. While the nudge was owed the row kept the cut-off ones; the relaunched process holds none, as their ids are dead |
| `FinishTurn` | a Stop: `next_saved` writes `working = false`, and `turn_done` (zeroing `resumes`) only once no background task is pending |
| `TaskStart`, `TaskDone` | `task_started` / `task_stopped`. A task that stops on an idle agent ends what it was doing: `turn_done` |
| `ExitsOnItsOwn` | SessionEnd, a crash, or a `--resume` claude cannot load: `release` keeps the row, marks it exited (`StoreOp::Exited`) and stops a codex TUI's app-server, which still holds the thread |
| `Dies` | the app-server exits after SIGTERM (or `STOP_GRACE`'s SIGKILL), the TUI after its SIGKILL, and the thread writer lock goes with it |
| `Restart` | `server_stopping` keeps the row; every process and caller dies with the server. The next server's `prune_app_servers` reaps leftover app-servers and, when it waits, sees them exit before it resumes anything |
| `PassCheck` | `resume_after_restart` reads the rows, then `restart_skip`, before the lock. An archived row is forgotten, an idle one comes back as `ResumeCause::Reopen`, one past the bound is reported and settled (`not_resumed` clears `working` and its tasks) |
| `PassLock`, `PassRecheck` | `resume_pty` under the terminal's lock: live, a closed tab's row gone, or skipped again. `Skip::Exited` leaves down a row that was brought back after `PassCheck` and exited again |
| `PassHold`, `MsgHold`, `UserHold` | `relaunch` with the terminal's lock held: `hold_unarchived` takes the workstream's lock and refuses an archived one, then `row` reads the row again and a gone one is refused. The CLIs' folders (`resumable`, `resolved_last_reply`) are read before that lock, and a row that names another conversation by then lets it go and reads them again. `launch_agent` gets the lock in `ResumeInPlace` and keeps it through the spawn |
| `DeskLock`, `DeskHold` | `hold_for_launch`, at the top of `launch_agent`: the lock of the terminal whose row holds the conversation, if any, then `hold_unarchived`, then the row again. A row on another terminal by then sends it back to `DeskWant` |
| `PassLaunch` | `relaunch`: for a restart `record_pty_resume`, `launch_agent`, then the nudge. A reopen records no resume and sends no first turn |
| `MsgWant` to `MsgLaunch` | `send_pty_message` to an exited agent: `stored()` finds the row, marked exited or not. Under the lock, a live one gets the message as any live agent does (`Resumed::Live`); a gone or archived one is refused |
| `DeskWant` to `DeskLaunch` | a desktop's launch with resume and this conversation's id (a reload whose attach failed). `supersede` ends the holder and deletes its row under both locks; a nudge it still owed moves on (`SupersededNudge`), mid-turn or for its background tasks. The launch itself runs after the terminal's lock is let go |
| `UserWant` to `UserLaunch` | `restart_pty_agent`. Refused with no row (a closed tab, an unhooked agent) or in an archived workstream. `end_running` kills and waits for the exit watcher's release; a codex's app-server is only stopped there and may outlive it. The relaunch uses the row read again under both locks |
| `Close` | `close` (a closed tab, `kill_agent`): `end_agent` kills, releases and forgets on one store queue, under the lock |
| `ArchiveHold` | `archive_inner` takes the project's and the workstream's locks (`lock_pair`) and keeps them to the end |
| `ArchiveStops` | `stop_for_archive`, then `drop_stored_agents`. `drops_the_row: false` is the failed delete that only warns: the rows stay, a killed one marked exited |
| `ArchiveWrites` | `db.archive_workstream`: the status is written last |
| `ArchiveGivesUp` | the archive fails and the workstream stays: `ArchiveScriptFailed`, or an automatic archive that finds work or changes (`AutoArchiveOutcome`), before the stop, `ArchiveRolledBack` after it (`-rolledback`, `-fixed`) |

`rewind_owed.rs`:

| Model action | Code |
|---|---|
| `Say` | a turn asked and answered |
| `Dies` | the server is killed |
| `Rewind` | `SessionService::rewind`, then `ActorState::rewind`: `Db::ask_rewind` stores it before a running harness is asked |
| `Peel`, `Reverts`, `Refuses` | `rewind_to_ordinal`: claude's `rewind_conversation` per turn, codex's `thread/revert`. `LiveRewind::Partly` is a refusal after the first turn, or no answer. claude is not asked for its first message or one before its summary |
| `CutLog`, `cut` | `cut_log`, forwarder.rs → `rewind_session_events`: the rows, `Rewound` (`removed`, `owed` from `owed_in`) and the stored rewind's row in one transaction |
| `RevertsAtRest` | `revert`, opencode/driver.rs: `revert/stage`, then `revert/commit`. Nothing after it fails `OpenCodeDriver::spawn` |
| `Echoes` | `settle_arrivals` in `ActorState::rewind`, between the harness's cut and the log's. `Db::asked_rewinds` drops a stored rewind only for a later `relaunched` or `rewound` row, which another server wrote |
| `CutFails` | `cut_log` is an error: `SessionService::rewind` sees the stored rewind and stops the harness (`end_uncut`) |
| `FinishesCut` | `finish_asked_rewind`: in `on_current_row`, before every launch that resumes, so also while one is under way, before another rewind, and before a message goes to a harness that would not stop, which it tries to stop again |
| `Launches` | `runtime/sessions/launch/mod.rs` (`launch::start`) reads `Db::session_rewinds` into `Conversation::read`. claude (`launch/claude.rs`): `history::start`, over the branch its file ends on, gives `--resume-session-at`, or a fresh start with the file set aside. codex (`launch/codex.rs`): `cut_point`, `fork_before`. antigravity (`launch/antigravity.rs`): `fork_after`. A claude that exits rather than answer a control request, or does not answer in 20 s and is stopped (`took_resume_point`), is started again with its whole conversation, and the reply says so |
| `Inits` | the `Init` row, which sets `provider_session_id`; one after `Rewound` is what says that nothing is owed |
| `Reads`, `Restarts` | `RestartSession` in streams.rs reads the session, waits for the op lock and stops the harness. `on_current_row` settles what is still on its way to the log and reads the session again, for every launch that resumes |
| `LaunchFails` | `rewind`'s `launched` is an error: `restore_after_failed_relaunch`, but not after `LiveRewind::Partly` |
| `Starts` | `finish_rewinds`, before the sessions a stopped server left are settled |

`cut_reply.rs`:

| Model action | Code |
|---|---|
| `Delta`, `ActorReads` | a `PartialText` through `spawn_relay` to the actor's ingress; `track_in_flight`, forwarder.rs, which also sets `save_due` |
| `SaveDue`, `save` | the actor's `save_due` timer (`REPLY_SAVED_EVERY`) → `save_reply_piece` → `Db::save_reply_piece`, store/partial_replies.rs. A failed write leaves `saved` where it was, so the next piece holds that text too |
| `Ends`, `TurnEnds` | the main thread's `AssistantText`, or `TurnDone`: `row_mutation_for`'s `ends_reply` → `apply_row_mutation` drops the pieces in the event's own transaction |
| `HarnessExits` | `handle_event` on `Exited` with the server up: the text in flight is stored as an `AssistantText`, then the exit |
| `Begins` | a turn a message asks for (its `UserMessage` opens it), or one the harness starts itself: claude's `Init` line, and for codex a `turn/started`, which shows nothing. An `Init` or a `UserMessage` ends `rewound_mid_turn` (`ends_or_starts`) |
| `RewindsLive` | `ActorState::rewind` with a driver: `rewind_to_ordinal` (`carried_out`), `settle_arrivals`, the cut, then `rewound_mid_turn`. A harness that refused is killed next (`kill_and_await_exit`), and the model starts no turn in it before that |
| `owes_words` | `rewind`'s `mid_turn`: `runs_turn`, text in flight, a refused rewind, or `AgentDriver::has_silent_turn` (claude: an `Init` with nothing after it; codex: `Translator::active_turn`). Until `ends_or_starts`, `handle_event` drops what `speaks` |
| `Resumes` | `launch_driver`: a harness runs again |
| `Rewinds` | `rewind_session_events`, store/sessions.rs. A deleted session's pieces go with its row (`ON DELETE CASCADE`) |
| `Killed` | SIGKILL, a crash or a power cut: SQLite keeps whole transactions |
| `Stops`, `StoppedExit`, `StopSaves` | `HyprlayerRuntime`'s shutdown: `kill_all_blocking`, then `SessionActors::save_replies` → `Control::SaveReply`, which reads the ingress dry first; an `Exited` that comes while `server_stopping` only saves |
| `Starts`, `Settles` | `HyprlayerRuntime::open` → `Db::settle_partial_replies`, one transaction, before `settle_stale_sessions` queues any wake |

`restart_wake.rs`:

| Model action | Code (line numbers are older than the sync commit: go by the names) |
|---|---|
| `Restart` | server stop (harnesses die, the actor with them) and start: `settle_stale_sessions`, store/sessions.rs:828 (`is_working`, 275), from runtime/mod.rs:258; `spawn_after_restart`, wake.rs:29 |
| `WakerCheck` | `wake_stopped` → `check`, wake.rs:159 (a stopped agy turn is not asked to carry on; ended, archived workstream at 170, `unanswered_restart_wakes`, store/sessions.rs:1415, against `MAX_RESTART_RESUMES`) |
| `WakerWake` | `wake_and_forget` → `wake_one`, wake.rs:197 (`resume_if_exited_held`; `launch_driver` holds the workstream lock and refuses an archived one, `hold_unarchived`, workstreams.rs:1908, then sets `Running` and deletes the pending wake; `record_restart_wake`, wake.rs:220, store/sessions.rs:1427, before `send_app_turn_held`) |
| `StoreEcho` | the wake's `UserMessage` through `spawn_relay` to `handle_event` |
| `ClaudeFinishes` | a `TurnDone` row |
| `Archive` | `WorkstreamService::archive` → `archive_inner`, workstreams.rs:1890/1938, under `lock_pair` (`stop_for_archive`, 2166: `end_quietly_and_await_exit`, 2184 → service.rs:1217), then the status |
| `PersonStop` | `kill_session` from a connection with no agent token → `SessionService::stop_by_person`: `set_session_person_stopped`, then the kill through the actor (`SessionActors::cut`, as `Interrupt`) (Stop's escalation is `force_stop_session`, which sets no mark) |
| `StoreExit` | the kill's `Exited` through the relay to the row; a restart before it leaves the row working, so `settle_stale_sessions` queues a wake |
| `PersonResume` | `ResumeSession` under the op lock → `launch_driver`, which clears the mark after `held::resend`. `wake_one` reads the mark under the same lock (`WakerWake`); a read in `check` alone fails `NoWakeWhenPersonStopped` in 5 steps: restart, you resume, the waker checks, you stop, the waker wakes it |

`start_crashes.rs`:

| Model action | Code (line numbers are older than the sync commit: go by the names) |
|---|---|
| `ClientResume` | the desktop's queue flush on an idle, detached view (`flush_queued_message` → `deliver_message` → `resume`, store/delivery.rs) → `ResumeSession` → `SessionService::launch` → `launch_driver`, whose `wait_out_start_crashes` (service.rs) pauses 1 s, then 2 s, and refuses at the limit with `harness_crashed_at_start`; `attach_failed` puts a queued message back at the head of the queue |
| `ClientSend` | the flush on an attached, idle view: `deliver_message`'s direct send |
| `HarnessCrash` | the harness exits before `Init`; `spawn_relay` counts it (`SessionRegistry::crashed_at_start`) and at the limit sends the failed-start `Exited` (`failure_notice`); the desktop's `handed_back_by` returns the message to the queue |
| `HarnessUp` | the relay sees `Init` (`forget_start_crashes`) |
| `HarnessTakes` | the harness reads the message and echoes it |
| `FixBinary` | a person fixes the binary or its sign-in (`set_binary_override`, a login) |
| `PersonRetry` | Retry on the failed-start card (`retry_auth` → `restart`, store/controls.rs) or a send on a detached view whose last row is that card (`send_message`, store/delivery.rs) → `RestartSession` → `retry_start`, then `launch` |

`failed_start.rs`:

| Model action | Code |
|---|---|
| `FailStart` | `fail_abandoned_launches` (server streams.rs) → `fail_unlaunched`, or `launch_and_converse`'s failure → `record_failed_start`, service.rs: two `ingress.send`s |
| `Launch` | `launch_and_converse` → `launch_driver`, then `send_first_turn`, whose echo is the prompt event |
| `HarnessUp` | the harness's `Init`, through the relay to the actor |
| `Store` | `handle_event_inner`'s `apply_session_event`: one event and its row change in one transaction |
| `Stop` | a crash, whose harness can live on, or `shutdown` then `release_profile`, which closes the db without waiting for the actors |
| `Recover` | `reap_orphans`, `queue_orphan_wakes`, then `fail_unlaunched_sessions` → `append_failed_start`, store/sessions.rs, from `HyprlayerRuntime::open` |
| `Settle` | `settle_stale_sessions`, right after it, queuing its wakes |
| `Wake` | `check` (nothing for a row with `ended_at` or no `provider_session_id`) then `wake_one`, sessions/wake.rs |
| `Boots` | claude makes `<id>.jsonl` before it reads its stdin: measured on 2.1.358 |
| `LeftoverGoesOn` | a harness that outlasted `reap_orphans`' hard kill (`Reaped.running`), whose pid row stays |
| `Retry` | `ResumeSession` → `SessionService::launch`: `end_leftover`, then `leftover`: `Read` → `carry_on`, `Unread` → `set_aside`; `unsent_first_turn` → `owes_first_turn` decides whether `converse` replays the prompt |
| `RetryRefused` | only in the broken variants: claude exits before `Init`, and the relay stores the exit |

`session_sync.rs`:

| Model action | Code (line numbers are older than the sync commit: go by the names) |
|---|---|
| `Store` | `handle_event`'s persist then fan-out, forwarder.rs:993 (`handle_event_inner`, 1028; the glance it publishes after, #366, carries no seq); `LiveAttachment::deliver`/`try_deliver`/`mark_lagged`, delivery.rs:132/110/121 |
| `Forward` | `forward_session`, streams.rs:1434 (the `Lagged` arm at 1466 → `attach_after`, forwarder.rs:707, and `register_after`, 762, in one actor turn) |
| `Receive` | `dispatch`, store/dispatch.rs:18 → `route`, sync.rs:400 (skip at 405, hold, flush via `apply_held`, store/dispatch.rs:116, apply); the model's drain (`drain_batch`, model/frames.rs:127) folds up to 256 queued frames in one update, each through its own `dispatch`, #229 |
| `PullRead`, `PullApply` | `pull_now`, store/sync.rs:17 → `pull_once`, 54 (held items first) → `pull_page`, 90 (`list_turns`, pages from the cursor, which every page moves); `merge_entries`, hyprlayer-client's sync.rs:34; `trim_held`, store/dispatch.rs:142 |
| `End`, `Resume` | the relay ending at `Exited` and dropping its ingress sender; `launch_driver` → `spawn_relay` with `SessionActors::ingress`, which spawns an actor when none runs |
| `Close`, `Reopen` | the tab's stream ending (its attachment detaches); `attach_from`(cursor) through `SessionActors::known_actor`, which spawns the actor again, replays the log after the cursor and registers the attachment in one actor turn, returning `turn_started_at` from the same turn, which `show_open_turn` applies before the replay. The tab close of a session that was agent-spawned, adopted, or whose origin nothing names, `SessionTabs::close`, tab.rs:113, and the shell drops the tab's `SessionModel` (its `Drop`, model/mod.rs:510, detaches); a close of a session with a known non-agent origin also ends it, which `Close` does not model. Either keeps the session's saved sends. A reopen is a new tab's `SessionTab::build`, 718 (a session no longer listed is looked up among the ended ones and opened the same way, `SessionTab::restore`, 746): the whole log read back from its tail (`read_back`, model/pagination.rs:116, its cursor the tail's end) and folded (`restore`, with the saved sends), then `attach`, model/effects.rs:294, at that cursor; on `Msg::Attached`, model/frames.rs:230, `attached` (store/restore.rs:267) applies `show_open_turn` (334), then the frames `received` (model/effects.rs:496) already holds, then the flush and the deferred sends. A reconnect keeps the entry: `resync`, store/restore.rs:362. A tab the composer starts adopts `StartStageSession`'s stream (`PreOpenedStream`, model/mod.rs:193, #338) with an empty read and every row from seq 0 on the stream: the model's `Init` |
| `Cut`, `Reconnect` | a server restart: every stream ends without an `Exited` (`Msg::Ended` → `stream_lost`, model/frames.rs:279, store/sync.rs:283); `Notice::Connected` → `SessionModel::liveness`, model/effects.rs:55 (`list_active_sessions`) → `Msg::Reattach` → `resync`, store/restore.rs:362, which attaches a live session after a catch-up read and reads a dead one's log, leaving it detached (`read_landed`'s `Refresh`, `restored_view`) |
| `Revise` | `RuntimeEvent::SessionRevised` → `revised`, store/sync.rs:319: another device's rows raise `remote_rev` (the strip); this desktop's own and unattributed ones (`attributed`, sync.rs:378, is `None`: the server's, or an agent's, whose `ClientRef::is_agent` it drops) are `own`, which a detached tab pulls (`SyncInput::Remote`, sync.rs) |
| `Follow` | a working `SessionRevised` or a non-terminal `SessionLifecycle` → `SessionModel::follow`, model/frames.rs:47 (single-flight on `following`) → `list_active_sessions` → `Msg::Followed` → `store::follow`, store/restore.rs:354, which runs `resync`'s live branch for a tab still `Link::Detached` |
| `Retire` | the actor's `ACTOR_IDLE` timer, 60 s after its last use (a desktop's `rev_state` poll is not a use: with no actor it is answered from the row) → `retire_idle` (sessions/mod.rs), which holds the registry lock while it sends `Control::Retire`; the actor agrees only when `idle` (no open attachment, counting one whose stream closed as gone; no reservation, pending write, open turn or kept stream; a workflow neither armed nor running; nothing queued; and no ingress sender but its handle's, its own and its workflow pump's), saves its `RevSnapshot` to `sessions.actor_state`, and stops; `ActorState::new` restores it when the row's `rev` still matches |
| `Lose` | a relay's `ingress.send` to an actor that stopped (only reachable when `Retire` ignores a live relay) |

Granularity: an action is one step only where the code makes it one. That
means a service call under the session's op lock with the driver's inbox mutex
(`send_user_turn` decides the echo and writes in one hold), one line read by
`read_and_wait`, one event forwarded by the relay and handled by the actor
(the actor's fan-out and the desktop's fold are merged into that step; no rule
needs the desktop to lag the actor, and it still lags claude through `out` and
`bus`), and one actor turn (`attach_after` reads the log and registers the new
attachment together).

## Bounds and what the models leave out

- `SessionTurns`: one composer message (sent at most twice: once, and once
  more after a hand-back), one agent message, two ask ids, two claude
  processes (one exit and one resume), two unread stops. `-thirdlaunch` has a third process, and no ask
  or stop. `-now` has two composer messages, no agent's and a send now, `-nowagent` one of each,
  `-nowcontext` two composer messages with two context changes and no ask or stop; claude may open the first turn in all three. `RestartWake`:
  `MAX_RESTART_RESUMES = 3`, five restarts. `SessionTurns-context`: one composer and one agent
  message, one ask, one unread stop, two changes to claude's context, no exit; `-contextexit`: one
  composer message, one ask, one unread stop, one exit and resume, three changes and one timeout. Both at
  once are too many states. `SessionSync`: five events, an
  attachment queue of one plus the `Lagged` slot, pages of two rows, two lags,
  one reopen; `SessionSync-restart` trades the reopen for one server
  restart (between turns: the model's harness only ends outside one, so a
  restart mid-turn is `RestartWake`'s), since both in one run take too many states.
- Assumptions about claude 2.1.330 that the code relies on and the model takes
  as given: claude sends a `command_lifecycle` `started` frame for every
  message it takes in, including one read while idle (seen on 2.1.340 and
  2.1.358); with `--replay-user-messages` it echoes every message it takes in
  as `isReplay`, ours with no `origin` and before its `completed` (seen on
  both), and `read_and_wait` drops the echo of a message in `Inbox.own`; it keeps
  queued messages across an interrupt and starts one right after a `result`
  (not checked); it writes a tool result for every ask once it is answered,
  denied or withdrawn, and an interrupt or a Remote Control answer withdraws
  an open ask with `control_cancel_request` first (both seen against real
  claude by the interrogate workstream).
- `held_messages` in `SessionTurns`: every exit is a crash, so a detach
  (server stop, `kill_for_relaunch`) keeps all held messages as a crash keeps
  the untold ones; `has_a_sender` picks at the start which agent messages have a sender
  to tell. Left out: a second resend (only `-thirdlaunch` has the third process it takes), and the
  restart sweep; `HeldReads` has both. A claude that opens its own turn before its
  first frame of ours counts as having read what was written to it (`claude_may_open_the_first_turn`), so
  a message lost behind such a turn shows in the chat and is not given again.
- Left out of `HeldReads`: more than one message and one report; goals; a session
  resumed by someone else while a sender waits for its old harness, which
  `await_exit` sees as gone (`Arc::ptr_eq`; `agent_person_stop`); the slot limit
  and agent control turned off (a launch either refuses stands as `can_launch`
  false); PTY spawners, whose report is written while the server stops if they are
  idle, and dropped if not; and a Lead's switch (`LeadNotices`). A report given
  twice and read by neither harness is dropped with a log line, and a message's sender told.
- Left out of `SessionTurns`: a message claude took in from elsewhere. Its echo
  names an `origin`: a person's becomes a `UserMessage` with no
  `client_message_id` and no author, which releases no reservation and settles no
  held message, and another Claude session's becomes a `CommandLifecycle` with
  its cause, which the relay and the view's delivery state ignore. An echo with
  no `origin`, one we do not know, or a subagent's `handback` (its finished task
  shows it) is dropped. `gpui_session_followups` covers all four.
- Left out of every model: a desktop that is away while the harness hands a message
  back. The relay and the view take each event in one step, and `ClientRestart` folds
  only what the view had. `gpui_mid_turn` covers it, a send whose reply is lost with
  the link (`SessionService::send` ignores a message it already took in), and one
  desktop's Stop while another's message opens the next turn.
- Left out of the context configs: a rewind (`ContextMeter::rewound`, `restore`), a relaunch whose driver
  reaches the actor before the old process's last events (each carries its `LaunchId`, and only the current
  launch's ask or release), a launch of a claude too old to ask, the stop after three misses, which the next
  turn's end or a click resets, and the pop-up's own ask (`RefreshContext`, the same `measure`).
- Left out of `SessionTurns`: turns claude starts itself when a background task lands
  (`child_turn_ends.rs` in verify-child-notices has them), the prompt hook a Stop
  registers, also with no turn running (`StopMark` has it), relay lag (since #521 `spawn_relay` drains the
  broadcast into an unbounded buffer, so it lags only if that reader falls
  `EVENT_CHANNEL_CAP` behind; the model's relay never lags), subagent asks,
  another desktop and its holds, questions as their own kind,
  `cancel_queued_message`, a desktop reconnecting after a server restart
  (`settle_folded` hands its chips back since #524), rewind, `kill_for_relaunch` and the budget-cap
  relaunch, follow-ups' own logic, reservations and `StaleTranscript`, a
  failed persist in the actor, codex and opencode, and an interrupt landing on
  the turn that starts right after the one it was meant for (the composer's
  `stop_session` withdraws queued chips first and accepts the rest by design).
- `CodexTurns`: one composer message, one agent message, two ask ids, two
  app-server processes (one exit and one resume), one interrupt, one send now, one app relaunch, one
  refused start and one other tool result; `CodexTurns-compact` and `-agentcompact` the same with
  the composer's or the agent's message a `/compact`. `-now` and `-nowcompact` have two composer messages
  and no agent's, `-three` two and an agent's, with no ask and no other tool result. `OpenCodeTurns`: one composer and one agent message, one ask
  id, one interrupt, one lost event, one run a subagent's
  result starts, one failed run; a driver exits only when a server death is
  reported, and there is no resume. `OpenCodeTurns-stop` checks the same
  rules on one composer and one agent message, one ask, one stop and one
  failed run, with no lost event, no death and no wake: the steer, stop and
  ask paths. `OpenCodeTurns-death` has one composer and one agent
  message, one ask, one stop, one lost event and one server death. The main config
  with that death too is far bigger, so run it with `max_downs: 1` only after a change to
  what a death does. `OpenCodeTurns-gap` has one composer
  and one agent message, one ask, one lost event, one failed run, a refused
  ask's run and one answer that never arrives. `OpenCodeTurns-moved` is the
  same without the lost answer, with a read-back past its bound: its requests
  are separate steps, a reply comes a step after its message's delivery, and
  the events since the first request come again. `OpenCodeTurns-twogaps` has
  one composer message, one ask, a stop, a subagent wake, a refused ask's run and
  two lost events. `OpenCodeTurns-command` is the main config with a `/command` for its
  composer message and no ask, and `-commandmoved` is `-moved` with one. `OpenCodeTurns-three` has
  two composer messages and an agent's, one send now and two failed runs. `OpenCodeTurns-takeback`
  has the same three, one take-back and one failed run, and `-takecommand` takes back a
  `/command`, with an agent's message, one failed run, a lost event and a read-back past its bound.
  All but `-moved`, `-commandmoved` and `-takecommand` read back in one step. Those three have
  no stop. With `max_interrupts: 1` and no ask, `-moved` has two open gaps. `StopSettles` fails, and did before finding
  39 too: a stop pressed while a late event of an ended run reads as one going stays asked. `NoLostAgentMessage` fails in
  31 states: the wake now leaves alone what a stop is withdrawing, where it used to run it, so no end
  follows an agent's message the stop hands back after a failed run, and it is sent again only at the next turn's end. A refused ask leaves what waits
  parked (2.6.7) or is followed by a run of its own (2.4.2), both in every config that refuses.
- Assumptions about codex app-server: `turn/start` while a turn runs is
  refused (an error response; codex 0.171 instead takes the message into the
  running turn and answers with that turn's id, probe p10, which the model
  does not follow); a steer is accepted only into the running turn
  it names; codex drops steers it never committed when the turn ends (the
  driver's own comment); it answers `turn/start` as it accepts the turn and
  sends `turn/started` after that (all 26 captured turns, 4 to 33 ms later),
  and refuses `turn/interrupt` in between ("no active turn to interrupt",
  probe p13); on `turn/interrupt` it settles its open approvals,
  writes `turn/completed` and then `serverRequest/resolved` for each, and
  may or may not complete their items. The self-settled approval and its
  `serverRequest/resolved` after `turn/completed` are confirmed against
  codex 0.171 (the interrogate workstream's probes p1, p4, p8a).
  `thread/compact/start` is answered with an empty result
  (`ThreadCompactStartResponse`, `{}`, in codex 0.174's `app-server
  generate-ts`) and runs a turn that takes no steer (`NonSteerableTurnKind`
  `compact`); that it sends `turn/started` and is refused while a turn runs,
  as `turn/start` is, is assumed (no smoke runs a compaction: the codex driver
  smoke runs one no-tool turn).
- Assumptions about OpenCode 2 (2.4.1): a prompt admitted into an idle
  session starts its run as it is admitted (a stop sent right after the
  prompt's answer found the run 5 of 5 times); one admitted mid-run with
  `delivery: steer` is delivered at the next step boundary of that run
  (`session.inbox.delivered`), and a run ends only once its inbox is drained;
  a stop (`/interrupt?resume=false`) ends the run, drops its asks with no
  reply event, and leaves the undelivered messages parked (seen live); a
  `DELETE /inbox/:id` of a parked or waiting message cancels it
  (`session.inbox.cancelled`, seen live) and is a no-op once delivered; a
  failed run leaves the rest of its inbox parked, and so does a run a refused ask ended on
  2.6.7, where 2.4.2 runs what waits by itself; changing a parked message's delivery to
  `queue` and back to `steer` starts one run that reads all that waits, in order
  (measured offline on 2.4.2 and 2.6.7), where a second `steer` alone is refused with 409; a
  subagent's result wakes the session with a run that also reads what the
  inbox holds; another OpenCode client can answer an ask
  (`permission.replied`); the event stream is volatile, so a reconnect loses
  what was sent during the gap. The steer, stop, cancel, permission, form,
  subagent and server-death behaviour was probed live against 2.4.1. From its
  source (2.4.1): a delivery takes the message off the inbox and stores it in
  one transaction; a run's end stores an `idle` message, named by the end
  event's id, before the event goes out; a run a refused ask ended
  (`shutdown`) stores none, only its step, `aborted` (2.6.7 stores one). Measured
  on 2.4.0, 2.4.2 and 2.6.7 against the event history: of the reads the log
  stood still under, none disagreed with the events up to that number, and none
  found a run active at its end's own number.
- Left out of `CodexTurns`: codex errors (`error` posts text, the failed
  `turn/completed` after it ends the turn as `CodexFinish` does),
  `requestUserInput` questions, child threads, MCP elicitations (declined)
  and MCP tool approvals (asked like any approval, but outside the model),
  rewind, collaboration mode, a refused steer into a plain turn while live
  (the end-of-turn decline stands for both), and `/review` (`review/start`,
  whose answer names its turn, and which takes no steer) and `/init` (a
  plain `turn/start`).
- Left out of `OpenCodeTurns`: forms as their own kind (an ask like a
  permission), two `/command`s waiting at once (the driver takes them in the order it sent
  them, which is the inbox's), a user item another OpenCode client adds while a command's name
  is unknown, a `/command` POST that times out after 5 s and is sent again as a plain prompt
  though OpenCode took it, `/compact` (posted
  to `/session/:id/compact` under the message's id and admitted as a prompt
  is, which the model takes it to be), the composer's
  `cancel_queued_message`, compaction, a subagent's text and tools (its asks
  are `OcAsk`s), a read-back request that fails on a live server (it is asked again
  within the bound), the asks' own requests as separate steps, a server without
  the log route (nothing is covered then, and every event repeats), the reply a
  read-back catches half-written (2.6.7 stores it so; `Translator.open` keeps it
  back until a call, its own end, or its step's or run's), a step's `failed` apart from its run's
  end, more than 50 messages since the last run that ended, a lost `session.created`, the kill path
  (`end`, whose stop the next driver waits for), a deliberate kill of a live
  server, a server that comes back, and time: a live server that leaves every
  read unanswered for 30 s (`READ_BACK_WAIT`) loses what the gap held, and later
  events are taken without it.
- Left out of the `-now*` configs: a goal (`goal_loop.rs`, verify-goal-runners), who
  cut the turn (`TurnDone.cut_by`), and a running command or subagent and its move to
  the background, which `mid_turn_messages` and `opencode_resume` cover end to end.
- `AgyTurns`: one composer message, one agent message, one ask id, two `agy acp`
  processes (one exit and one resume), one interrupt, one other tool result, one
  desktop reload or restart, and one generic prompt error (`max_prompt_errors: 1`,
  `MAX_ASK_RESENDS` 2). `-stops` has three composer messages, one of them agy's own
  command, two interrupts, no agent message, ask or reload. `-steered` has two composer messages, an agent's
  and one interrupt. `-twice`, `-agents`, `-nosender`, `-late` and `-earlypublish` have three processes and two exits: `-twice` with
  a message of each kind and an ask, `-agents` with a composer message and two agents', `-nosender` with two agents'
  alone, and `-late` and `-earlypublish` with a message of each kind, one interrupt and one other tool result. These six have no
  reload and no prompt error.
- Assumptions about `agy acp` 1.6.4 (measured live on ACP v1 over stdio): a
  second `session/prompt` sent while a turn runs with no ask open steers the
  running turn and replies plain `stopReason: "end_turn"` (without `usage`
  before the first LLM step finishes, or with step-1 `usage` while a tool call
  runs) to the prior prompt immediately while the turn continues under the new
  prompt id, the rest of a message being written (or still being thought about)
  comes under its old `messageId` and the answer under a new one; a `session/prompt` sent while an ask is open is refused with
  `-32603` without taking the message; denying an ask (`reject_once`) fails the
  tool call and ends the turn immediately; `session/cancel` fails open tool
  calls and ends the running prompt with `cancelled`; and stdio requests are
  not handled strictly in FIFO order in two measured cases: a prompt written
  right after an ask answer can still be refused with ask-open `-32603` before
  the answer takes effect (`AgyRefuseAfterAnswer`), and a prompt written just
  before `session/cancel` can be refused with `-32603` ("the running prompt is
  being cancelled") before the cancel finishes (`AgyRefuseCancelling`).
  A request cut by `session/cancel` or by agy's exit stays open in the history
  `session/load` brings back, and the next prompt the model reads carries it out;
  `/compact` and a bare `/usage` never reach the model. That the model obeys the
  note is measured, not modelled: `StoppedStaysStopped` says only that it reads it.
- `AgyTurns`' exits: a crash (`Exit::Crashed`), the server's own stop (`Exit::ServerStopped`), and another
  client that ends (`Exit::EndedByPerson`) or restarts (`Exit::Restarted`) the session. That client waits for a
  turn's end already on its way to the desktop, so a queue flushed in the milliseconds before
  it is left out, as is a message a person sends while the restart holds the op lock: the exit
  hands back a send still waiting there, and both copies can run (read in the code, every harness).
  Left out too: a window reloaded between that kill and the exit, and the server's own stop or
  another client's in the instant agy's answer to one prompt is unread and another waits behind it
  (`answers_are_read`: `on_prompt_response_killed` gives back a message agy may have taken in);
  a kill that keeps the streams (`keep_streams_across_exit`, idle sessions
  only), an exit the desktop reads in a pulled page (`flush_unless_ended`, checked by
  `gpui_antigravity`), the restart wake a stopped turn gets none of (`wake::check`, checked by
  `antigravity_stopped_request`), and a turn agy itself failed.
- Left out of `AgyTurns`: `elicitation/create` questions as their own kind
  (modeled together with permission asks), deny-reason follow-up prompts
  (`pending_deny_reasons`, a person's or, in bypass, the guard's, sent inside `finish_prompt_turn` after `reject_once`
  with no user echo), `dontAsk` auto-denies, PreToolUse stage-guard hooks,
  `set_model`/`set_effort`/`set_permission_mode` live updates and relaunches,
  `on_prompt_response_killed` suppression after `kill`/`kill_detached`,
  a Stop still on its way to the store, rewinds and a first turn sent again after a failed start in `debt_after`, and
  `session/load` history replay suppression (`replaying`). Also note that the
  unechoed-prompt declines emitted in `on_eof` before `Exited` are a second
  safeguard not checked by a separate rule, because the relay's own hand-back
  on `exited` covers the same messages.
- `RestartWake`'s person: a stop needs a live harness, a resume an exited
  one; the mark's other readers (agent revives) are outside it.
- Left out of `RestartWake`: orphan wakes (`queue_orphan_wakes`, mid-turn off,
  with open background tasks), the overlay wait and concurrency (a free delay
  between check and wake stands in for them), goals (the goal resumer's
  sessions), the session's own `archived_at` (open to the same race), and
  claude crashing during a wake.
- Archiving one chat (`set_archived`) ends its idle harness first (`end_idle_for_archive`), under the op lock. No
  model has it as a step: to them it is the exit `PersonKills` makes, without the person's mark. A chat with a turn,
  an ask or background work is refused, and a message it had not read is reported to its sender.
- `ParkedSends`: three messages, and no limit on reads, declines or turns. Left out: dropped links and sends that wait for a
  resume (`Until::Resumed`), Stop, send now (a held one keeps its `timing`), codex's own commands, and a send that crosses the
  decline of an earlier one, as for `KeptSends`.
- `KeptSends`: two messages. Dropped links, crashes, rewinds, Stops and turns have no limit, but for two dropped links in
  `-newid`, `-row`, `-held` and `-unstored` and two rewinds in `-early`, which would pile up sends without end. At most
  two rewinds wait unheard by the desktop (`MAX_UNHEARD_REWINDS`). An event passes a reply only in `-overtaken`, `-passed` and `-unflushed`.
  Left out: a send into a running turn that crosses the harness declining an earlier one as
  that turn ends. The server cannot tell it was meant for the turn that ended, so it opens
  the next one, ahead of the declined message. The same goes for a send that crosses a rewind which hands an earlier message back: `Rewind` asks for
  no send on its way when claude refuses. Also left out: a server or desktop older than `send_repeats` or `Rewound.removed`
  (`gpui_mid_turn` checks that such a server is never asked twice), a harness that ends with the
  link up, a force stop while a message claude has read is not yet in the chat (its row goes with the mark, so a
  crash in that instant leaves it out of the chat), agents' messages
  (`HeldReads`), and a rewind with nothing waiting that the harness refuses: the log alone is
  cut, and the relaunch carries it out (`RewindOwed`).
  Rewinding claude is one step here. In the code it is one request per turn, newest first;
  `RewindOwed` has one refused halfway.
- `RewindOwed`: four turns, three rewinds, two deaths of the server and two failed launches. Left out: a launch that finds
  the conversation at none of the lengths it can have, a claude rewind to before its own summary, and a codex cut at a message
  that joined a running turn. In each the agent keeps its turns, and the reply says so. Also a message that waits
  as the rewind is asked (`KeptSends`), an older server going on with a chat whose rewind it does not know was
  asked for (its turns stay), and a rewind of a claude that has started but logged no `Init` yet.
- `PtyResume`: three restart resumes, five server restarts and three acts (messages, desktop launches, Restarts and
  closes); an archive fails after it dropped the rows only in `-rolledback` and `-crossed`. One desktop:
  two that relaunch one conversation at once are `restart_crosses_a_relaunch`'s. Left out: the spawner's slot (`admit_child`),
  which a resume takes between the two locks, so whatever holds it must not wait for a terminal's lock.
- `HeldReads`: one message and one report, four launches, and one each of an exit, a relaunch, a person's Stop, a kill and a server
  stop. `FailedStart`: three stops of the server and two Retries. `StartCrashes`: a crash limit of three, eight launches
  and two Retries. `StopMark`: three messages, two stops, two turn ends and one restart. `LeadNotices`: three tries. `OldHarness`: four launches.
- Left out of `OldHarness`: a grandchild that keeps the harness's stdout open, so its exit is never heard.
  Every Restart is then refused until the server restarts.
- Left out of `StopMark` and `RestartWake`: a clean shutdown waiting up to `STOP_LANDS`
  (1 s) for a stop's turn end to be stored. A crash, or a stop the harness answers later
  than that, still wakes the session as one the server cut off. `stale_session_rows`
  checks the wait.
- Left out of `OpenCodeTurns`: the note a stop leaves (`note_stop`; withdrawn around a
  compaction and posted again by `note_again`). It is an inbox item posted with
  `resume: false`, so it opens no turn, and no message, ask or stop waits on it.
  `opencode_resume` checks it. So are a Workshop agent's prompt, posted the same way before the chat's first
  message (`post_synthetic`), and a mode switch in such a chat (`Post::Permissions`): it waits its turn on the
  POST queue, and one OpenCode refuses holds nothing behind it. `chat_agent_settings` checks both.
- `CutReply`: three replies of three deltas and three deaths of the server. Left out: a stop that
  runs out of its time before every actor has saved, which loses what a kill would (up to 2 s
  of text), and a subagent's text, which is stored whole or not at all.
- `SessionSync`'s actor lifetime: one end and resume, one close and reopen.
  The per-author revision state the snapshot keeps (`rev_by_author`,
  `foreign_floor`) is not in any model, and no automated test checks it.
- Left out of `SessionSync`: rewinds and epochs, unpersisted partial text and
  `drop`, the sync state's `rev` arithmetic behind the "behind" strip
  (`ClientsConverge` accepts held items as "the strip shows" without checking
  `transition`/`settle`), `replay` user messages, and a server without seqs.
- A PASS covers these bounds and assumptions only.

## Real bug or modeling error?

For each FAIL, take its path (`target/verify/native-chat/<Model>.<Rule>.txt`) and walk it action by action through the code
in the tables above. If every step is possible in the code, it is a bug.
Report it with the path in the code's words. Do not weaken the rule or the
model to make it pass. If a step is impossible in the code (the code holds a
lock the model does not, or emits an event the model forgets), the model is
wrong: fix the action, re-run, and say what you changed.

## When a change is intended

1. Change the actions that mirror the changed code, keeping one action per
   indivisible code step, and update the tables.
2. Prove the rule you touched can still fail. Break that code path in the model
   on purpose, run `check.sh --only <Model>`, see it report the break, then undo it.
   The breaks below were each seen to fail their rule. A break that gives a count of steps or states was first tried
   on the models from before the move to Rust, and the count may differ a little now. The five modules
   `session_turns.rs`, `restart_wake.rs`, `stop_mark.rs`, `lead_notices.rs` and `old_harness.rs`
   were each broken again after the move to Rust: under "The rest", the entries down to `SenderTold`, and every
   `SessionTurns` entry after them. So was `AgyTurns.RestartKeeps`. The other entries under "The rest" were not tried again there. Each `SessionTurns` and `LeadNotices` break fails the same rules with
   and without `--every-value`.
   These were planted in the Rust files of `CodexTurns`, `CutReply`, `FailedStart`, `HeldReads` and `StartCrashes`
   ("stuck" is a state with no step left, which fails the whole config):
   - `StartCrashes`: the card one crash late (`StopShown`); the exit does not detach the desktop (stuck); the send
     counts as delivered (`MessageKept`); the first delivery is not noted (`NoDoubleSend`).
   - `FailedStart`: the conversation id stored at the launch (`NeverAlone`); a wake kept while a harness runs (stuck);
     startup stores the prompt again (`PromptOnce`).
   - `CodexTurns`: a refused start sends no `TurnDone` (`TurnProgress`, `InterruptSafe`, `NoLostAgentMessage`); the relay never
     sends a dropped message again (stuck); a cut for what codex was already steered (`NowAnswered`); a stop that
     leaves the restart on (`RestartWanted`).
   - `CutReply`: a stopping server reads nothing more (stuck); a stop that saves nothing (`StopLosesNothing`); codex's
     silent turn told by an `Init` (`LaterTurnsStay`); a turn's end that keeps the pieces (`NoneLeftOver`); a save that
     drops earlier pieces (`PiecesJoin`).
   - `HeldReads`: a revive that ignores a person's stop (`StoppedStaysDown`); a read that releases nothing (`ReadOnce`); a
     waiting sender never refused as the server stops (stuck).

   The rest:
   - `SessionTurns-contextexit.NoStaleContext` and `FailedAskLetsGo`: a compaction leaves
     `meter.outdated` alone.
   - `SessionTurns` with a send now and no ask, `NoDoubleSend`: `relaunched` hands chips back too.
   - `WakeBounded`: `StoreEcho` counts the wake, not `WakerWake`.
   - `StopMark.StopRemembered`: a restart registers no hook for a stop the log holds.
   - `LeadNotices.NoLostNotice` and `LiveNeverDropped`: `SwitchFail` leaves the rows with the
     successor, or `Die` drops them.
   - `LeadNotices.NoDoubleDelivery`: `resend`, `late_send` or `is_open_for` ignores `handed` (each alone
     is enough, so all three claims are needed), or `TakeIn` keeps the row.
   - `LeadNotices.NothingStranded`: `SwitchFail`, or a refused `resend`, starts no tries.
   - `LeadNotices.DroppedOnlyAfterSend`: `resend` marks a refused notice as resent.
   - `LeadNotices.DroppedOnlyWhenStale`: `DropStale` takes a notice that is not stale.
   - `LeadNotices.NothingStuck`: `Resend` never runs, or `RecoverLate` doesn't.
   - `StopMark.HookAnswered`: the driver answers the hook only while a stop stands.
     `StopMark.NoFalseReminder`: a prompt with a new instruction does not end the stop.
   - A state with no step left, which fails the whole config: `SessionTurns` whose driver never reads
     `Eof`; `RestartWake` whose exit is never stored; `OldHarness` with no `GivesUp` and no
     `RelayEnds`.
   - `SessionTurns.SenderTold`: `server_exited` leaves the row of a sender who can be told.
   - `OldHarness.OneHarness`: `Gone` counts a harness that was only told to end.
   - `NoDoubleSend`: `Relay` leaves the chip in place on its echo (the
     `settle_delivered` call gone), so an exit hands back a message claude
     already took in.
   - `TurnProgress`: `Relay` closes `in_turn` only on `exited`, not `TurnDone`
     (`close_turn` dropped for `TurnDone`).
   - `NoSkippedSeq`, `ClientsConverge`: `Forward`'s replay starts at
     `queued + 1` (an `attach_after` off by one), or `Receive`'s flush applies
     the own item without the held queue (`apply_held` skipped), or `Receive`
     skips at `row <= self.applied` (`route`'s skip, sync.rs:405). That last break fails
     `SessionSync.ReopenShowsTurn` too.
   - `SessionTurns.AskClosesOnAnswer`: `DriverRead` leaves `bus` alone on a
     `cancel` line (the code after #520): a remote allow's card stays open
     while its tool runs.
   - `SessionTurns.ResolvedOnce`: `DriverRead` emits `resolved` on every
     `cancel`, held or not: an ask answered here and elsewhere at once is
     resolved twice.
   - `SessionSync.NoLostEvent`: `Retire` without `!self.harness` (the sender count
     ignored): the relay sends into a retired actor.
   - `SessionSync.NoSkippedSeq`, `ClientsConverge`: `Reopen` replays from
     `applied + 1` (an `attach_from` that skips the row after the cursor).
   - `SessionSync.ReopenShowsTurn`: `Reopen` leaves `shows_working` false (the
     desktop before `turn_started_at`, whose restore cleared `streaming`): a
     turn opens, the view folds it, the tab closes and reopens with nothing to
     replay, and the view shows idle while the actor's turn runs.
   - `SessionTurns.NoLostUserMessage`: `ClientRestart` sets every chip to
     `Chip::None` (the desktop before it kept unsent messages across a reload).
   - `CodexTurns.NoLostAgentMessage`: `AgentHold` only reports a late row and
     never sends it to a relaunched driver: 7 steps, an agent passes
     `require_live`, codex exits, the driver reads eof, the relay drops the
     driver, you resume (its resend finds no row), the send records its row,
     the relaunch is relayed; a message with no sender stays held in a live,
     quiet session.
   - `CodexTurns.SenderTold`: `AgentHold` keeps a late row held instead of
     reporting it (the code before `recover_late_hold`): 5 steps, an agent
     passes `require_live`, codex exits, the driver reads eof, the relay
     reports and drops the driver, the send records its row.
   - `NoWakeWhenArchived`: `WakerWake` launches without the `!archived`
     test (`hold_unarchived` gone).
   - `RestartWake.NoWakeWhenPersonStopped`: `WakerWake` launches without the
     `!person_stopped` test, with or without it moved to `WakerCheck` (5 steps).
   - `AskResolution`, `InterruptSafe`: `DriverRead` leaves `pending` alone on
     a `cancel` line (the code before #520). Both fail on an 18-step path
     ending in a reload.
   - `SessionTurns.NoLostAgentMessage`: `Relay` lets go of a held message on its echo, not once
     claude has read it.
   - `NoLostAgentMessage`: `Relay` forgets the held messages on `exited`
     without telling their senders (a 5-step path: claude exits, an agent
     sends into the window before the relay drops the driver); or
     `ClientResume` resends nothing and keeps them held (`held::resend`
     gone).
   - `NoLostUserMessage`: `ClientSend`'s direct send keeps no chip (`Chip::None`
     instead of `Chip::Unechoed`, `deliver_message` before the fix): a 6-step
     held-echo path ending in claude's exit.
   - `NoDoubleSend`: `Relay` hands `Chip::Unechoed` back on `relaunched`
     too: a direct send right after a resume is handed back by the resume's
     own `relaunched` and sent again (20 steps).
   - `CodexTurns.NoLostUserMessage`: the same `Chip::None` for a direct send in
     `ClientSend`: the 4-step exit window.
   - `SessionTurns-now.NowAnswered`: `DriverNow` writes a plain interrupt: claude
     takes the message in, and the interrupt cuts its answer.
   - `SessionTurns-now.OneUnread`: `echo_or_hold` echoes at once while `heard` is
     `Nothing`, and `send` writes: two messages, both echoed, neither read.
   - `SessionTurns-now.TurnProgress`: `DriverRead` leaves `heard` at `Nothing` on an
     `init`: claude opens a turn of its own, and a message sent then is never written.
   - `CodexTurns-now.RestartWanted`: `Interrupt` and `ClientWithdraw` leave
     `restarts` alone (the code before this change): Enter, a send now, Stop.
   - `CodexTurns-now.NoDoubleSend`: a send now's restart also declines the messages
     it carries: the desktop sends each again.
   - `OpenCodeTurns-now.NowAnswered`: `ClientNow` posts the cut after the prompt:
     the run reads the message and the cut ends it.
   - `SessionTurns-now.NoDoubleSend`: `Relay` hands `Chip::Delivered` back on
     `relaunched` too (the desktop before this change): the exit already did, so one
     sent to the new process in between goes twice.
   - `WakeBounded`: `WakerWake` leaves `wakes` alone and `StoreEcho` counts
     it instead (`unanswered_restart_wakes` over stored rows, the code before the
     fix).
   - `SessionTurns.AskVisible`: `Relay` closes every open card on any tool
     result (closing by name instead of by `tool_use_id`).
   - `SessionTurns-context.ContextFollows`: `measure` never sets `meter.again` (a call heard while a request
     is out is forgotten), or `Relay` asks on `usage` only, not on `TurnDone`.
   - `SessionTurns-context.NoStaleContext`: `Relay` leaves `meter.outdated` alone on a compaction.
   - `SessionTurns-context.OneContextRead`: `measure` asks whatever is in flight
     (this breaks `ContextFollows` too).
   - `SessionTurns-contextexit.FailedAskLetsGo`: `ContextTimesOut` settles with the answer held, `Relay`
     keeps it across an exit that owes one, or `measure` keeps it when stdin is shut.
   - `SessionTurns.InterruptHonored`: `Interrupt` writes its line ahead of
     the messages already in the pipe.
   - `CodexTurns.AskResolution`: `DriverRead` ignores `Line::RequestResolved` (the
     code before the fix): a 15-step path, an agent's message, codex asks,
     stop, the desktop keeps the ask after `TurnDone`.
   - `CodexTurns.AskVisible`: `Relay` closes the newest open card on any
     tool result (by name, the code before the fix): 11 steps, a Bash call
     that asked nothing finishes while another waits on its approval.
   - `CodexTurns.InterruptHonored`: `Interrupt` sends on any turn id it
     knows (`requested_turn` too) and waits only when it knows none (the
     first fix): 6 steps, an agent's message, codex answers the
     `turn/start`, the task stores the id, stop, codex refuses the
     interrupt before `turn/started`.
   - `CodexTurns.TurnProgress`, `InterruptSafe`: the `turn/start` task as a
     step of its own again (storing the response's id at any
     later point, the code before the fix): 11 and 12 steps.
   - `CodexTurns.NoDoubleSend`: codex keeps an uncommitted steer across the
     end of its turn and commits it later, while the driver declines it.
   - `CodexTurns.NoLostAgentMessage`: `Relay` never fills `resend_due`
     (`send_dropped` gone), a 14-step path where codex ends the turn
     without committing the agent's steer.
   - `NoLostAgentMessage`, on `CodexTurns` with both messages in `commands`:
     `send_to_driver` declines a command sent mid-turn without the
     `declined_message` event: 12 steps, the agent's `/compact` reaches a
     driver that knows of the composer's turn and is never resent.
   - `CodexTurns-compact.NoLostAgentMessage`: a refused steer's task takes
     the echo without sending `declined_message`, so the agent's message
     steered into the composer's compaction (`NonSteerableTurnKind`) is
     never resent: 14 steps.
   - `CodexTurns-compact.InterruptHonored`: an accepted `{}` sets no `unnamed_turn_started`
     (the driver before finding 33's fix): 4 steps.
   - `PtyResume.NoResumeOfIdle`: `PassLaunch`'s reopen branch calls `launch_with_a_nudge`
     (`relaunch` sending the restart nudge for
     `ResumeCause::Reopen`): the startup pass sets an idle agent to work.
   - `PtyResume.ExitedStaysDown`: `PassRecheck` drops `!self.exited` (`resume_pty`
     before #541, whose `restart_skip` read no `exited` flag): the pass reads
     the row, a spawner's message resumes it, it exits on its own, and the
     pass relaunches it.
   - `PtyResume-rolledback.NothingHangs`: `takes_the_terminal_first` answers no (`launch_agent`
     before finding 51's fix). It fails nothing else, with and without `--every-value`.
   - `PtyResume-rolledback.NoDoubleResume`, `NoResumeOfIdle` and `ExitedStaysDown`: `hold_for_the_row`
     never refuses (`relaunch` before finding 52's fix). It fails these three, with and without `--every-value`.
   - `PtyResume.NoDoubleResume`: `PassRecheck` drops `processes == 0` for a reopen
     (`resume_pty` without its `Resumed::Live` check): a person's Restart
     relaunches the idle agent while the pass waits on the lock, and the
     pass's reopen launches a second process on the conversation.
   - `OpenCodeTurns-stop.NoLostUserMessage`: a run's end steers nothing again
     (the driver before finding 21): 8 steps.
   - Finding 37's fixes, each undone on a small config: a stored end read as
     interrupted whatever it says (`-gap`, `EndIsItsRuns`, 8 steps); a lone end
     with nothing shown (`-twogaps`, `EndClosesSomething`, 5); an owed end with
     nothing shown (`-gap`, the same rule, 26); no `stop_found_no_run` after a stop's
     read-back (`-stop`, `StopSettles`, 29); an ask once closed never listed
     again (`-gap`, `AskVisible`, 17); a stale ask opened (`-stop`,
     `TurnProgress`, 21); a covered start believed (`-gap`, `TurnProgress`, 20);
     `active` believed past the bound (`-moved`, `EndIsItsRuns`, 11); the event
     of an end already shown ending a turn (`-moved`, `ReplyBeforeEnd`, 14); an
     unanswered prompt taken for withdrawn (`-gap`, `NoDoubleSend`, 17).
   - Finding 39: `Post::Wake` answered 409 (`OcPost`'s `wake` does nothing) fails
     `NoLostUserMessage` and `NoLostAgentMessage` on `-gap` in 10 states, and a wake sent only for
     messages whose prompt was answered, both in 8.
   - Finding 40, on `-command` with no stop, subagent wake or failed run: a read-back that adopts no command fails
     `TurnProgress` in 15 states, and one that takes a command it cannot name for withdrawn
     `NoDoubleSend` in 19. With a stop, one that does not look the command up in the inbox fails
     `InterruptHonored` in 12.
   - Finding 43: a wake that picks the newest message the driver knows, in its own order: `-commandmoved` with no ask fails
     `NothingParked` in 22 states, and `-three` in 30.
   - Finding 44, on `RewindsLive`: `rewound` left as it was fails `LetGoStays`. `owes_words` counting any
     `unopened` fails `LaterTurnsStay` in 11 states; `rewound` set to `owes_words` alone, `LetGoStays` in 7;
     without its codex line, its claude line or `!carried_out`, `LetGoStays` in 6.
   - Finding 45, on `-takeback`: `left_to_run` without `taking` and `holds_wakes` always false fails `WakeLeavesTaken` in 11
     states; `holds_wakes` always false alone fails it in 11 and `NothingParked` in 20; a `TakeEnds` that wakes nothing
     fails `NothingParked` in 15. On `-takecommand` the three fail in 13, 13 and 17, and a `TakeEnds` that wakes only
     while not `executing` fails `NothingParked` in 28.
   - Finding 42: `stop_found_no_run` ends only an open turn: `-stop` fails `NoLostAgentMessage` in 26 states.
   - Finding 41, on `CutReply` before it had turns: `Settles` in two transactions fails `ReplyOnce` in 10 states; a reply's end that
     leaves its pieces `NoneLeftOver` in 9, `ReplyOnce` in 12 and `SavedIsKept` in 16; an exit that stores nothing
     `SavedIsKept` in 8; a stop that saves nothing `StopLosesNothing` in 7; each piece holding the
     whole text so far `SavedIsKept` in 10.
   - Finding 56, on `ParkedSends`: a held message put in front of the first waiting chip, one sent past an older one that waits, is
     parked or was refused early, a flush or a `hand_over` that ignores parked ones, `resolve` in the order they were parked, and
     `deliver_message` adding at the end each fail `InTypedOrder`; a flush slot never freed fails `GoesOn`; a parked message dropped fails `TypeOK`.
   - Findings 23, 29 and 30 were found on `OpenCodeTurns` (the main config,
     which has the subagent wake and the lost event together) and are not
     re-broken here: the main config is too large to search again for each break.
   - `OpenCodeTurns-stop.InterruptHonored`, with one subagent wake: `Interrupt`
     stops the run before it withdraws the messages (finding 25): 8 steps.
   - `OpenCodeTurns-stop.NoDoubleSend`, with one lost event: the read-back
     takes a message whose prompt OpenCode has not answered for withdrawn
     (finding 27): 16 steps.
   - `OpenCodeTurns-stop.AskVisible`, with one lost event and no stop: the
     read-back passes on no ask it finds: 9 steps.
   - `OpenCodeTurns-stop.AskResolution`: a run's end drops none of the asks
     the driver holds: 17 steps.
   - `OpenCodeTurns-stop.TurnProgress`: a turn whose last message is withdrawn
     while a run is going leaves that run inside no turn (finding 28's
     lone end): 17 steps.
   - `OpenCodeTurns-stop.NoLostAgentMessage`, with two failed runs and no
     stop: no owed end (finding 22, through finding 24's hand-back): 24 steps.
   - `AgyTurns.NoDoubleSend`: `DriverRead`'s `PromptError` arm resends any
     `-32603` internal error when not stopped, no ask pending and `stdin_open`
     (ignoring error kind and `echoed`): 5 steps (depth 6), a running prompt
     fails with a generic internal error, the driver resends it, and `agy`
     takes the message a second time.
   - `AgyTurns.TurnProgress`, `AgyTurns.InterruptSafe`: `DriverRead`'s
     `PromptError` arm declines a stopped prompt without calling `finish_turn`:
     7 steps (depth 8; also `AskResolution` in 11 steps, `NoLostAgentMessage`
     in 14 and `NoDoubleSend` in 15), leaving `in_turn` and `streaming` set
     once quiet.
   - `AgyTurns.TurnProgress`, `AgyTurns.InterruptSafe`: `Interrupt` and
     `finish_turn` leave `held_back` un-declined when stopped: 15 steps
     (depth 16), stranding a steer queued behind an ask once the stopped turn
     ends.
   - `AgyTurns.NoEarlyTurnEnd`: `DriverRead`'s `PromptDone` arm skips the
     superseded head check (the test that the answer is `end_turn`, that more than one
     prompt is active and that the answered one is the first): 6 steps (depth 7), a
     steer arrives while a prompt runs, `agy` answers the first prompt
     `end_turn`, and the driver emits `TurnDone` while the second prompt is
     still active.
   - `AgyTurns.OwedSettles`: `DriverRead`'s `eof` arm leaves `owed_echoes` as it was
     and sends no owed echoes: 8 steps (depth 9; also `NoDoubleSend` in 12). `eof`
     declining them instead fails `NoDoubleSend` in 13: agy exits as it writes, and
     the message it had taken in is sent again.
   - `AgyTurns-stops.StoppedStaysStopped`: `send_prompt` never attaches the note:
     7 states. `send` and `flush` ignore `has_unread_note`: 15, agy refuses the
     prompt that carried the note and takes the one behind it. `settle` gives a
     refused prompt's note up: 17. `ClientResume` starts with no debt: 10. An own
     command settles the debt: 12.
   - `AgyTurns`, with `eof` ending a stopped turn `cancelled` before `exited`, as PR #649 first
     did: `EndedStaysEnded` in 10 states, `RestartKeeps` in 11 and `NoDoubleSend` in 19, the
     desktop and the relay taking it for agy's own end while another client ends or restarts it.
   - `AgyTurns.StoppedStaysStopped`: `store_stop` stores no Stop, or only the open turn and no prompt
     whose row is still to come: 12 states. Only the last prompt agy holds: 16.
   - `AgyTurns-late.StoppedStaysStopped`: `relaunch` starts a new stop log and no debt, or takes the debt
     and leaves none owed in the log for the next relaunch.
   - `AgyTurns.RestartKeeps`: `relaunch` gives up every held message instead of sending it again.
   - `AgyTurns-stops.NoteOncePerCut`: `settle` ignores `covered`: 12 states, the
     late `cancelled` of a stop already covered owes a second note.
   - `AgyTurns-stops.TurnProgress`: `finish_turn` leaves a message held behind an
     unread note where it is: 14 states.
   - `AgyTurns-stops.NoDoubleSend`: `Relay` hands `Chip::Delivered` chips back on
     `relaunched` too, as this model did until the desktop's rule was copied here.
3. Run `check.sh`. Update `expected.txt` only for a rule whose verdict the
   change was meant to move, and say so in the PR.
4. Move the sync commit (the hash in the `verify diff` command above and below)
   forward only after you have read the covered code at the new commit and
   confirmed the models describe it. The Rust commit moves the same way, for
   the GPUI client's files.

Last confirmed against: `6a4d09c34ffb5173294a34c6acb40f27ae031641`, the server side and the GPUI
client's desktop side alike.
