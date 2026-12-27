---
name: verify-pty-hook-fold
description: Model-check, with TLA+, how the server folds a hooked PTY agent's (claude, codex or opencode) hook signals into its state and its stored row. It shows asking exactly while an ask is open, settles Idle after Stop, Interrupt or a cancelled ask, never reads Working at rest, pastes its first prompt, keeps a new session's data apart from the last one's, and its stored row says what the live agent shows, so a restart resumes the turn it cut, in its own conversation, and an open tab's agent comes back after a server stop or crash, once, in the conversation it was in, while a closed tab's stays down. Use before merging a change to agent_control/pty_agents.rs (apply, fold, fold_turn, asking, settles, unprompt, answered, startup_prompt, note_input, settle, publish, emit, save_entry, next_saved, PtyStore, report_status, read_rollout, read_claude_tasks, thread_started, register, release, server_stopping, hold_permission, decide, remote_turn_ended), permission_holds.rs (holds, settle), mod.rs's hold_permission, codex_remote.rs's thread/started, tokenUsage, turn/completed and approvals (notified, replaced_by, requested, hold, serverRequest/resolved), approval_resolved, watch_codex_tui, watch_claude_startup, before_first_turn, tui_up, pty_controls.rs codex_ready and codex_dialog, store/pty_agents.rs (sync_pty_agent, upsert_pty_agent), resume.rs (restart_skip, relaunch, resumable, resume_after_restart, resume_pty, ResumeCause), terminals.rs's seed from the stored row or the transcript, supersede, session_exists, close and end_agent, engines.rs checks_session_on_disk, the desktop's PTY Restart (hyprlayer-desktop terminal/view stream.rs relaunch, hands_over, retire; agent.rs follow_agent, reconcile_agent, follow_session; session_extras/pty.rs restart; tabs/tree.rs TabSpec.session), spawn.rs's first_prompt, prompts.rs's answer_screen and answer_held, claude_tasks.rs, rollout.rs, the hook side (hook.rs run_hook, hold and trim_opencode, report_agent_signal, inject.rs CLAUDE_HOOK_EVENTS and CODEX_HOOK_EVENTS, opencode_plugin.js report, hold and settle). Also use whenever a PTY agent stays asking, Working at rest, Idle mid-turn, never gets its first prompt, shows another session's reply, tasks or context, or a restart resumes the wrong turn or conversation, leaves an open tab at "[agent exited]", or runs two agents on one conversation, or a codex or claude reads idle under its folder-trust or another startup dialog, or a Restart after a desktop or server restart starts a fresh conversation or blanks the reply.
---

# Verify the PTY hook fold

Three TLA+ models, each checked by TLC over every interleaving of its steps, up
to the bounds in its `.cfg`. They model one server-launched PTY agent, claude
or codex, whose hooks report to the server over one short connection each
(`hook.rs` `run_hook`). `PtyAskFold` also models opencode, whose hooks come from
hyprlayer's plugin in the server its TUI runs (`opencode_plugin.js`, loaded
with `--standalone`): the plugin runs `<ctl> hook opencode` once per event it
forwards, one at a time, and `trim_opencode` makes each into claude's hook. They check what the server makes of those reports.

- `PtyAskFold.tla` covers the turn and its asks. It models the agent process
  (its startup prompt, session start, turns, tool calls, permission asks,
  AskUserQuestion, Stop, Esc and declines) and the hooks it sends. On the
  server it models `apply` and `fold`, the asks per tool (`Entry.asks`),
  `note_input` and `settle` (which run only where the server reads a screen:
  claude's and an embedded codex's), `first_prompt`'s loop (`startup_prompt`,
  the paste), a spawner's answer: through the screen (`answer_screen` →
  `answered`) or, for a permission ask a hook or the app-server holds,
  through the hold (`answer_held`: `decide`, then `answered`), and for codex
  the screen watch that reads its composer and the startup dialogs it draws
  over it (`watch_codex_tui`). It also models a codex app-server's
  `turn/completed`, which idles the turn it names 5 s later if no hook ended
  it (`remote_turn_ended`), and opencode's plugin reporting a Stop of its own once
  its session is idle (`hyprlayer.idle`).
- `PtySessionRow.tla` covers sessions and the stored row. It models `/clear`
  or `/new` starting a new session, the per-session data (last reply, task
  list, context, session id) with the late transcript reads and statusLine
  reports that set them, `save_entry`/`next_saved` and the `PtyStore` writer,
  `sync_pty_agent`, a server stop or crash, and the restart resume
  (`restart_skip`, `relaunch`, the entry seeded from the row, the owed nudge).
  For codex it models its app-server's `thread/started`, which starts `/new`'s
  session (`thread_started`), and its `tokenUsage` context.
- `PtyReopen.tla` covers one agent's tab across a server stop or crash and
  the tab's Restart. It models the server bringing back every stored agent
  (`resume_after_restart` → `resume_pty` under the terminal's resume lock →
  `relaunch`), the desktop's Restart launching the conversation again in a
  new terminal (`stream.rs` `relaunch`), that launch replacing the stored
  agent holding the conversation (`terminals.rs` `supersede`, under the same
  lock), `/clear`, and a person closing the tab (`close`). It also models the
  agent exiting on its own (`release` keeps its row, marked `exited`), an
  adopted tab (an agent another agent spawned) whose Restart relaunches it in
  place on the server (`restart_pty_agent`), the desktop restarting
  with its tabs (`TabSpec`), an engine whose conversations the server's disk
  check can't find (opencode), and a Restart resuming a conversation no row
  holds. The hook fold and the row writer are `PtySessionRow`'s; here the row
  follows the agent at once.

Each model runs in several configs, one `.cfg` each:

| Config | What it is |
|---|---|
| `-claude`, `-codex` | The code, hooks folded in the order the agent sent them. This is the normal case: claude and codex wait for each hook command, and the command waits for the server's reply. `PtySessionRow`'s codex configs run codex with its app-server (`Remote`), as on Linux and macOS. |
| `-codex-embedded` | codex with no app-server (Windows, or a socket path over `MAX_SOCKET_PATH`): in `PtySessionRow` its context from rollout reads (finding 9) and its resume seen up off the screen; in `PtyAskFold` its answered approval read off the screen (finding 10). `PtyAskFold`'s other codex configs run it with its app-server (`Remote`). |
| `-codex-dialog`, `-codex-dialog-embedded`, `-codex-dialog-prompt` | `PtyAskFold`: codex 0.174 drawing its composer and then a startup dialog over it (`CodexDialog`: folder trust, hook review), with its app-server or embedded and no first prompt (`Prompted = FALSE`, a tab the person opened), and embedded with one. The server's screen watch (`WatchPoll`) runs until codex's first hook. |
| `-claude-trust` | `PtyAskFold`: claude on its folder-trust prompt with no first prompt (`Prompted = FALSE`) and no spawner to answer it, the tab the person opened. The server's screen watch (`WatchPoll`) runs until claude's first hook (finding 22). |
| `-codex-decline` | `PtyAskFold`: codex going on with the turn after a declined call. codex 0.174 doesn't (finding 3, expected); this config is the probe for one that does, and its app-server's `serverRequest/resolved` now closes that ask too. |
| `-claude-crash` | `PtySessionRow`: a restart may also be a crash, which loses the writer's queue. |
| `-opencode` | `PtyAskFold`: opencode 2.5.1 through the plugin, with parallel calls as it runs them. It sends its plugin's ready at boot (`SessionStart`), a session's `SessionStart` with its first prompt, a reply when an ask is allowed (`PostToolUse` naming the ask) and, on a decline, the reply, the call's failure and `Interrupt`. A question is a form, folded as claude's AskUserQuestion. |
| `-claude-async`, `-codex-async`, `-opencode-async` | Hooks folded in any order, and parallel tool calls. That happens when a hook's report outlives `REPORT_BUDGET` (500 ms, hook.rs:20; opencode's `PLUGIN_REPORT_BUDGET`, 4 s, :22): the hook exits, the agent goes on, and the server may fold it later, behind newer hooks on other connections. |
| `-claude-fixed` | `PtySessionRow` with crashes and `Fixed = TRUE`: finding 7's suggested crash-safe turn flag. Every rule passes, so the crash failures are not artifacts of the model. |
| `PtyReopen` | The code: the resume lock (`Locked`), the tab following its agent's session (`Follows`), a Restart of a named conversation handing the old PTY over (`HandOver`), idle agents brought back (`IdleStays = FALSE`), the tab keeping its session across a desktop restart (`TabKeeps`), and a launch resuming a conversation no row holds taking its transcript's reply (`ReadsTranscript`), for an engine the server checks on disk (`Unseen = FALSE`). |
| `PtyReopen-opencode` | The code for an engine the server can't check on disk (`Unseen`), which the relaunch resumes as its row names it (`RowResumes`). |
| `PtyReopen-main` | Main before findings 12-14 and 18-20 were fixed (`Follows`, `HandOver`, `TabKeeps`, `RowResumes`, `ReadsTranscript` FALSE, `IdleStays` TRUE): it fails as the live checks did. |
| `PtyReopen-tab-forgets`, `-unseen-fresh`, `-no-transcript` | The code with one of findings 18, 19 or 20 put back. |
| `PtyReopen-launch-session`, `-close-first`, `-idle-stays` | The code with one of findings 12, 13 or 14 put back. |
| `PtyReopen-unlocked` | The code without the resume lock: the server's relaunch and the tab's Restart race (finding 15). |
| `PtyReopen-adopted` | The code for an adopted tab (`Adopted`): an agent another agent spawned, whose Restart the server runs in place. An agent that exits on its own keeps its row (`ExitKeeps`), a restarted server leaves it down (`SkipsExited`), and the tab's Restart reaches the server once the agent is listed nowhere (`Reaches`). |
| `PtyReopen-adopted-drops`, `-adopted-main`, `-exit-reopens` | Finding 23: `release` dropping the exited row (`ExitKeeps = FALSE`), that with the silent click too (`Reaches = FALSE`, main before the fix), and a kept row the restarted server does not skip (`SkipsExited = FALSE`). `PtyReopen-main` and `-no-transcript` keep `ExitKeeps = FALSE`, as before the fix. |

## The rules

| Rule | In one sentence | The harm when it breaks |
|---|---|---|
| `PtyAskFold.AskingIffAsk` | Once every hook has landed, the agent shows asking exactly while one of its calls has an ask open. | A spawner, the Lead or the person waits on an ask that isn't there, or misses one that is. |
| `PtyAskFold.IdleAfterStop` | At its input box with no turn running, it reads Idle, never Working or asking. | The agent looks busy forever; waits time out and nothing pastes into it. |
| `PtyAskFold.BusyWhileTurn` | While a turn runs it never reads Idle. | Something pastes into, or reports done, an agent mid-turn. |
| `PtyAskFold.AnsweredNotAsking` | Once a call's ask was allowed and the call runs on, with nothing left to fold, it doesn't read asking. | A person allows a long command and the tab, the Lead and every wait still see the agent asking until the command ends. |
| `PtyAskFold.StartupDialogAsks` | Once settled, a startup dialog on screen (codex's folder trust or hook review) reads asking. | The tab and the board read idle over a dialog only the person can answer, and a spawner's wait sees it ready. |
| `PtyAskFold.AnsweredDialogIdles` | A codex back at its composer before its first turn, any dialog answered, reads Idle. | The tab reads needs-you, or starting, after the person answered the dialog. |
| `PtyAskFold.FirstPromptLands` | A launch's first prompt (a spawn's task, a restart nudge) is pasted once the agent is at its input box. | A spawned agent never gets its task. |
| `PtySessionRow.SessionDataFresh` | Once everything in flight has landed, its session id, last reply, task list and context all come from the session it is in. | The tab shows the last conversation's reply, tasks or context after `/clear`. |
| `PtySessionRow.RowMatchesLive` | Once the writer is idle too, the stored row says what the live agent shows. | A restart, or the stopped-agents list, shows what the agent no longer shows. |
| `PtySessionRow.ResumeMatchesCut` | A restart resumes the agent exactly when the stop or crash cut a turn the server knew was running. | A cut turn stays dead, or a finished one gets a "carry on" nudge. |
| `PtySessionRow.ResumesItsConversation` | A restart resumes the conversation the agent was last in. | The agent resumes an older conversation than the one it was in. |
| `PtySessionRow.ResumeSettles` | A resumed agent at rest, its TUI up, doesn't read Starting. | The tab reads "starting" until the person's next prompt, and a spawner's waits never see it ready. |
| `PtySessionRow.LaunchSettles` | Any launch at rest, its TUI up, doesn't read Starting. | A new codex tab reads "starting" until its first prompt. |
| `PtyReopen.OneAgent` | One tab never has two agents running, whatever the server's resume and the tab's Restart do. | Two claudes or codexes write one conversation. |
| `PtyReopen.OpenTabsComeBack` | Once the server is back and nothing is in flight, an open tab runs its agent. | Every tab reads "[agent exited]" after a server restart. |
| `PtyReopen.ClosedStaysDown` | A closed tab's agent never comes back. | An agent the person closed runs on unseen. |
| `PtyReopen.ResumesItsConversation` | Every agent that runs is in the conversation the person last had it in. | A Restart after `/clear` resumes the conversation before it. |
| `PtyReopen.KeepsItsReply` | Once settled, a running agent shows its conversation's last reply. | A Restart blanks the tab's reply. |
| `PtyReopen.ExitedStaysDown` | An agent that exited on its own stays down until a Restart brings it back. | A server restart reopens an agent the person or its spawner saw quit. |
| `PtyReopen.RestartAnswers` | A Restart click always does something the person sees: the agent comes back, or the tab says why. | The person clicks Restart and nothing happens. |
| `PtyReopen.RestartResumes` | A Restart on an agent that exited on its own resumes it, rather than refusing. | A spawned agent that quit can't be brought back in its own tab and conversation. |
| `*.TypeOK` | The variables stay in their domains. | None, it only guards the model. |
| `PtyAskFold.NeverAnswered`, `PtySessionRow.NeverResumed`, `PtySessionRow.NeverReopened`, `PtyReopen.NeverBack` | Not rules. Each must FAIL, which shows the model reaches an answered ask, a restart resume, an idle agent's reopen, or an agent back after a restart, so the rules above can't pass for want of one. | A rule that passes because nothing reaches what it checks. |

"Once every hook has landed" (`Quiescent`) means no hook, read or report in
flight, no settle armed, no answer landing, and nothing left for
`first_prompt`'s loop to do. The agent's view lags its hooks by design, so
the rules hold only once those have been folded.

## Run it

From the repo root:

```sh
.claude/skills/verify-pty-hook-fold/check.sh
```

It runs TLC on the Linux test host (`HL_LINUX_HOST`) through
[`tlc.sh`](../tlc.sh), with 16 workers and a 24g heap. `TLC_HOST=local` runs it
on this machine, and `TLC_HOST=<host>` runs it on another Linux host. Only one
TLC job may run per host at a time across all agents, so check
`pgrep -af tla2tools` there first and wait for any run to finish. On a shared
dev machine, lower the load: `TLC_HOST=local TLC_WORKERS=4 TLC_HEAP=4g`. The
host needs `java` (11+) and `mise`. TLC 1.7.4 is installed through mise and
pinned by checksum (set `TLA2TOOLS=/path/tla2tools.jar` to skip mise). It
prints `PASS`/`FAIL` per rule and config, compares the list with
`expected.txt`, and exits non-zero when they differ. Logs go to a fresh
directory under `~/.cache/hyprlayer/tlc/`, never `/tmp`, which is a RAM-backed
tmpfs. `OUT=dir` picks the directory: each failing rule's TLC output is in
`$OUT/<Config>.<Rule>/tlc.out`. `check.sh PtyAskFold` runs one model and skips
the comparison. The whole check took 89 s with 4 workers and a 4g heap on a 32-core
Linux box. The largest config, `PtySessionRow-claude-async`, has 7.1 million
distinct states, and every other config has 2 million or fewer. `PtyReopen`'s
configs have about a thousand each.

**Read every result with the pstack `/statechart` skill.** Give it the spec
and the config's `.cfg`. It prints each broken rule as its shortest path in
plain words. Use that path in the report to the user, but take the verdict
from `check.sh`. TLC reports only the shortest path per rule and config. To
see another finding behind the same rule, narrow a scratch copy of the
`.cfg` as each finding below says.

## Known findings (the baseline in `expected.txt`)

Every path below was walked step by step against the code. None was
replayed in a running server.

Fixed (#402, #403, #404). The models now describe the fixed code, and these
rules pass in every config that runs them in order:

1. **Was a bug (claude): a spawner's `answer_prompt` on a startup prompt left
   the agent Working at rest, and its first prompt was never pasted.**
   `answered()` set `Working`, and `SessionStart` idles only from
   `Starting`/`Exited`. Now `answered(terminal_id, ask)` (pty_agents.rs:812)
   takes `entry.startup_prompt` and hands the agent back to `Starting`
   (`unprompt`), for `SessionStart` to idle. Was
   `PtyAskFold-claude.IdleAfterStop`, `.FirstPromptLands`.
2. **Was a bug (claude): `answered()` settled whatever ask was open when it
   ran.** `choose_on_screen` now captures the `entry.ask` it reads the
   prompt as (prompts.rs:442) and passes it on (:492), and `answered` does
   nothing once that ask has moved on. Was `PtyAskFold-claude.AskingIffAsk`.
3. **Expected: a declined codex call leaves the agent asking until `Stop`
   only if codex goes on with the turn.** While it asks, `PreToolUse` is
   ignored and only the asking tool's own `PostToolUse` ends the ask, and
   `settles` (:1863) is false for an ask without a screen. A live check on
   codex 0.174.0 (2026-12-11, `-a on-request -s read-only`, every
   `CODEX_HOOK_EVENTS` hook logged) showed that codex doesn't go on. Its only
   decline is "No, and tell Codex what to do differently (esc)". Taking it
   ends the turn ("Conversation interrupted") and fires `Interrupt`, which
   idles the agent, with no further tool call and no `Stop`. That is
   `PtyAskFold-codex`, which passes. `PtyAskFold-codex-decline.AskingIffAsk`
   is the probe for a codex that adds a "continue without running it"
   decline; it passes since finding 10's fix, as the app-server resolves a
   declined request as it does an allowed one. Run the same live check after
   raising `CODEX_HOOKS_MIN`. Since #514 a spawner answers a codex's
   approval through the app-server (`answer_held`), and its deny is the
   JSON-RPC `decline`, which goes on with the turn as this probe does.
4. **Was a bug (claude and codex): a new session kept the last session's
   `last_reply` in the stored row.** `next_saved` fell back to the stored
   reply, and `sync_pty_agent` kept it through `COALESCE`. Now `next_saved`
   takes it from the live agent (:1697), and the sync and the upsert write it
   as given (store/pty_agents.rs:187, :148). Was
   `PtySessionRow-claude.RowMatchesLive`, `-codex.RowMatchesLive`.
5. **Was a bug (claude, race): a statusLine report from before `/clear` that
   landed after the new `SessionStart` put the old session id back.** Now
   `report_status` drops a claude report naming another session than the
   hooks set (`stale_report`, pty_agents.rs:1666, :1229), unless that id was
   only fallback-captured. Was `PtySessionRow-claude.SessionDataFresh`,
   `.ResumesItsConversation`.
6. **Was a bug (codex, race): a rollout read of the old session that finished
   after the new `SessionStart` put the old context back.** `read_rollout`
   now carries the session it was started for and lands only while the agent
   is still in it (:1335), as `read_claude_tasks` does (:1372). Was
   `PtySessionRow-codex.SessionDataFresh`.
With a crash (`-claude-crash`):

7. **Expected, a crash window: a crash loses the writes still queued for
   `PtyStore`'s thread** (:1743-1801, sent from `save_entry` :1576). A turn
   whose `UserPromptSubmit` was folded but not yet written stays exited
   after the restart. A `Stop` not yet written resumes a finished turn with
   "carry on", bounded by `MAX_PTY_RESUMES`. A queued `/clear` resumes the
   old conversation. A graceful stop flushes (`server_stopping`, :361), so
   only a crash hits this, within the milliseconds the writer lags.
   `PtySessionRow-claude-crash.ResumeMatchesCut`, `.ResumesItsConversation`.

Hooks out of order (`-async`):

8. **Async only: the fold trusts arrival order.** No hook carries a sequence
   number, so a hook folded after a newer one overwrites it. A late
   `UserPromptSubmit`, `PreToolUse` or `PostToolUse` after `Stop` or an Esc
   leaves Working at rest, and the first prompt never pastes. A late
   `idle_prompt` Notification after the next prompt idles a running turn
   (:1993). A late `PermissionRequest`, `permission_prompt` Notification or
   `PreToolUse(AskUserQuestion)` after its call's `PostToolUse` leaves an
   ask nothing ends. A late hook from the old session after `SessionStart`
   used to bring back its reply or plan, and a claude hook from it started a
   transcript read tagged with the new session; now a hook naming a session
   the agent has left folds only its turn (`speaks_for`,
   `without_session_data`), and a read is tagged with the session its hook
   names. That closes `PtySessionRow-claude-async.SessionDataFresh`.
   `-codex-async.SessionDataFresh` still fails on a late first
   `SessionStart`: folded after `/new`'s `thread/started`, it puts the old
   session back, and nothing tells it from a real new session. Every other `-async` rule fails but `RowMatchesLive`: the row
   follows the live agent whatever order its hooks land in. This needs a
   hook to outlive its 500 ms budget, or parallel tool calls' hooks to race.

An allowed ask (`AnsweredNotAsking`):

10. **Was a bug (claude and codex): an allowed permission left the agent
    asking until the call's `PostToolUse`.** No hook reports an
    answered permission, so a long call (a 40 s `sleep`) read
    `AwaitingPermission` while claude showed "Running…". The person's Enter
    armed the settle, which waits for 2 s of quiet and gives up after 30 s of
    output, so it never saw the call run. Now output under claude's input box
    while an ask is open closes the ask (`settle`, pty_agents.rs:1458,
    `close_ask`, the hand-back `answered` uses). codex 0.174 has no hook
    between `PermissionRequest` and `PostToolUse` either, and an embedded
    codex writes no rollout line until the call ends (live check,
    2026-12-12). Its app-server does report the answer: every client gets the
    approval request (`item/commandExecution/requestApproval` and the
    `fileChange` and `permissions` ones) and, the moment the TUI answers it,
    `serverRequest/resolved` (8 s before the call's `item/completed` on a
    `sleep 8`). The remote keeps each request with the ask it arrived in
    (`requested`, `ask_of`), and its resolution closes that ask
    (`approval_resolved`): never a newer one, and of several the oldest. An
    embedded codex gets the claude treatment off its screen: the settle reads
    its composer (`codex_ready`, a `›` row under a rule, which an approval
    dialog replaces), so output under it with an ask open closes the ask.
    Was `PtyAskFold-codex.AnsweredNotAsking`, `-codex-decline.AnsweredNotAsking`;
    `-codex-embedded` checks the screen path.

No `SessionStart` at `/new` (`-codex-embedded`):

9. **Fixed for codex with its app-server (#417); accepted, embedded codex: after
   `/new` the agent kept the last session's id, reply, task list and
   context until the new session's first prompt.** codex 0.174 fires
   `SessionStart` only with a session's first prompt. The sync commit's
   model sent it at `/new`, so `-codex.SessionDataFresh` passed on a stale
   description. Now the app-server's `thread/started` for a thread in place
   of the one the remote follows (`replaced_by`, codex_remote.rs:129, :494)
   starts the session (`thread_started`, pty_agents.rs:1164), as the hook
   would. An embedded codex has no such signal. On a hooked codex 0.174 TUI
   (all eight hooks trusted, 2026-12-11) `/new` and `/clear` fire no hook
   at all, not even `SessionEnd`; the new thread's rollout file appears only
   with the next prompt, whose `SessionStart` carries the new id and heals
   the agent and its row. Until then the tab shows the old session's reply,
   tasks and context. The harm is display only: the row matches the live
   agent, so a restart resumes nothing wrong. Left as is by the Lead's call
   (a 9-state trace, `PtySessionRow-codex-embedded.SessionDataFresh`, an expected
   FAIL). The one signal left is the screen: the TUI redraws its header box
   at `/new`, which a screen watch could read; that is a possible later item.

A resumed codex sits at Starting (`ResumeSettles`):

11. **Was a bug (codex): a resumed codex read Starting until the person's
    next prompt.** codex fires
    `SessionStart` only with a prompt, and a resumed TUI's own
    `thread/started` names the thread the remote already follows, so
    `replaced_by` is false and nothing started its session. A restart or a
    tab's Restart left it "starting" for as long as nobody typed. Now the
    remote marks a resume launch (`CodexRemote::resume`, `resuming`), and
    once the TUI has that thread loaded (`subscribe_loaded`,
    `loaded_resume`) it calls `thread_started` with the same id: `Starting`
    goes `Idle` and nothing is cleared. An embedded codex has no such
    signal: no hook, and its resume writes nothing to the rollout file until
    the next prompt (live check, 2026-12-12). Its screen does: the server
    watches a resumed embedded codex's screen (`watch_codex_tui`) and,
    once its composer shows past any hook review or update prompt over it,
    `Starting` goes `Idle` (`tui_up`). Was
    `PtySessionRow-codex-embedded.ResumeSettles`.

A tab across a server restart and its Restart (`PtyReopen`; the live check of
`ad230052d`, failures 1, 3 and 4):

12. **Was a bug (desktop): a Restart after `/clear` and a server restart
    resumed the conversation before `/clear`.** The tab kept only the session
    its launch reported, and Restart (`pty.rs` `resuming`) borrowed the
    agent's newer session only from `list_pty_agents`, which lists live agents.
    Once the server restart killed it, the stopped agent was listed nowhere,
    so Restart resumed the launch session, and `supersede` (which matches on
    the conversation) missed the agent the server had brought back on the
    newer one: two agents (`PtyReopen-launch-session`). Now the tab follows
    every session its agent reports (`agent.rs` `follow_session`, from
    `follow_agent` and `reconcile_agent`) and Restart resumes that one.
13. **Was a bug (desktop and server): a Restart lost the conversation's reply
    and tasks.** The desktop closed the old PTY as it launched the new one,
    and `close` drops the row, so `supersede` found nothing to hand over; and
    `supersede` dropped what it found anyway. Now a Restart that resumes a
    named conversation leaves the old PTY in place until the new launch
    returns (`stream.rs` `hands_over`, `retire`, `launch_replacing`), and
    `supersede` hands the replaced row's title, reply, tasks and context to
    the new agent (`terminals.rs` `Superseded`). `PtyReopen-close-first`.
14. **Was a bug (server): an open tab's idle agent stayed down after a server
    stop or crash.** `resume_after_restart` brought back only a turn the stop
    cut (`restart_skip`'s `Skip::Idle`). A stop or crash closes no tab, and
    only an open tab keeps its row (`end_agent` drops a closed or killed
    agent's, `release` one that exited), so every idle row is an open tab.
    Now an idle row comes back as a person's Restart brings it
    (`ResumeCause::Reopen`): its own conversation, no nudge, no resume
    counted, with the bar's model, effort and mode. `PtyReopen-idle-stays`,
    and `PtySessionRow`'s `NeverReopened` FAILs to show the path is reached.
15. **Guarded: the server's relaunch and the tab's Restart race.** A person
    may click Restart while the restarted server brings the same agent back.
    `resume_pty` holds the terminal's resume lock from reading the row to the
    launch, and `supersede` takes it before replacing the agent, so one waits
    for the other and the later one replaces the earlier: one agent. Without
    the lock, both run (`PtyReopen-unlocked`). The tab may show
    "[agent exited]" for a moment before it follows the server's relaunch.

An opencode form beside a permission ask (`PtyAskFold-opencode`, run with
`Parallel = TRUE`):

16. **Was a bug (opencode): a permission ask while a question form was open
    dropped the form's ask.** `fold`'s `PermissionRequest` arm drops every
    AskUserQuestion ask when another call asks: claude and Antigravity send
    nothing when a question closes, so another call asking is the sign it
    did. opencode says when a form closes (`form.replied`, `form.cancelled`),
    and runs a question beside other calls, so the form stayed open while the
    agent read Working once the other call was allowed
    (`PtyAskFold-opencode.AskingIffAsk`, a 16-state trace). Now the arm keeps
    the question's ask for opencode, as the model's `Fold` does.

A new codex sits at Starting (`LaunchSettles`):

17. **Was a bug (codex): a new codex read Starting until its first prompt,
    though its composer was up.** codex 0.174 fires `SessionStart` only with
    a session's first prompt, and nothing else idled a launch: the app-server
    path reads the TUI's first `thread/started` as no new thread
    (`replaced_by`), and the embedded screen watch ran only on a resume. The
    server now watches every codex launch's screen but a resume over its
    app-server (`watch_codex_tui`), and once the composer shows `Starting`
    goes `Idle` (`tui_up`); a startup prompt the composer replaced is gone
    with it. The watch needed `codex_ready` to read the composer codex draws
    when the terminal reports its background, as the server's does from the
    desktop's theme: a shaded box with no rules (tmux, 2026-12-12), which
    the rule-only read missed, so finding 10's and 11's embedded screen
    paths missed it too. Was `PtySessionRow-codex.LaunchSettles` and
    `-codex-embedded.LaunchSettles`. A resume over its app-server is
    watched too, but only for codex's "open in another app" panel (another
    process holds the thread's writer lock): while it shows, the launch
    reads a startup prompt (needs-you), and `codex_ready` reads no composer
    under it; once `r` clears it, the remote re-subscribes for the loaded
    thread (`thread_started`), which idles it.

A new codex reads idle under its folder-trust dialog (`StartupDialogAsks`):

21. **Was a bug (codex): a codex tab opened on its "Trust this folder?"
    dialog read idle until the person answered it.** codex 0.174 draws its
    composer, then about 250 ms later the folder-trust prompt (or the hook
    review) in its place. Finding 17's watch idled the launch on that first
    composer (`tui_up`) and stopped watching, and `startup_prompt` raised a
    prompt only over `Starting`, so nothing read the dialog. With a first
    prompt, `first_prompt` then pasted into it, and its Enter would answer
    the dialog. Now the watch runs until codex's first hook
    (`before_first_turn`), reads a numbered choice in the composer's place
    as a startup prompt (`codex_dialog`), which may cover an `Idle` before
    any hook and goes back to it once answered, and the composer ends it;
    `first_prompt` waits a quiet spell before a codex paste. Proved on real
    codex 0.174 through the server, with its app-server and embedded:
    `Starting`, `Idle` at 0.4 s, `AwaitingPermission` at 0.65 s until the
    Enter, then `Idle`; main stayed `Idle` 12 s under the dialog. The model
    before the fix (`Watching` only while `Starting`, `Covers` only
    `Starting`) fails `StartupDialogAsks` in all three `-codex-dialog`
    configs. opencode 2.5.1 shows no startup dialog; claude's is finding 22.

22. **Was a bug (claude): a claude tab opened with no first prompt on its
    folder-trust prompt read `Starting` (an idle dot) until the person
    answered it.** claude 2.1.345 draws the prompt before its `SessionStart`
    hook, and only `first_prompt`'s loop read the screen, so a launch with a
    first prompt read asking and one without read nothing. Now
    `watch_claude_startup` runs until claude's first hook while no first
    prompt is owed, and reads `covered` or `folder_trust` as a startup prompt.
    Proved on real claude 2.1.345 through the server: `awaiting_permission`
    within 1 s of the launch, `starting` before the fix. The model before the
    fix (`Watching` only for codex) fails `StartupDialogAsks` in
    `-claude-trust`.

The GPUI feature map's spot check of `2d32b3520` (`PtyReopen`):

18. **Was a bug (desktop): after a desktop restart, Restart on a stopped PTY
    agent started a fresh conversation.** The provider session lived only in
    the terminal view (`TerminalView.session`), and the tab's saved spec kept
    just its terminal. A running agent's tab learns it again as it reattaches,
    but a stopped one is listed nowhere, so Restart launched with no session
    (`--session-id <new>`). Now
    the tab keeps every session its agent reports (`TabSpec.session`, written
    by `agent.rs` `follow_session`) and a reopened view starts from it.
    `PtyReopen-tab-forgets` fails `ResumesItsConversation`, and `OneAgent`
    too: a fresh Restart while the server still brings the old agent back
    replaces nothing.
19. **Was a bug (server): after a server restart, an opencode agent came back
    in a fresh conversation with no reply.** The server's relaunch resumed
    only a conversation `session_exists` found on disk, and it finds none for
    opencode (`_ => false`), so `relaunch` started it fresh and dropped its
    row's session and reply. The desktop's own Restart already resumed such
    an engine when its agent had started. Now `relaunch` resumes the row's
    session for an engine the server can't check (`resumable`,
    `engines::checks_session_on_disk`, which the desktop reads too). The
    same check looked for codex rollouts under `~/.codex` whatever
    `CODEX_HOME` said; it reads the runtime's `codex_home` now. A claude whose
    transcript is gone still starts fresh with no reply, as it should.
    `PtyReopen-unseen-fresh` fails `ResumesItsConversation`, and `OneAgent`
    too: the fresh relaunch moved the agent to a new id, so a Restart already
    in flight on the old one found no holder to supersede.
20. **Was a bug (server): a Restart resuming a conversation no row holds
    showed no reply.** An agent that exits on its own drops its row
    (`release`), so a later Restart's launch had nothing to take the reply
    from, and the tab showed none until the next turn. Now such a launch
    reads the reply its transcript ends on (`launch_agent` →
    `rebuild_last_reply`). Since #505 that covers every engine: claude's and
    antigravity's transcripts, codex's rollout (`rollout::last_reply`) and
    opencode's store (`opencode_store::last_reply`), so `PtyReopen-opencode`'s
    `ReadsTranscript = TRUE` now holds for it too. `PtyReopen-no-transcript`
    fails `KeepsItsReply`.
21. **Was a bug (desktop): Restart on an opencode agent that exited on its
    own started a fresh conversation.** For an engine the server can't check
    on disk, `pty.rs` `relaunch` resumed only when `list_pty_agents` showed
    the agent past `Starting`, and an agent that exited is listed nowhere, so
    after `/exit` it launched with `resume` false and opencode opened a new
    session. Now the tab records that its agent reported running in its
    session (`TerminalView.conversed`, set in `agent.rs` `follow_agent` and
    `reconcile_agent`, cleared by `follow_session` on a new session), and
    `relaunch` resumes on that too. The model's `Click` already resumed the
    tab's session; the code now does. Proved live on opencode 2.5.1: the
    restarted tab came back in its session, `lastReply` set within 0.5 s.
23. **Was a bug (server and desktop): Restart on a spawned agent that exited
    on its own did nothing.** `release` dropped the agent's row when it
    exited on its own, so `restart_pty_agent` had nothing to relaunch; and
    the adopted tab's agent was then listed nowhere, so `pty.rs`
    `tab_controls` found no engine and the click returned without a word.
    Now `release` keeps the row and the spawner's link, marked `exited`
    (`StoreOp::Exited`, `pty_agents.exited`): `resume_after_restart` leaves
    it down, a person's Restart (or its spawner's message) resumes it in
    place in its own conversation, and `close`, a kill, a supersede or the
    workstream's archive drops it. `tab_controls` keeps an adopted tab's
    controls with no engine, so the Restart reaches the server, which says
    why in a toast when it can't. `PtyReopen-adopted-main` fails
    `RestartAnswers`, `-adopted-drops` fails `RestartResumes`, and
    `-exit-reopens` fails `ExitedStaysDown`.
24. **Was a bug (server): a restarted server could bring back an agent that
    exited on its own after the pass read the rows.** `resume_after_restart`
    reads the stored rows once and drops the exited ones then (resume.rs:768,
    :770), waits up to `OVERLAY_WAIT` for a client, and resumes the rest one at
    a time. Meanwhile a person's Restart (or a spawner's message) relaunches
    one of them, and it exits on its own, so `release` marks its row exited
    (pty_agents.rs:580). When the pass reaches it, `resume_pty` (:157) finds it
    not running, `stored` returns the row, and `restart_skip` (:74) reads no
    `exited` flag, so `relaunch` runs. Before #511 (458211dc8) `release`
    dropped the row and this resume was refused. `PtyReopen-adopted` fails
    `ExitedStaysDown`: restart, pass reads the row, Restart in place, `/exit`,
    pass relaunches it. Now `restart_skip` (resume.rs:80) skips an `exited`
    row as `Skip::Exited`, and `resume_pty` holds a server restart's
    `Restart` and `Reopen` to it on the row it reads under the resume lock, so
    `ServerReads` reads `exited` again and `PtyReopen-adopted` passes
    `ExitedStaysDown`. A person's Restart and a spawner's message still
    resume an exited agent.
25. **Was a bug (codex, race): a `turn/completed` read after the next turn's
    `UserPromptSubmit` idled that turn.** The remote read `entry.turn` when
    the notification arrived (`turn_of`), not the turn it named, and
    `remote_turn_ended` idled that turn 5 s later unless it was `Idle`. With
    a message queued in codex 0.174's TUI, the next turn's `UserPromptSubmit`
    folded 15 ms after the remote read `turn/completed` on an idle machine.
    With the read held back 100 ms, the remote read the new turn and idled it
    5 s into its `sleep 20`: the agent read Idle for 17.6 s while codex
    worked. Now the remote keeps the turn id the notification names
    (`turn.id`, codex_remote.rs:540), `apply` keeps the id of the hook that
    started the entry's turn (`entry.turn_id`, pty_agents.rs:1115), and
    `remote_turn_ended` (:876) idles only that turn. `PtyAskFold` no longer
    holds the remote ahead of the hooks (`RemoteCaughtUp` is gone): a turn
    that starts before the remote hears marks the completion `passed`, and
    `RemoteHears` arms a stale timer for it.
26. **Was a bug (opencode, race): an ask answered before its hold started
    read asking until the call ended.** The plugin's `hold` starts its hook
    once the reports before it are in and lets the next report go at once.
    With the queue behind (a slow report ahead of the ask) and the person
    answering the TUI's dialog meanwhile, `letGo` found no hook to stop, the
    hold and the reply's report started together, and the reply's
    `PostToolUse` folded first (3 runs of 3 on opencode 2.5.1, the hold
    1.5 s behind). The late `PermissionRequest` then held an answered ask:
    the agent read `AwaitingPermission` for the 14 s its allowed `sleep 15`
    ran. Now an ask answered before its hold starts is never held
    (`waiting`, opencode_plugin.js:44), and the reply's report waits for a
    running hold to exit (`letGo`, :82; `report`'s `after`, :117). A reply in
    the milliseconds between a hold hook's start and its fold can still
    overtake it.

Suggested fixes for what is left. `Fixed = TRUE` in `PtySessionRow-claude-fixed`
models the one for 7 and passes:

- For 7 (modeled as crash-safe writes): write the turn flag before
  publishing, or flush on the change that flips `working`.
- For 8 the models suggest nothing. It needs an order the hooks don't
  carry: codex's `turn_id`, or a per-token sequence the hook command stamps.
- For 9 (embedded codex) the models suggest nothing: it needs a signal of
  `/new` that codex 0.174 doesn't send (no hook, no rollout file until the
  next prompt). A screen watch for the TUI's redrawn header is the only
  candidate.

When one of these is fixed in the code, change the model's code-mode action
to match, run `check.sh`, and change that rule's lines in `expected.txt` to
`PASS`.

## Does a change touch the verified code?

Run this from the repo root:

```sh
git diff --stat 49f66af266b42c1e08985eb88a2994e3e8208c75 -- \
  crates/hyprlayer-core/src/runtime/agent_control/pty_agents.rs \
  crates/hyprlayer-core/src/runtime/agent_control/permission_holds.rs \
  crates/hyprlayer-core/src/runtime/agent_control/prompts.rs \
  crates/hyprlayer-core/src/runtime/agent_control/spawn.rs \
  crates/hyprlayer-core/src/runtime/agent_control/resume.rs \
  crates/hyprlayer-core/src/runtime/agent_control/claude_tasks.rs \
  crates/hyprlayer-core/src/runtime/agent_control/rollout.rs \
  crates/hyprlayer-core/src/runtime/agent_control/opencode_store.rs \
  crates/hyprlayer-core/src/runtime/agent_control/inject.rs \
  crates/hyprlayer-core/src/runtime/agent_control/mod.rs \
  crates/hyprlayer-core/src/runtime/agent_control/codex_remote.rs \
  crates/hyprlayer-core/src/runtime/terminals.rs \
  crates/hyprlayer-core/src/store/pty_agents.rs \
  crates/hyprlayer-server/src/hook.rs \
  crates/hyprlayer-core/src/runtime/agent_control/opencode_plugin.js \
  crates/hyprlayer-desktop/src/features/terminal/view/stream.rs \
  crates/hyprlayer-desktop/src/features/terminal/view/agent.rs \
  crates/hyprlayer-desktop/src/features/terminal/view/mod.rs \
  crates/hyprlayer-desktop/src/features/session_extras/pty.rs
```

Anything listed means: read the diff against the tables below. These do not
move the models: titles, activity text, the model/effort/permission-mode
parts of the status, the codex app-server (`CodexRemote`) but its
`thread/started`, `tokenUsage`, approval requests and `serverRequest/resolved`, Antigravity, the
footer follower, held messages, `claim_captured_session_id`, background task
ids and `dead_task_ids`, the throttle of activity-only emits, and labels.
These do: what any fold arm does to `state` or `asks`; which events
`CLAUDE_HOOK_EVENTS` or `CODEX_HOOK_EVENTS` send; what `answered`,
`approval_resolved`, `startup_prompt`, `unprompt`, `note_input`, `settles`, `settle`,
`read_screen`, `codex_ready`, `codex_dialog`, `watch_codex_tui`, `before_first_turn` or `tui_up` do;
which asks a hold keeps (`permission_holds::holds`, `hold_permission`), when
`answer_held` or `answer_screen` answers, and what a held deny makes the agent do;
when `remote_turn_ended` idles a codex and which turn it reads; when the opencode
plugin sends `hyprlayer.idle` or lets a report overtake another; when
`first_prompt` pastes; what a `SessionStart` with a new id clears, and when `thread_started`
sends one; what
`next_saved`, `save_entry` or `sync_pty_agent` write or keep; whether a read
or report checks the session; the shutdown order; what `restart_skip`,
`relaunch` or the seed in `terminals.rs` take from the row; which rows
`resume_after_restart` brings back; what `supersede`, `close` or `end_agent`
drop and under which lock; and which session a tab's Restart resumes and when
it ends the old PTY.

`PtyAskFold.tla`:

| Model action | Code (at the sync commit) |
|---|---|
| `Deliver` | `report_signal` (mod.rs:646), or `hold_permission` (mod.rs:710) for a held `PermissionRequest`, which folds before it holds → `apply` (pty_agents.rs:1055): `signals` bumps, `startup_prompt` taken and `unprompt` (:1075, :1829), `fold` (:1869, arms :1932-2011, asks cleared off an ask :2013), holds settled (`permission_holds::settle`, :1103), `entry.turn` bumps on a turn's start (`fold_turn`, :1653, :1114), `publish` (:1390, `entry.ask` bumps on entering an ask) |
| `SettleWake` | `settle` (:1458): stale on a newer signal or a state `settles` (:1861) rejects; idles on 2 s quiet with claude's input box (`ready`) or an embedded codex's composer (`codex_ready`) shown (`read_screen`, :1850), keeps waiting on a prompt on screen, gives up 30 s after the last input; output under the input box while asking closes the ask (`close_ask`, :1819) and the settle goes on (`AnswerShown`). `note_input` (:1427) arms it only with a screen to read, so a codex over its app-server and opencode never settle on quiet (`Settles`) |
| `RequestSeen` | codex_remote.rs `receive` (:460) → `requested` (:589): an approval request for the thread it follows, kept with `ask_of`, and held for a spawner (`hold`, :605 → `hold_permission`, pty_agents.rs:825) while the agent asks |
| `ResolvedLands` | `notified`'s `serverRequest/resolved` (codex_remote.rs:514) → `release_hold`, `approval_resolved(terminal_id, ask)` (pty_agents.rs:900) |
| `RemoteHears` | `notified`'s `turn/completed` (codex_remote.rs:540): keeps the turn id it names (`turn.id`) and sleeps `TURN_HOOK_WAIT` (5 s); a turn that started before it heard (`passed`) leaves the timer stale |
| `RemoteTurnEnded` | `remote_turn_ended` (pty_agents.rs:876): when the entry's turn (`entry.turn_id`, set where `entry.turn` bumps, :1115) is the one it names and not `Idle`, `apply` of a bare `Interrupt` |
| `PluginIdle` | `opencode_plugin.js` `settle` (:127): once `session.wait` resolves and `SETTLE_GRACE_MS` pass, `report`s `hyprlayer.idle` if no newer run or prompt (`still`), which `trim_opencode` (hook.rs:595) makes a `Stop` |
| `StartupPoll` | `first_prompt`'s loop (spawn.rs `first_prompt`, :1613) → `startup_prompt` (pty_agents.rs:1037): claude's prompt read is `covered`, codex's `codex_dialog`; a prompt covers `Starting`, or a codex `Idle` before any hook, and its end goes back to what it covered (`unprompt`) |
| `WatchPoll` | `watch_codex_tui` (pty_agents.rs:924), every `COMPOSER_POLL` while `before_first_turn` (:1008): `codex_dialog` → `startup_prompt(true)`, `codex_ready` → `startup_prompt(false)` then `tui_up` (:1020); it skips the dialog read while the input lock is held (an app action driving a picker) and the hook review a resume over the app-server dismisses itself; `watch_claude_startup` (:972) for claude |
| `CodexDraws` | codex 0.174's TUI: the folder-trust prompt or hook review drawn over the composer about 250 ms after it (tmux and the server's screen, 2026-12-12) |
| `SendFirst` | `first_prompt`: paste at `Idle` (`idle`, spawn.rs:1649), for opencode and codex after a quiet spell too (opencode's plugin's ready can come before the TUI draws; codex idles on a composer it then draws a dialog over; `painted`), or for codex after a quiet spell while `Starting` (:1698). The model's codex never pastes in `"flash"`. |
| `SpawnerTrust`, `SpawnerAllow`, `Decline` by the spawner | `answer_screen` (prompts.rs:362) → `choose_on_screen` (:433) → `choose_with` (pty_controls.rs:1169, returns once the prompt is gone :1193), for a prompt no hold keeps on an engine with a screen; `hook_backed` (prompts.rs:572) refuses it for a codex over its app-server and opencode |
| `AnswerLands` | `answered(terminal_id, ask)` (pty_agents.rs:812), with the `ask` `choose_on_screen` captured (prompts.rs:442), then `note_input` (prompts.rs:492-494) |
| `SpawnerHeld` | `answer_screen` → `answer_held` (prompts.rs:393): `decide` (pty_agents.rs:845) hands the hold its decision, then `answered` (prompts.rs:420), with no `note_input`. claude's hook prints it (hook.rs `claude_decision`), codex's remote sends `accept` or `decline` (codex_remote.rs `hold`), opencode's hook prints `once` or `reject` and its plugin replies (`opencode_plugin.js` `hold`, :44). `permission_holds::holds` keeps no question or plan approval |
| `PersonTrust`, `PersonPrompt`, `PersonAllow`, `Decline`, `Interrupt` | a person's keys: terminals.rs `write` → `note_input` (:281); a spawner's Esc → `note_input` (spawn.rs:1530) |
| `Boot`, `ToolStart`, `AskQuestion`, `AskPermission`, `ToolEnd`, `TurnEnds`, `IdleNotice` | the agent's hooks (`CLAUDE_HOOK_EVENTS` inject.rs:7, `CODEX_HOOK_EVENTS` :28), each a `<ctl> hook <engine> <Event>` run (hook.rs:60); opencode's plugin (`opencode_plugin.js` `report` :117, one hook at a time, sent again while unlanded; a `permission.asked` goes to `hold`, which holds no report behind it, and a `permission.replied` report waits for a running hold to exit, `after`) maps `hyprlayer.ready`, `session.created`, `session.execution.*`, `session.tool.*`, `permission.*` and `form.*` through `trim_opencode` (hook.rs:551) |
| `PersonAllow`, `Decline` for opencode | `permission.replied` / `form.replied` / `form.cancelled`, sent with the ask they answer (`extra.ask`), → a `PostToolUse` naming the ask as its request did; a reply after the run ended (`busy: false`) is dropped |

`PtySessionRow.tla`:

| Model action | Code (at the sync commit) |
|---|---|
| `Deliver` | `apply` → `fold`'s session-id and new-session clear (:1894-1928), plan (:1929), state arms; `apply` starts `read_rollout` (embedded codex only) or `read_claude_tasks` (claude, on UserPromptSubmit, PostToolUse, Stop, StopFailure, Interrupt), each tagged with the session the entry is in once folded (:1122-1150) |
| `Save` (inside the steps) | `emit` (:1514) → `save_entry` (:1549) → `next_saved` (:1678) → `StoreOp::Sync` (:1574) |
| `Write` | the `pty-agent-store` thread (:1752) → `sync_pty_agent` (store/pty_agents.rs:175) |
| `Land` | `read_claude_tasks` (:1344, session check :1370), `read_rollout` (:1312, session check :1333), `report_status` (:1221, `stale_report` :1229, :1666); codex's app-server (codex_remote.rs `notified` :493): `tokenUsage` for the thread it follows (:560, `ours` :580), `thread/started` for a thread in place of it (`replaced_by` :129) → `thread_started` (pty_agents.rs:1164) → `apply` of a bare `SessionStart`; `loaded`: a resume launch's thread once the TUI loaded it (`subscribe_loaded`, `loaded_resume`) → `thread_started` with the same id |
| `Boot`, `Prompt`, `ListTool`, `TurnEnds`, `NewSession`, `StatusLine`, `Usage` | the agent's hooks, its statusLine face and codex's app-server notifications; codex sends `SessionStart` with a session's first prompt (the quiet-spell paste, spawn.rs:1698); `Prompt` after a restart is `send_first_prompt`'s nudge (spawn.rs:1589, resume.rs:407) |
| `Down(TRUE)` | `shutdown` (runtime/mod.rs:774) → `server_stopping` (:361, save every entry, flush) → PTYs killed, `release` keeps the row (:555, returns while stopping :574) |
| `Down(FALSE)` | a crash: the writer's channel is lost |
| `Up` | `resume_after_restart` (resume.rs:770) → `restart_skip` (:76) → `relaunch` (:275, `record_pty_resume` :321) → `launch_agent` seeding the entry from the row (terminals.rs:705-792) with `nudge_owed`; a codex with its app-server gets `loaded` in flight (`CodexRemote::resume`), an embedded one `shown` (terminals.rs → `watch_codex_tui` → `tui_up`) |

`PtyReopen.tla`:

| Model action | Code (at the sync commit) |
|---|---|
| `Turn`, `Clear` | a turn's reply and `/clear`'s new session, as `PtySessionRow` folds them; the tab hears `PtyAgentChanged` (`agent.rs` `follow_agent` → `follow_session`) |
| `CloseTab` | `terminals.rs` `close` → `end_agent(Ended::Closed)`, under the resume lock: kills the PTY, drops the row |
| `Exit` | the agent exits on its own: the exit watcher's `release` (pty_agents.rs:557) keeps the row, marked `exited` (`StoreOp::Exited`, :582); before finding 23 it dropped it |
| `ClientRestart` | the desktop quits and reopens its tabs: `TerminalView::new` takes `TabSpec.session`; a running agent's tab hears its session again (`reconcile_agent`) |
| `Down` | `shutdown` → `server_stopping`, or a crash: every PTY dies, rows stay |
| `Up`, `ServerReads(t)` | `resume_after_restart` (resume.rs:770, which drops `exited` rows at its first read, :776) → `restart_skip` (:76; `None` → Restart, `Skip::Idle` → Reopen) → `resume_pty` (:162) takes the lock, reads the row again (`stored`, :420) and leaves an `exited` one down (`restart_skip` :80, `Skip::Exited`; finding 24) |
| `ServerLaunches(t)` | `relaunch` (:269; `resumable` decides resume or fresh) → `launch_agent` under the same id, then the lock goes; the tab follows (`follow_agent`, `come_back`) |
| `Click` | the tab's Restart: `pty.rs` `restart` → `stream.rs` `relaunch` (:95), resuming the tab's session (for an engine checked nowhere on disk, once `conversed`, view/mod.rs); `hands_over` (:89) keeps the old PTY, else `close` first |
| `ClickInPlace` | an adopted tab's Restart: `pty.rs` `tab_controls` (an engine-less `Focused` for an agent listed nowhere) → `restart_in_place` → `resume.rs` `restart_pty_agent` under the resume lock → `relaunch`; a refusal toasts `Agent not restarted: <reason>` |
| `DeskLaunches` | `launch_agent` (terminals.rs:471) → `supersede` (:378) under the holder's lock, taking its row, or with none `rebuild_last_reply` (resume.rs, any engine since #505); then `launch_replacing` (stream.rs:146) ends the old PTY |

Granularity: an action is one step only where the code makes it one. That
means one `apply` under the entries lock, one settle wake, one
`answered`, or one writer op. `answer_screen`'s `choose_with` and its
`answered` are two steps because the agent's hooks land between them.
`answer_held`'s `decide` and `answered` are one (`SpawnerHeld`): nothing
awaits between them, and the agent's next hook needs the decision to cross
a socket and the agent to act on it. Each
hook's fold is one step, and its emission is another, because the server
folds it on its own connection.

## Bounds and what the models leave out

- `PtyAskFold`: 2 turns, tools `{"A", "B"}` (plus AskUserQuestion for claude
  and opencode), each asking at most once a turn, at most 2 hooks in flight
  (3 for opencode, whose decline sends three), one idle Notification. `PtySessionRow`: 2 sessions, 2 turns, 1 stop or crash, 2
  reads or reports and 2 hooks in flight.
- In order, the agent's next step waits until the server folded its last
  hook. That holds while each report answers within `REPORT_BUDGET`. Beyond
  that, see `-async`. A held `PermissionRequest` folds before it holds
  (`hold_permission`), so the hold does not change this for claude. opencode's
  plugin does not wait for a `permission.asked` hook's fold before it sends
  the next report (`hold`, #514), but it holds no ask answered before its hold
  starts, and the answer's report waits for a running hold to exit (finding
  26). In order the model keeps them in order, as it does claude's dialog and
  its hook; an answer in the milliseconds between the hold hook's start and
  its fold, and `-opencode-async`, are the rest.
- The remote hears `turn/completed` in any order with the hooks (finding 25).
  One `remote_turn_ended` timer runs at a time in the model; the code runs
  one per `turn/completed`.
- A spawner's deny through a hold lets claude and codex go on with the turn
  without the call: hyprlayer asks no interrupt of claude's
  `PermissionRequest` decision, and codex's JSON-RPC `decline` is not its
  `cancel`. A turn that ends right after is `TurnEnds`.
- Out of `PtyAskFold`: a hold that runs out (`HOLD_LIMIT`, 590 s, leaves the
  ask to the TUI's dialog), the opencode plugin's resend of a report the
  server took but answered late (a duplicate hook, folded next to the first,
  or late as in `-async`), and opencode's `letGo` killing a hold hook before
  it reached the server (its ask is then never folded). No config runs a
  spawner's answers on codex or opencode (`SpawnerAnswers` is TRUE only in
  `-claude`), so `SpawnerHeld`'s codex and opencode branches are unchecked.
- `SettleWake` reads the screen with every byte its cursor has passed. The code
  holds that since `OutputRing::advance` moves a reader only up to what the screen
  was fed (`fed`, terminal/mod.rs, #489); before, a settle could read the screen
  before its last flush and idle an ask without `Working` between.
- `PtyAskFold` repaints at once: `Interrupt` and an answer show the input box in
  the same step. A box that paints more than 2 s after the Esc, which a settle that
  ended on the prompt missed for good, is `pty_ask_cancelled`'s slow-repaint step.
  One more than 30 s late still leaves the ask open.
- Out of `PtyAskFold` and `PtySessionRow`: hooks lost outright (a report that never reaches the server
  outside a restart; `remote_turn_ended` and the plugin's `hyprlayer.idle` are
  in `PtyAskFold` only for what they do when no hook is lost), the codex
  app-server and its status beyond `thread/started`, `tokenUsage`, approvals
  and `turn/completed`, Antigravity's
  screen watcher, held messages and their drain, `owe_prompt` and
  `last_reply_stale`, background tasks (`pending_tasks`, `dead_task_ids`,
  `finished_task_ids`), titles, a person closing the tab (`forget`), and
  several agents at once.
- Out of `PtyAskFold` for opencode: subagents (the plugin drops their runs and
  calls, and forwards their asks only while the TUI's run goes on), a
  background subagent's ask after the run ended (dropped: it never reads
  asking), and a second root session running beside the one the TUI shows.
- `PtyAskFold` takes the remote to hear each approval request no later than
  the TUI shows it (the app-server writes it to every client) and to be
  subscribed by then (it subscribes once the thread goes active). A request it
  missed leaves that ask to its `PostToolUse`, as before finding 10's fix. The
  embedded screen path models `codex_ready` as "no ask on screen"; the captured
  0.174 frames bear that out, and a future TUI that keeps its composer under an
  approval would break it.
- Out of `PtyAskFold`: `SessionEnd`/`/clear` mid-turn, compaction's
  `SessionStart`, `StopFailure` (folded like `Stop`), the toolless
  `PermissionRequest`, and claude's question asked through its own
  `PermissionRequest` (it reads as a permission ask, still asking).
- `PtySessionRow` sends no codex hook at `/new` (none comes, embedded or
  with an app-server), and takes the thread the app-server remote follows to
  be the entry's session. Out of it: a TUI `/resume` that swaps threads (also a
  `thread_started`), and the bar's picks put back on the new thread.
- Out of `PtySessionRow`: `remote_turn_ended` (an in-order no-op, as
  `PtyAskFold` shows), the 15 s throttle of context-only saves
  (`context_only_change`, :1583), which can leave the row's context behind
  until the next save. Also a hook folded between `server_stopping`'s flush
  and the PTY kill, a resumed conversation forked under a new id, and the
  upsert on launch (it keeps the turn and resume count).
- `PtyReopen`: 2 server restarts, 1 desktop restart, 1 Restart click, 2
  conversations (one `/clear`, and 0 for a fresh one), 2 terminals. The agent is idle when the server stops (a cut turn
  is `PtySessionRow`'s). Out of it: spawned children (they come back the
  same way, with their launch mode), a resumed conversation no longer on disk
  (it starts fresh, as a person's Restart does), rows past `MAX_PTY_RESUMES`
  or too deep (they stay down), and the desktop's other relaunches.
- A PASS covers these bounds only.

## Real bug or modeling error?

For each FAIL, take its trace (`/statechart` gives it in words, or
`$OUT/<Config>.<Rule>/tlc.out`) and walk it action by action through the code
in the tables above. If every step is possible in the code, it is a bug:
report it with the path in the code's words. Do not weaken the rule or the
model to make it pass. If a step is impossible in the code, the model is
wrong: fix the action, re-run, and say what you changed. Examples: the agent
moves on before the server folded its hook in an in-order config, or a
minute-long timer fires inside a two-second window. Three such fixes went
into `PtyAskFold`. The ask stays open until the allowed call's `PostToolUse`
is sent (`allowed`). The agent waits on its hooks in order (`AgentReady`).
The `idle_prompt` Notification comes only after the settle ran. In
`PtySessionRow`, `begun` (the session the rules expect a restart to resume)
also takes the session claude's first statusLine names before its
`SessionStart` folds, as `report_status` sets it.

## When a change is intended

1. Change the actions that mirror the changed code, keeping one action per
   indivisible code step, and update the tables.
2. Prove the rule you touched can still fail. Break that code path in the
   model on purpose, see `check.sh` report it (`SRC=dir` checks a scratch
   copy, kept under `~/.cache`), then undo the break. Each of these breaks
   was confirmed to fail its rule:
   - `PtyAskFold-codex.AskingIffAsk`: `PermissionRequest` records no tool
     (`<<"AwaitingPermission", a>>` in `Fold`).
   - `PtyAskFold-codex.IdleAfterStop`: `Interrupt` not folded
     (`e \in {"Stop"}`).
   - `PtyAskFold-claude.BusyWhileTurn`: the settle skips claude's screen
     check (`Boxed == TRUE`).
   - `PtySessionRow-codex.ResumeSettles`: `Up` puts no `loaded` in flight
     (`side' = {}`), as before finding 11's fix.
   - `PtyAskFold-claude.AnsweredNotAsking`: the settle reads no answered
     ask off the screen (`AnswerShown == FALSE`), as before finding 10's fix.
   - `PtyAskFold-codex.AnsweredNotAsking`, `-codex-decline.AnsweredNotAsking`
     and `.AskingIffAsk`: `serverRequest/resolved` closes nothing
     (`IF FALSE` in `ResolvedLands`), as before finding 10's fix for codex.
   - `PtyAskFold-codex-embedded.AnsweredNotAsking`: the settle reads only
     claude's screen (`Claude` for `Screen` in `AnswerShown`).
   - `PtySessionRow-codex-embedded.ResumeSettles`: `Up` puts no `shown` in
     flight, as before finding 11's fix for an embedded codex.
   - `PtySessionRow-codex.LaunchSettles`, `-codex-embedded.LaunchSettles`:
     `Launched(s) == {}`, as before finding 17's fix.
   - `PtyAskFold-codex-dialog.StartupDialogAsks`, `-codex-dialog-embedded`
     and `-codex-dialog-prompt`: the watch stops once codex idles and a
     prompt covers only `Starting` (`Watching == Codex /\ (startup # "no"
     \/ state = "Starting")`, `Covers(s) == s = "Starting"`), as before
     finding 21's fix.
   - `PtyAskFold-claude-trust.StartupDialogAsks`: only codex is watched
     (`Watching == Codex /\ ...`), as before finding 22's fix.
   - `PtyAskFold-codex.FirstPromptLands`: codex pastes only at `Idle` (drop
     the `Starting` branch of `CanPaste`).
   - `PtySessionRow-claude.ResumeMatchesCut`: shutdown without the flush
     (`IF Fixed` for `IF graceful \/ Fixed` in `Down`).
   - `PtySessionRow-codex.ResumesItsConversation`: a `SessionStart` keeps
     an id already set (`p1 == IF psid = 0 THEN h.s ELSE psid`).
   - `PtyAskFold-claude.AskingIffAsk`: `answered` ignores which ask it
     answered (drop `askGen = answering` from `own` in `AnswerLands`). Since
     #512 the screen path in `-claude` is the question's and the startup
     prompt's; a permission ask goes through its hold.
   - `PtyAskFold-claude.AnsweredNotAsking`, `.AskingIffAsk`: `answer_held`
     without its `answered` (`state' = state`, `asks' = asks` in
     `SpawnerHeld`); nothing arms a settle on that path.
   - `PtyAskFold-codex.BusyWhileTurn`, `.AskingIffAsk`: `remote_turn_ended`
     ignores the turn it names (`ending # "none"` for `ending = "live"` in `RemoteTurnEnded`).
   - `PtyAskFold-codex.BusyWhileTurn`, `.AskingIffAsk`: the remote takes the
     entry's turn when it hears, as before finding 25's fix
     (`ending' = "live"` in `RemoteHears`).
   - `PtyAskFold-opencode.BusyWhileTurn`: the plugin's idle report skips its
     `still` check (drop `phase = "prompt"` from `PluginIdle`).
   - `PtyAskFold-claude.IdleAfterStop`, `.FirstPromptLands`: an answered
     startup prompt goes to Working (`back == FALSE`, `clear == own`).
   - `PtySessionRow-claude.RowMatchesLive`, `.SessionDataFresh`:
     `next_saved` falls back to the stored reply
     (`IF r # 0 THEN r ELSE saved.reply` in `Next4`).
   - `PtySessionRow-claude.SessionDataFresh`, `.ResumesItsConversation`: a
     statusLine report lands whatever its session (drop
     `psid \in {0, x.s}` in `Land`).
   - `PtySessionRow-codex.SessionDataFresh`: a rollout read lands whatever
     its session (drop `psid = x.tag` in `Land`).
   - `PtySessionRow-codex.SessionDataFresh`: `thread/started` starts no
     session (`FALSE` for `psid # x.s` in `Land`'s `"started"` arm and in
     its `begun'`).
   - `PtySessionRow-codex.SessionDataFresh`: `tokenUsage` lands whatever
     its thread (drop `psid = x.s` in `Land`'s `"usage"` arm).
   - `PtyReopen`: each mutation config is a break of the code config:
     `-launch-session` (`Follows = FALSE`) fails `OneAgent`,
     `ClosedStaysDown` and `ResumesItsConversation`; `-close-first`
     (`HandOver = FALSE`) fails `OpenTabsComeBack`. Both passed
     `KeepsItsReply` once a launch no row holds read its transcript's reply
     (finding 20);
     `-idle-stays` fails `OpenTabsComeBack`; `-unlocked` fails `OneAgent`;
     `-tab-forgets` and `-unseen-fresh` fail `ResumesItsConversation`;
     `-no-transcript` fails `KeepsItsReply`.
   - `PtySessionRow-claude.ResumesItsConversation` still fails with a
     statusLine landing whatever its session after `begun` took the first
     statusLine's session (rechecked).
   - The rest fail on the code itself (findings 7, 8 and 9, and 3 under
     `-codex-decline`), and 7 passes under `-claude-fixed`.
3. Run `check.sh`. Update `expected.txt` only for a rule whose verdict the
   change was meant to move, and say so in the PR.
4. Move the sync commit (the hash in the `git diff` command above and below)
   forward only after you have read the covered code at the new commit and
   confirmed the models describe it.

Last confirmed against: `49f66af266b42c1e08985eb88a2994e3e8208c75`.
