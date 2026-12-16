# Native chat and the status bar (GPUI)

Every capture here gets [the visual checklist](README.md#visual-checklist).

**Stub controls.** These are files in `<gc>` ([board-lead.md](board-lead.md)). `<gc>/<sid>/<name>` limits one to a session. An empty file applies to every turn; a number, to that turn only. Remove each after its step. <!-- src: crates/hyprlayer-e2e/src/bin/goal_claude.rs:169 -->
- **Asks.** `ask` is a Bash permission request plus an Edit and a Task tool call. `ask-question` asks "Ship it?" with Yes and No; a `questions` file replaces it.
- **Failures.** `crash`, `crash-once`, `crash-after`, `fail-turn`.
- **Holds.** `slow` waits for an interrupt, and `deaf` makes it ignore one. `hold` waits until a `release` file exists.
- **Queueing.** `queue`, `queue-drop`.
- **Telemetry.** `usage` (`<tokens> <window>`), `models` (a JSON array), `cost`.
- **`script`.** Raw stream-json lines emitted before the reply, with `{sid}` substituted. The stub never emits TodoWrite, TaskCreate or ExitPlanMode by itself, so use `script` for those:
  - TodoWrite: `{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu-todo","name":"TodoWrite","input":{"todos":[{"content":"A","status":"completed"},{"content":"B","status":"in_progress"},{"content":"C","status":"cancelled"}]}}]},"session_id":"{sid}"}`
  - Plan: the same with `"name":"ExitPlanMode","input":{"plan":"# P\n- a"}`.
  - Sign-in card: an assistant line with top-level `"error":"authentication_failed"`.

Start a session from the UI (an Agent tab, then type and Enter), or with `$C rpc $R spawn_session '{"request":{"workstreamId":"<ws>","prompt":"hi"}}'`. A session opens from the sessions popover. The sidebar paints no `sessions:<id>` rows.

## Sessions popover and archive
- **Drive.** On a workstream: `click status-sessions`, then `sessions:<sid>`.
  - Views: `sessions-view:archived`, and `sessions-filter` takes typing.
  - Archive: hover a row and click `sessions-archive:<sid>`. It shows only for a session that isn't open here and isn't working.
  - Restore or delete: `archived-restore:session:<sid>`, or `archived-delete:<key>` then `archived-delete-confirm`. `ctrl-shift-a` opens the archive.
- **Pass.** `state.extras.sessions` has `{open, view, current[].key, archived[].key}`, and `state.session.id` is the sid after a click. Check the side effect with `list_sessions '{"workstream_id":"<ws>"}'`.
- **Visual.** A 438 px popover with a caret, never taller than the window. The delete confirm is size Md.
- **Reach.** here.

## Send and the transcript
- **Drive.** `{"op":"type","text":"hi"}`, then `{"op":"key","keystroke":"enter"}`.
  - Row actions: `row:<id>:copy`, `row:<id>:rewind`, `row:<id>:time`, `row:<id>:link:<n>`, and the file hover card `file:<id>`.
  - Paging: past 120 items, `transcript:older` pages back. `pageup` and `ctrl-home` scroll, and `transcript:latest` jumps down.
- **Pass.**
  - Rows: `state.session.rows` gets a user row and an assistant row reading `counter is 1`, and `painted` is true.
  - Copy: under record it sets `state.session.copied`.
  - Rewind: puts the text back in `composer.text`.
  - Paging: `window.start` falls, and `following` turns false after scrolling up.
- **Visual.** Rows don't overlap. Code blocks scroll sideways and don't widen the pane. Text is crisp at 2x.
- **Reach.** here.

## Permission card
- **Drive.** Control `ask`, send, then `click permission:perm-<turn>:allow|session|deny`.
- **Pass.** `state.session.pendingPermission` goes from set to `null`, and the turn ends with `counter is n`. After `session`, the next Bash runs with no card.
- **Reach.** here.

## Question card
- **Drive.** Control `ask-question`, send, then `question:q-<turn>:option:0` and `question:q-<turn>:submit`. The card also has `:other`, `:back` and `:skip`.
- **Pass.** `composer.question` has `{step, answers, submitted}`, then `pendingQuestion` is `null`.
- **Reach.** here.

## Sign-in card
- **Drive.** A `script` with the `authentication_failed` line, then `auth:<row id>:retry` or `auth:<row id>:settings`.
- **Pass.** A row has `auth:true`, then `retrying:true`. `:settings` opens Settings → harness.
- **Reach.** here. The stderr `/login` variant needs a real logged-out claude (shared).

## Plan card and preview
- **Drive.** A `script` with ExitPlanMode, then `click plan:<toolUseId>`. `preview:close` closes the preview.
- **Pass.** A row of kind `plan`. `state.session.preview` is `{toolUseId, loaded:true}`.
- **Visual.** The preview is a side pane at 45% width, not a float.
- **Reach.** here.

## Queue, steer, interrupt and Stop
- **Drive.** Control `slow`.
  1. Send A, then B. B shows as `queued:0`.
  2. `queued:0:cancel` cancels it.
  3. `ctrl-enter` steers.
  4. `escape` (or `ctrl-.`) interrupts, and `composer:stop` hands queued text back to the draft.
- **Pass.** `state.session.queued` has length 1, then 0. After an interrupt, `kinds` gets `interrupted`. `<gc>/<sid>/stdin.log` has the steered line.
- **Visual.** A queued row reads "Queued" and a steer reads "Steering". The Stop button shows while the turn runs.
- **Reach.** here.

## Composer, `/` menu and mode
- **Drive.**
  - The `/` menu: type `/`, then `escape`, `enter`, or `composer:suggestion:<n>`. `/model`, `/effort` and `/permissions` open the status bar's menu. `/vim` is refused.
  - Mode, before the start: `composer:mode`, then `composer:mode:<stage>`.
  - Clear: `composer:clear` or `ctrl-shift-k`. On a live session, confirm with `clear-context-confirm`.
- **Pass.**
  - The menu: `composer.menu` is `{kind, query, active, rows}`, and the controls open `state.shell.controls.open`.
  - `/vim`: `composer.error` is `/vim only works in the Claude Code terminal UI.`
  - Clear: gives a new session, or an unstarted one.
- **Visual.** The menu floats above the box, and its rows aren't clipped by the transcript. The clear dialog is size Md.
- **Reach.** here.

## Attachments and doc chips
- **Drive.**
  - Files: `{"op":"pick","path":…}` first, then `composer:attach` and `composer:attach:files`.
  - Drop: `{"op":"drop","id":"composer:input","paths":[…]}`.
  - Paste: `clipboard {image}`, then `paste`.
  - Library: `composer:attach:library` opens the docs browser (`ws-docs-row:<id>`, `ws-docs-attach:<id>`; size X2). It shows on a git project only.
  - Docs: `attach_workstream_doc` adds `doc-chip:<path>`, removed with `doc-detach:<path>`.
- **Pass.** `composer.attachments`, `composer.docs` and `composer.library.rows[].attached`. The sent row lists the attachments.
- **Reach.** here.

## History, drafts and kept unsent
- **Drive.**
  - History: `alt-up` and `alt-down`, `history:bar:<n>` (hover shows `history:preview`), and `history:more`.
  - Drafts and unsent: type without sending, or queue while `slow`. Then `{"op":"quit"}` and relaunch.
- **Pass.** `composer.history`. After the relaunch, `native-drafts.json` and `native-unsent.json` exist in `<run>/client/config/`, and `composer.text` and `queued` come back.
- **Visual.** The history preview is a 288 px float.
- **Reach.** here.

## Sync notice
- **Drive.** A second client on the same session (a second `attach` profile) sends while this one holds a draft. Then `composer:pull`, `composer:send-anyway` or `composer:dismiss`.
- **Pass.** `composer.notice`.
- **Reach.** here, with two clients.

## Activity, background tasks and the subagent drawer
- **Drive.** Control `ask` leaves a Task running. Click `composer:background`, `drawer:row:<n>` and `drawer:minimize`.
- **Pass.** `composer.activity`, `composer.background` (labels), and `composer.drawer` (`agents`, `rows[].title`, `rows[].workstream`, `expanded`). `rows[].workstream` names a child's workstream when it isn't the drawer's own.
- **Lead.** The Lead's chat, on its page and in the dock, carries the same drawer: every working or waiting agent spawned by any Lead row of the project, PTY or chat. The dock's copy is `state.shell.lead.drawer`. A row opens that agent's tab in its workstream.
- **Visual.** The background list is a 288 px float. The drawer sits above the composer without covering the send button.
- **Reach.** here.

## Handoff banner
- **Drive.** Control `usage` at `130000 200000`, send, then `handoff:action` or `handoff:dismiss`.
- **Pass.** `composer.handoff` is `{mode:"suggest", percent:65}`. The action queues `/create_handoff`.
- **Reach.** here.

## Tasks panel
- **Drive.** A `script` TodoWrite with completed, in_progress and cancelled items. Then `slow` at `2` and a second turn shows the spinner.
  - #447: a TaskCreate whose result has `"is_error":true`, or no result at all.
  - `tasks:header` or `ctrl-shift-j` folds the panel.
- **Pass.**
  - Rows: `state.session.tasks[].status` includes `cancelled`, and `tasksDone` is `2/3` (#446).
  - Spinner: `tasks:spinner` shows only while the turn works with an in-progress row.
  - #447: the failed or result-less TaskCreate is gone once the turn ends.
  - Fold: `tasksCollapsed` flips.
- **Visual.** It sits in the aside's Changes view, not under Plan or Goal. A cancelled row is struck through and muted, with no check.
- **Reach.** here.

## Pinned prompt chips
- **Drive.** Pin a prompt ([library.md](library.md#prompt-editor)), then `click prompt-chip:<n>`.
- **Pass.** `state.extras.chips` has the name. A click fills `/slug ` or runs the prompt.
- **Reach.** here.

## Tab badges
- **Pass.** `state.extras.badges` has `{spawnedBy, presence}`, shown as `badge-spawned-by:<pane>` and `badge-presence:<pane>`.
- **Reach.** Spawned-by: here, from an MCP `spawn_agent` ([board-lead.md](board-lead.md)). Presence: here, with a second client.

## Status bar controls
- **Drive.**
  - Context: control `usage`, then `click status:ctx`.
  - Permission: `status:permission`, then `status:permission:<mode>`.
  - Effort: `status:effort`, then `status:effort:<key>`.
  - Model: `status:model`, then `status:model:<key>`, `status:model:more:<group>` or `status:model:harnesses`.
- **Pass.** `state.shell.controls` has `{harness, context, permission, model:{label, active}, effort, open, cursor, probes, goal}`. Read it back with `list_sessions`.
  - In the container, codex and opencode paint `status:model:empty:<group>`, reading `Not installed`.
- **Visual.** The menus anchor bottom-right. The model menu is 176–352 px wide and at most 60% of the window tall, and the context popover is 256 px.
- **Reach.** here. A terminal agent's pick uses the same controls; a real claude TUI needs `shared`, PTY_CLAUDE `--stub-tui` covers it in E2E.

## Model menu wheel (#442)
- **Drive.**
  1. Write `models` with 30 or more entries.
  2. `click status:model`, then `status:model:more:claude`.
  3. `find status:model:menu` gives B, and `find status:model:harnesses` gives the last row.
  4. `{"op":"scroll","from":{"x":<B's centre x>,"y":<B's centre y>},"lines":-3}` 100 times, then again from `(B.x + 20, B.bottom - 8)`, the strip over the composer. `scroll` takes a point, not an id.
  5. Then `+3` 100 times.
- **Pass.**
  - B fits: its height is at most 0.6 × the window's height, and its bottom sits above `status-bar`'s top.
  - Before the scroll, the last row's bottom is below B's bottom. After it, the last row's bottom is at or above B's bottom and the first row is above B's top. Scrolling back reverses it.
  - The transcript doesn't move: `state.session.window`, `following` and a `row:<id>`'s bounds stay the same.
  - If `find` says a clipped row is not painted, use `ids` membership.
- **Visual.** The menu stays above the composer while it scrolls, and the wheel never scrolls the chat behind it.
- **Reach.** here. This live check is #442's only proof: its unit test went with #456.

## Lead-replaced notice
- **Drive.** On a Lead tab whose Lead row was replaced, `click lead-replaced:open`.
- **Reach.** here (Restart Lead, [board-lead.md](board-lead.md)).
