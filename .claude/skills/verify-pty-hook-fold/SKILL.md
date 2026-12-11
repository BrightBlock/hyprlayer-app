---
name: verify-pty-hook-fold
description: Model-check, with TLA+, how the server folds a hooked PTY agent's (claude or codex) hook signals into its state and its stored row. It shows asking exactly while an ask is open, settles Idle after Stop, Interrupt or a cancelled ask, never reads Working at rest, pastes its first prompt, keeps a new session's data apart from the last one's, and its stored row says what the live agent shows, so a restart resumes the turn it cut, in its own conversation. Use before merging a change to agent_control/pty_agents.rs (apply, fold, fold_turn, asking, settles, unprompt, answered, startup_prompt, note_input, settle, publish, emit, save_entry, next_saved, PtyStore, report_status, read_rollout, read_claude_tasks, register, release, server_stopping), store/pty_agents.rs (sync_pty_agent, upsert_pty_agent), resume.rs (restart_skip, relaunch, resume_after_restart), terminals.rs's seed from the stored row, spawn.rs's first_prompt, prompts.rs's answer_screen, claude_tasks.rs, rollout.rs, the hook side (hook.rs run_hook, report_agent_signal, inject.rs CLAUDE_HOOK_EVENTS and CODEX_HOOK_EVENTS). Also use whenever a PTY agent stays asking, Working at rest, Idle mid-turn, never gets its first prompt, shows another session's reply, tasks or context, or a restart resumes the wrong turn or conversation.
---

# Verify the PTY hook fold

Two TLA+ models, each checked by TLC over every interleaving of its steps, up
to the bounds in its `.cfg`. They model one server-launched PTY agent, claude
or codex, whose hooks report to the server over one short connection each
(`hook.rs` `run_hook`). They check what the server makes of those reports.

- `PtyAskFold.tla` covers the turn and its asks. It models the agent process
  (its startup prompt, session start, turns, tool calls, permission asks,
  AskUserQuestion, Stop, Esc and declines) and the hooks it sends. On the
  server it models `apply` and `fold`, the asks per tool (`Entry.asks`),
  `note_input` and `settle`, `first_prompt`'s loop (`startup_prompt`, the
  paste), and a spawner's `answer_screen` → `answered`.
- `PtySessionRow.tla` covers sessions and the stored row. It models `/clear`
  or `/new` starting a new session, the per-session data (last reply, task
  list, context, session id) with the late transcript reads and statusLine
  reports that set them, `save_entry`/`next_saved` and the `PtyStore` writer,
  `sync_pty_agent`, a server stop or crash, and the restart resume
  (`restart_skip`, `relaunch`, the entry seeded from the row, the owed nudge).

Each model runs in several configs, one `.cfg` each:

| Config | What it is |
|---|---|
| `-claude`, `-codex` | The code, hooks folded in the order the agent sent them. This is the normal case: claude and codex wait for each hook command, and the command waits for the server's reply. |
| `-codex-decline` | `PtyAskFold`: codex going on with the turn after a declined call. Whether it does depends on the codex version (see finding 3). |
| `-claude-crash` | `PtySessionRow`: a restart may also be a crash, which loses the writer's queue. |
| `-claude-async`, `-codex-async` | Hooks folded in any order, and parallel tool calls. That happens when a hook's report outlives `REPORT_BUDGET` (500 ms, hook.rs:20): the hook exits, the agent goes on, and the server may fold it later, behind newer hooks on other connections. |
| `-claude-fixed` | `Fixed = TRUE`: the suggested fixes under Known findings. Every rule passes, so the failures on the code are not artifacts of the model. |

## The rules

| Rule | In one sentence | The harm when it breaks |
|---|---|---|
| `PtyAskFold.AskingIffAsk` | Once every hook has landed, the agent shows asking exactly while one of its calls has an ask open. | A spawner, the Lead or the person waits on an ask that isn't there, or misses one that is. |
| `PtyAskFold.IdleAfterStop` | At its input box with no turn running, it reads Idle, never Working or asking. | The agent looks busy forever; waits time out and nothing pastes into it. |
| `PtyAskFold.BusyWhileTurn` | While a turn runs it never reads Idle. | Something pastes into, or reports done, an agent mid-turn. |
| `PtyAskFold.FirstPromptLands` | A launch's first prompt (a spawn's task, a restart nudge) is pasted once the agent is at its input box. | A spawned agent never gets its task. |
| `PtySessionRow.SessionDataFresh` | Once everything in flight has landed, its session id, last reply, task list and context all come from the session it is in. | The tab shows the last conversation's reply, tasks or context after `/clear`. |
| `PtySessionRow.RowMatchesLive` | Once the writer is idle too, the stored row says what the live agent shows. | A restart, or the stopped-agents list, shows what the agent no longer shows. |
| `PtySessionRow.ResumeMatchesCut` | A restart resumes the agent exactly when the stop or crash cut a turn the server knew was running. | A cut turn stays dead, or a finished one gets a "carry on" nudge. |
| `PtySessionRow.ResumesItsConversation` | A restart resumes the conversation the agent was last in. | The agent resumes an older conversation than the one it was in. |
| `*.TypeOK` | The variables stay in their domains. | None, it only guards the model. |
| `PtyAskFold.NeverAnswered`, `PtySessionRow.NeverResumed` | Not rules. Each must FAIL, which shows the model reaches an answered ask or a restart resume, so the rules above can't pass for want of one. | A rule that passes because nothing reaches what it checks. |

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
distinct states, and every other config has 2 million or fewer.

**Read every result with the pstack `/statechart` skill.** Give it the spec
and the config's `.cfg`. It prints each broken rule as its shortest path in
plain words. Use that path in the report to the user, but take the verdict
from `check.sh`. TLC reports only the shortest path per rule and config. To
see another finding behind the same rule, narrow a scratch copy of the
`.cfg` as each finding below says.

## Known findings (the baseline in `expected.txt`)

Every path below was walked step by step against the code at the sync commit.
None was replayed in a running server.

In-order hooks (the normal case):

1. **Bug (claude): a spawner's `answer_prompt` on a startup prompt leaves the
   agent Working at rest, and its first prompt is never pasted.**
   `first_prompt`'s loop sees a startup prompt it doesn't answer itself and
   calls `startup_prompt(true)` (spawn.rs:1660/1688 → pty_agents.rs:686),
   which marks the agent `AwaitingPermission`. The spawner answers it:
   `answer_screen` (prompts.rs:333), `choose_with` returns once the prompt is
   gone, then `answered()` (pty_agents.rs:672) sees an ask with no tool asks
   (`asks.len() <= 1`, :677) and sets `Working` (:682). `note_input`
   (prompts.rs:413) arms the settle. claude then starts its session.
   `SessionStart` takes the startup flag, but `unprompt` (:1358) only undoes
   `AwaitingPermission`, and the fold idles only from `Starting`/`Exited`
   (:1428-1431), so the agent stays `Working`. That signal also makes the
   settle stale (:1064), so it ends without idling. `first_prompt` pastes only
   at `Idle` (spawn.rs:1635), so the spawn's task sits unsent until someone
   else prompts the agent and its `Stop` idles it. `choice` (prompts.rs:63)
   refuses "Yes, I trust this folder", so it takes a startup prompt with a
   bare "Yes" or a "No…" that lets claude go on, such as its custom API key
   prompt. If `SessionStart` lands before `answered()`, nothing goes wrong.
   Shortest path: `PtyAskFold-claude.IdleAfterStop`, `.FirstPromptLands`.
2. **Bug (claude): `answered()` settles whatever ask is open when it runs,
   not the one the spawner answered.** It reads the entry after
   `choose_with` returns (prompts.rs:406-411). If the allowed call ran and
   its `PostToolUse` landed, and the same message's next call already asked
   (`PermissionRequest`, which bumps `entry.ask` and notifies the spawner),
   `answered()` finds that one ask and sets `Working` (:677-682). The agent
   then shows Working with a permission prompt on screen until that call's
   `PostToolUse`, a settle, or `Stop`. The window is `choose_with`'s last
   50 ms screen poll (pty_controls.rs:999). The shortest path on
   `PtyAskFold-claude.AskingIffAsk` goes through the startup prompt of
   finding 1. With `Trust = FALSE` it is a spawner's answer that lands after
   the agent opened its next ask, the same cause.
3. **Model gap, needs a live codex check: a declined codex call that lets
   the turn go on leaves the agent asking until `Stop`.** While it asks,
   `PreToolUse` is ignored (:1445) and only the asking tool's own
   `PostToolUse` ends the ask (:1446-1453). `settles` (:1365) is false for an
   ask without a screen, so `note_input` never arms a settle for codex. If
   codex declines a call ("No, continue without running it") and goes on with
   the turn, firing nothing for that call, the agent reads asking for the
   rest of the turn. If codex's decline always aborts the turn, its
   `Interrupt` hook idles it and there is no bug. That is the
   `PtyAskFold-codex` config, which passes. Which one codex does at
   `CODEX_HOOKS_MIN` and later decides it:
   `PtyAskFold-codex-decline.AskingIffAsk`.
4. **Bug (claude and codex): a new session keeps the last session's
   `last_reply` in the stored row.** A `SessionStart` with a new id clears
   `agent.last_reply` (pty_agents.rs:1410), but `next_saved` falls back to
   the stored one (:1247), and `sync_pty_agent` writes `last_reply =
   COALESCE(?6, last_reply)` (store/pty_agents.rs:178). After `/clear` or
   `/new`, the row keeps the old conversation's reply. A restart resume
   seeds it back into the tab (resume.rs:285, terminals.rs:711), and so does
   the stopped-agents list. `PtySessionRow-claude.RowMatchesLive`,
   `-codex.RowMatchesLive`.
5. **Bug (claude, race): a statusLine report from before `/clear` that lands
   after the new `SessionStart` puts the old session id back.**
   `report_status` takes any report's session id (pty_agents.rs:843) and its
   context (:855). The id is saved, so a restart mid-turn resumes the old
   conversation (`relaunch` with the row's `provider_session_id`). A
   transcript read for the new session is then tagged with the old id and
   dropped (:967). It heals at the next statusLine run in the new session.
   `PtySessionRow-claude.SessionDataFresh`, `.ResumesItsConversation`.
6. **Bug (codex, race): a rollout read of the old session that finishes
   after the new `SessionStart` puts the old context back.** `read_rollout`
   (:918) applies its delta with no session check (:938), where
   `read_claude_tasks` checks (:967). `PtySessionRow-codex.SessionDataFresh`.

With a crash (`-claude-crash`):

7. **Expected, a crash window: a crash loses the writes still queued for
   `PtyStore`'s thread** (:1277-1340, sent from `save_entry` :1161). A turn
   whose `UserPromptSubmit` was folded but not yet written stays exited
   after the restart. A `Stop` not yet written resumes a finished turn with
   "carry on", bounded by `MAX_PTY_RESUMES`. A queued `/clear` resumes the
   old conversation. A graceful stop flushes (`server_stopping`, :267), so
   only a crash hits this, within the milliseconds the writer lags.
   `PtySessionRow-claude-crash.ResumeMatchesCut`, `.ResumesItsConversation`.

Hooks out of order (`-async`):

8. **Async only: the fold trusts arrival order.** No hook carries a sequence
   number, so a hook folded after a newer one overwrites it. A late
   `UserPromptSubmit`, `PreToolUse` or `PostToolUse` after `Stop` or an Esc
   leaves Working at rest, and the first prompt never pastes. A late
   `idle_prompt` Notification after the next prompt idles a running turn
   (:1482). A late `PermissionRequest`, `permission_prompt` Notification or
   `PreToolUse(AskUserQuestion)` after its call's `PostToolUse` leaves an
   ask nothing ends. A late `Stop` or `PostToolUse` from the old session
   after `SessionStart` brings back its reply or plan, and a claude hook
   from the old session starts a transcript read tagged with the new
   session. Every `-async` rule fails. This needs a hook to outlive its
   500 ms budget, or parallel tool calls' hooks to race.

Suggested fixes, which `Fixed = TRUE` models and passes:

- For 1 and 2: `answer_screen` passes the `ask` it captured (prompts.rs:350)
  to `answered`, which settles only if `entry.ask` still equals it and a
  hooked ask is open. On a startup prompt (`entry.startup_prompt`) it goes
  back to `Starting` instead of `Working`, so `SessionStart` idles it.
- For 4: `next_saved` and `sync_pty_agent` write `last_reply` as it is,
  `None` included, as they do `tasks`.
- For 5: `report_status` drops a report whose session id differs from one a
  `SessionStart` set (keep the fallback-capture case).
- For 6: tag `read_rollout` with the session, as `read_claude_tasks` is.
- For 7 (modeled as crash-safe writes): write the turn flag before
  publishing, or flush on the change that flips `working`.
- For 3 and 8 the models suggest nothing. 3 needs codex's behaviour. 8
  needs an order the hooks don't carry: codex's `turn_id`, or a per-token
  sequence the hook command stamps.

When one of these is fixed in the code, change the model's code-mode action
to match, run `check.sh`, and change that rule's lines in `expected.txt` to
`PASS`.

## Does a change touch the verified code?

Run this from the repo root:

```sh
git diff --stat b48fa4954ee946cc6c7a61c2c0f650a4e3c7d4e1 -- \
  crates/hyprlayer-core/src/runtime/agent_control/pty_agents.rs \
  crates/hyprlayer-core/src/runtime/agent_control/prompts.rs \
  crates/hyprlayer-core/src/runtime/agent_control/spawn.rs \
  crates/hyprlayer-core/src/runtime/agent_control/resume.rs \
  crates/hyprlayer-core/src/runtime/agent_control/claude_tasks.rs \
  crates/hyprlayer-core/src/runtime/agent_control/rollout.rs \
  crates/hyprlayer-core/src/runtime/agent_control/inject.rs \
  crates/hyprlayer-core/src/runtime/agent_control/mod.rs \
  crates/hyprlayer-core/src/runtime/terminals.rs \
  crates/hyprlayer-core/src/store/pty_agents.rs \
  crates/hyprlayer-server/src/hook.rs
```

Anything listed means: read the diff against the tables below. These do not
move the models: titles, activity text, the model/effort/permission-mode
parts of the status, the codex app-server (`CodexRemote`), Antigravity, the
footer follower, held messages, `claim_captured_session_id`, background task
ids and `dead_task_ids`, the throttle of activity-only emits, and labels.
These do: what any fold arm does to `state` or `asks`; which events
`CLAUDE_HOOK_EVENTS` or `CODEX_HOOK_EVENTS` send; what `answered`,
`startup_prompt`, `unprompt`, `note_input`, `settles` or `settle` do; when
`first_prompt` pastes; what a `SessionStart` with a new id clears; what
`next_saved`, `save_entry` or `sync_pty_agent` write or keep; whether a read
or report checks the session; the shutdown order; and what `restart_skip`,
`relaunch` or the seed in `terminals.rs` take from the row.

`PtyAskFold.tla`:

| Model action | Code (at the sync commit) |
|---|---|
| `Deliver` | `report_signal` (mod.rs:636) → `apply` (pty_agents.rs:701): `signals` bumps, `startup_prompt` taken and `unprompt` (:721, :1358), `fold` (:1373, arms :1428-1503, asks cleared off an ask :1504), `publish` (:987, `entry.ask` bumps on entering an ask) |
| `SettleWake` | `settle` (:1054): stale on a newer signal or a state `settles` (:1365) rejects; idles on 2 s quiet with claude's input box shown (`ready`), ends on a prompt on screen, gives up after 30 s of output |
| `StartupPoll` | `first_prompt`'s loop (spawn.rs:1599, :1660, :1688) → `startup_prompt` (pty_agents.rs:686) |
| `SendFirst` | `first_prompt`: paste at `Idle` (`idle`, spawn.rs:1635), or for codex after a quiet spell while `Starting` (:1674) |
| `SpawnerTrust`, `SpawnerAllow`, `Decline` by the spawner | `answer_screen` (prompts.rs:333) → `choose_on_screen` → `choose_with` (pty_controls.rs:976, returns once the prompt is gone :999) |
| `AnswerLands` | `answered` (pty_agents.rs:672), then `note_input` (prompts.rs:411-413) |
| `PersonTrust`, `PersonPrompt`, `PersonAllow`, `Decline`, `Interrupt` | a person's keys: terminals.rs `write` → `note_input` (:270); a spawner's Esc → `note_input` (spawn.rs:1516) |
| `Boot`, `ToolStart`, `AskQuestion`, `AskPermission`, `ToolEnd`, `TurnEnds`, `IdleNotice` | the agent's hooks (`CLAUDE_HOOK_EVENTS` inject.rs:7, `CODEX_HOOK_EVENTS` :28), each a `<ctl> hook <engine> <Event>` run (hook.rs:53) |

`PtySessionRow.tla`:

| Model action | Code (at the sync commit) |
|---|---|
| `Deliver` | `apply` → `fold`'s session-id and new-session clear (:1398-1422), plan (:1424), state arms; `apply` starts `read_rollout` (codex) or `read_claude_tasks` (claude, on UserPromptSubmit, PostToolUse, Stop, StopFailure, Interrupt) (:743-777) |
| `Save` (inside the steps) | `emit` (:1106) → `save_entry` (:1136) → `next_saved` (:1227) → `StoreOp::Sync` (:1161) |
| `Write` | the `pty-agent-store` thread (:1292) → `sync_pty_agent` (store/pty_agents.rs:166) |
| `Land` | `read_claude_tasks` (:946, session check :967), `read_rollout` (:918), `report_status` (:832) |
| `Boot`, `Prompt`, `ListTool`, `TurnEnds`, `NewSession`, `StatusLine` | the agent's hooks and its statusLine face; `Prompt` after a restart is `send_first_prompt`'s nudge (spawn.rs:1575, resume.rs:382) |
| `Down(TRUE)` | `shutdown` (runtime/mod.rs:754) → `server_stopping` (:267, save every entry, flush) → PTYs killed, `release` keeps the row (:430) |
| `Down(FALSE)` | a crash: the writer's channel is lost |
| `Up` | `resume_after_restart` (resume.rs:742) → `restart_skip` (:72) → `relaunch` (:260, `record_pty_resume` :306) → `launch_agent` seeding the entry from the row (terminals.rs:695-731) with `nudge_owed` |

Granularity: an action is one step only where the code makes it one. That
means one `apply` under the entries lock, one settle wake, one
`answered`, or one writer op. `answer_screen`'s `choose_with` and its
`answered` are two steps because the agent's hooks land between them. Each
hook's fold is one step, and its emission is another, because the server
folds it on its own connection.

## Bounds and what the models leave out

- `PtyAskFold`: 2 turns, tools `{"A", "B"}` (plus AskUserQuestion for claude),
  each asking at most once a turn, at most 2 hooks in flight, one idle
  Notification. `PtySessionRow`: 2 sessions, 2 turns, 1 stop or crash, 2
  reads or reports and 2 hooks in flight.
- In order, the agent's next step waits until the server folded its last
  hook. That holds while each report answers within `REPORT_BUDGET`. Beyond
  that, see `-async`.
- Out of both: hooks lost outright (a report that never reaches the server
  outside a restart), the codex app-server and its status, Antigravity's
  screen watcher, held messages and their drain, `owe_prompt` and
  `last_reply_stale`, background tasks (`pending_tasks`, `dead_task_ids`,
  `finished_task_ids`), titles, a person closing the tab (`forget`), and
  several agents at once.
- Out of `PtyAskFold`: `SessionEnd`/`/clear` mid-turn, compaction's
  `SessionStart`, `StopFailure` (folded like `Stop`), the toolless
  `PermissionRequest`, and claude's question asked through its own
  `PermissionRequest` (it reads as a permission ask, still asking).
- Out of `PtySessionRow`: the 15 s throttle of context-only saves
  (`context_only_change`, :1168), which can leave the row's context behind
  until the next save. Also a hook folded between `server_stopping`'s flush
  and the PTY kill, a resumed conversation forked under a new id, and the
  upsert on launch (it keeps the turn and resume count).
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
into this model. The ask stays open until the allowed call's `PostToolUse`
is sent (`allowed`). The agent waits on its hooks in order (`AgentReady`).
The `idle_prompt` Notification comes only after the settle ran.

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
   - `PtyAskFold-codex.FirstPromptLands`: codex pastes only at `Idle` (drop
     the `Starting` branch of `CanPaste`).
   - `PtySessionRow-claude.ResumeMatchesCut`: shutdown without the flush
     (`IF Fixed` for `IF graceful \/ Fixed` in `Down`).
   - `PtySessionRow-codex.ResumesItsConversation`: a `SessionStart` keeps
     an id already set (`p1 == IF psid = 0 THEN h.s ELSE psid`).
   - The rest fail on the code itself (findings 1-8) and pass under
     `-claude-fixed`.
3. Run `check.sh`. Update `expected.txt` only for a rule whose verdict the
   change was meant to move, and say so in the PR.
4. Move the sync commit (the hash in the `git diff` command above and below)
   forward only after you have read the covered code at the new commit and
   confirmed the models describe it.

Last confirmed against: `b48fa4954ee946cc6c7a61c2c0f650a4e3c7d4e1`.
