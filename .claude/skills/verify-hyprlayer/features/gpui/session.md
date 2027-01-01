# Native chat and the status bar (GPUI)

Every capture here gets [the visual checklist](README.md#visual-checklist).

**Stub controls.** These are files in `<gc>` ([board-lead.md](board-lead.md)). `<gc>/<sid>/<name>` limits one to a session. An empty file applies to every turn; a number, to that turn only. Remove each after its step. <!-- src: crates/hyprlayer-e2e/src/bin/goal_claude.rs:169 -->
- **Asks.** `ask` is a Bash permission request plus an Edit and a Task tool call. `ask-question` asks "Ship it?" with Yes and No; a `questions` file replaces it.
- **Failures.** `crash`, `crash-once`, `crash-after`, `fail-turn`.
- **Holds.** `slow` waits for an interrupt, and `deaf` makes it ignore one. `hold` waits until a `release` file exists; with `lifecycle` too, a message sent meanwhile stays "Queued" until the stub reads it, as with a real claude.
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

## Folded tool runs (#551, #555, #559)
- **Drive.** Write `<gc>/script` with stream-json lines, one assistant `tool_use` then one user `tool_result` per call: two `Bash` calls, a `system` `task_notification` line between a call and its result, then a `Read`, then the reply text (the shape `crates/hyprlayer-e2e/tests/gpui_transcript.rs` builds). Send a message. The header's `<gid>#toggle` is not tracked, and `click row:<gid>` lands on the row's centre, which misses the header once a thumbnail sits under it: take `row:<gid>`'s bounds from `find` and click the header line with `{"op":"drag","from":{"x":<x+44>,"y":<y+9>}}` (no `to`: a press and release in place). The same point folds it again. An `Edit`, `Write`, `MultiEdit` or `NotebookEdit` call, a question, a subagent or a skill breaks the run.
  - Live tail: control `queue` (one `sleep 600` Bash, held) and send once. The stub can't hold a tail of two or more calls.
- **Pass.** `state.session.rows` has one `kind:"group"` row whose id is its first call's and whose `text` is `"<label> (<n> rows)"`: `Ran 2 shell commands, read 1 file (3 rows)`. Parts follow the order each kind first appeared, and a shell call always reads "shell commands". A lone call is a group of 1. The task notification doesn't split the run. With `queue` the group reads `Running 1 shell command… (1 rows)` with `running:true`. Under `ask` the asked Bash is a group of 1, forced open while the card waits. `row:<gid>`'s height from `find` grows when it opens (128 to 357 logical px for three calls and an image) and comes back when it folds. There is no open or closed field in `state`.
- **Visual.** One row with a spinner while live, the counted label, "N failed" with an error mark when a call failed, and a chevron. Open, the calls list under it. Collapsed, a `Read` image shows as a thumbnail under the header.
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

## Queue, send now, interrupt and Stop
- **Drive.** Control `slow`.
  1. Send A, then B with `enter`. B shows as `queued:0` and is handed to the harness, which reads it at its next step. With a card open it waits for the answer.
  2. `queued:0:cancel` cancels it.
  3. `cmd-enter` (`ctrl-enter` on Linux) cuts the reply and answers the draft next; with an empty box, the queued messages.
  4. `escape` (or `ctrl-.`) interrupts, and `composer:stop` hands queued text back to the draft.
- **Pass.** `state.session.queued` has length 1, then 0. `kinds` gets no `interrupted` after any of these: only another agent's cut or a goal's (`stop_agent`, a goal's stop or cap) shows that row. `<gc>/<sid>/stdin.log` has the message, and for send now an `interrupt` line naming it.
- **Visual.** Every waiting row reads "Queued". The Stop button shows while the turn runs, and the send button's tooltip reads "Queue (↩) or send now (⌘↩)".
- **Reach.** here. A real command moving to the background needs a real claude or OpenCode (shared).

## Composer, `/` menu and mode
- **Drive.**
  - The `/` menu: type `/`, then `escape`, `enter`, or `composer:suggestion:<n>`. `/model`, `/effort` and `/permissions` open the status bar's menu. `/vim` is refused.
  - Mode, before the start: `composer:mode`, then `composer:mode:<stage>` (`general|research|plan|implement|validate`). The tab badge `tab-mode:<tab>:<stage>` in `ids` names the mode, and so does the composer dump's `stage` (`state.shell.tabs…view.composer.stage` on an unstarted tab); `modeCursor` is there while the menu is open.
  - Shift-Tab, before the start (#563): with `composer:input` focused, `key shift-tab` steps the mode general → research → plan → implement → validate and wraps. Each answer has `handled:true` and focus stays in the composer. On a started session's page the stage cycle lets Shift-Tab through and GPUI's focus-back takes it (`handled:true`): from `composer:input`, one `key shift-tab` then `key enter` opens the nearest thumbnail above (#560).
  - Mode after the start (#528): `composer:mode` still opens the menu, read-only, with the footer `composer:mode:locked`. A row click changes nothing.
  - Mode tooltip (#528): hover another id, then `hover composer:mode` and wait about 1 s.
  - Clear: `composer:clear` or `ctrl-shift-k`. On a live session, confirm with `clear-context-confirm`.
- **Pass.**
  - The menu: `composer.menu` is `{kind, query, active, rows}`, and the controls open `state.shell.controls.open`.
  - `/vim`: `composer.error` is `/vim only works in the Claude Code terminal UI.`
  - Clear: gives a new session, or an unstarted one.
  - Mode: after the pick, `tab-mode:<tab>:<stage>` follows it. After Shift-Tab presses the badge and `composer.stage` follow each press, a `type` still lands in `composer.text`, and `state.shell.workstream.stage` settles on the last stage about 500 ms after the last press. Started: `composer:mode:locked` is painted, and after `composer:mode:plan` then `escape` the badge is unchanged.
  - Tooltip: one `tooltip:<Label>. <purpose>. <rules>` id, before and after the start. A claude General chat reads `tooltip:General. Open chat outside the spec flow. Asks before edits and commands`; Research reads `tooltip:Research. Maps how the code works today into a research doc. Edits files; asks before commands; never pushes`. The rules follow the harness: codex's sandbox, and OpenCode's own permission settings.
- **Visual.** The menu floats above the box, and its rows aren't clipped by the transcript. The clear dialog is size Md. The mode menu is 288 px wide with a purpose line under each mode; started, the other modes are greyed and the footer reads "A chat keeps its mode once it starts. Start a new chat to switch." The tooltip has a bold label, the purpose, then the rules muted.
- **Reach.** here. Another harness's rules string needs codex or opencode (shared).

## Chat as a Workshop agent (#804)
- **Setup.** Put `<name>.md` agents in the repo's `.claude/agents/` before the client opens it. Use one good one with a `model`, `effort` and `permissionMode`, one with broken YAML, and one set to Draft in the Workshop.
- **Drive.**
  - Pick, before the start: type `@`, or `composer:attach` then `composer:attach:agent`. Type part of the name and `enter`, or click `composer:suggestion:<n>`. `composer:menu:edit-agents` opens the Workshop.
  - Override: after the pick, `status:effort` then `status:effort:<key>`.
  - Remove: click `composer:agent-chip:<key>`, or `backspace` right after the chip.
  - Blocked: pick the broken agent.
  - Start: type a message, then `composer:send`. `hover status:agent`, then click it.
  - Helper, in a started Claude chat: type `Ask @<name>`, `enter`, the rest, then `composer:send`.
- **Pass.**
  - Menu: `composer.menu.rows` lists agents above files. The draft is absent, and the broken one is listed.
  - Pick: `composer.agentChips` is `[{key, name, start, end}]`, and `state.shell.controls` takes the agent's `model`, `effort` and `permission`. An override stays. Nothing is sent, and Send with only a chip or a bare `@` starts nothing.
  - Blocked: `composer:agent-warn` is painted, `composer.agentBlock.message` says why, and Send starts nothing.
  - Started: `status:agent` and `transcript:agent-chip` are painted, `state.shell.controls.agent.name` is the agent, the tooltip names it, and the click opens it in the Workshop.
  - Helper: `transcript:helper-chip:…` is painted, and `<gc>/<sid>/stdin.log` has the name as `@"<name> (agent)"`.
- **Visual.** A chip is at most 180 px wide and cuts a long name with an ellipsis.
- **Reach.** here, on the stub claude. Whether the model follows the agent's prompt needs a real login (shared). A server without the feature lists only files.

## Chat as a limited agent (#808)
- **Setup.** In the Workshop's Permissions ([settings.md](settings.md#agents-library-and-editor)), turn off `agent-network` on one agent, `agent-outside` on a second and both on a third, give a fourth an Ask rule on `Bash(git push:*)`, and a fifth a Deny rule on `Glob`.
- **Drive.**
  - Blocked on Claude: pick the agent with the `Glob` rule, type a message, then `composer:send` and `enter`.
  - Blocked on OpenCode: pick the offline agent with `@`, switch to an OpenCode model with `status:model:<key>`, type a message, then `composer:send` and `enter`.
  - Allow: click `composer:agent-warn:allow-network`, then `composer:send`. Open a new tab and pick the agent again.
  - Another provider: switch the model back to Claude before the start.
  - Codex: pick the agent with the Ask rule. Then pick the offline one, and change `status:permission` from Default to `acceptEdits`.
- **Pass.** `composer.agentBlock` is `{message, removable, canAllowNetwork}`.
  - Blocked: `composer:agent-warn` is painted, and `list_sessions` gains no row. `message` is `Claude can't enforce the deny rule "Glob" for "<name>".`, or `OpenCode can't keep this agent offline`. Antigravity reads the same with its own name.
  - Allow: the line goes, `composer.allowNetwork` is true, and the chat starts. The agent stays offline in the Workshop, and the new tab is blocked again. Changing provider before the start drops the choice.
  - Worktree only, or both limits, on OpenCode: blocked, with no Allow network.
  - Claude and Codex on macOS or Linux: the offline agent isn't blocked. On Windows they can't keep either limit, and the line says so.
  - Codex: blocked with an Ask rule, in Default mode with either limit, and when kept in its worktree with the network on. Accept edits clears only the second.
- **Visual.** One line above the composer, with Allow network at its end. The agent's chip isn't tinted for a limit.
- **Reach.** here for the Claude block and the Workshop. Allow network and the other lines need OpenCode and Codex, which the container lacks (shared). `cargo nextest run -p hyprlayer-e2e --features gpui --test e2e_gpui -E 'test(/^gpui_chat_agent_protections::/)'` covers the lines, and `chat_agent_protections` the limits. Whether a real CLI's sandbox holds needs a login (shared).

## Attachments and doc chips
- **Drive.**
  - Files: `{"op":"pick","path":…}` first, then `composer:attach` and `composer:attach:files`.
  - Drop: `{"op":"drop","id":"composer:input","paths":[…]}`. An image is copied in; any other file attaches by path. Name one `Screenshot <date> at <time>.png` to cover a path with spaces.
  - Paste: `{"op":"clipboard","image":"<abs png>"}` (answers `images: 1`), then `paste` (answers `attached: true`). Any format is re-encoded to PNG.
  - Library: `composer:attach:library` opens the docs browser (`ws-docs-row:<id>`, `ws-docs-attach:<id>`; size X2). It shows on a git project only.
  - Docs: `attach_workstream_doc` adds `doc-chip:<path>`, removed with `doc-detach:<path>`.
- **Pass.** `composer.attachments` (`[{path, name, kind}]`, under `state.shell.tabs…view.composer` on an unstarted tab), `composer.docs` and `composer.library.rows[].attached`.
  - Images (#535): a pasted image is stored as `<worktree>/.hyprlayer/attachments/<8hex>-pasted-image.png`, a dropped one as `<8hex>-<its name>`, both `kind: "image"`. A PNG or JPEG paints the tray thumbnail `attachment-thumb:<stored path>`; a GIF or WebP gets an icon.
  - Sent: the user row reads `… [N attached]`. Since #556 a sent row paints `gallery:<row>` and one `image:<row>:<stored>#thumb` per image (about 96 px tall), whatever the count, and `gallery:<row>#toggle` only with two or more, and `session.images[]` has each stored path `shown` at its own size.
- **Visual.** A 22 px thumbnail at the start of each tray chip. Each chip (`composer:attachment:<n>`) ends in its own remove button (`composer:attachment:<n>:remove`).
- **Reach.** here: the stub takes images too. A real claude reading them is shared.

## Images in the transcript (#535)
- **Drive.** Make a reply name an image: the stub's `script` with an assistant line such as `Here: ![s](/abs/shot.png)`, or ask a real claude to repeat an absolute path. A path is picked up as an absolute bare path, a markdown image (relative allowed), or a finished `Read` of an image file; not inside a code fence or a URL. Extensions png, jpg, jpeg, gif, webp. A path with spaces needs quotes or a `Screenshot `/`CleanShot `-style name.
  - Card, for one image an assistant reply names: `image:<row>:<path>`, its `#toggle` (minimise), `#preview` (opens the lightbox) and `#external` (Open externally, under record).
  - Thumbnails (#556), for user rows, tool results and two or more paths in a reply: `gallery:<owner>` and `image:<owner>:<path>#thumb` per image, or `image:<owner>:<path>@<tool call id>#thumb` for a `Read` whose own picture the harness kept; `gallery:<owner>#toggle` only with two or more. A finished `Read` of an image is owned by its folded run's id while the run is collapsed, and by the call's own row while it is open. A `Read` image a reply also names shows once, in the reply.
  - Lightbox: `image-lightbox`, `image-lightbox-prev|next` (more than one image), `image-lightbox-external`; `key left|right` step, `escape` closes.
  - Keyboard (#556, #558, #560): `key tab` reaches the thumbnails, and `key enter` or `key space` on a focused one opens the lightbox: the thumbnail handles key-down itself, which the bridge's key-down-only `key` reaches. `escape` returns focus to the thumbnail that opened it, so `key shift-tab` then `key enter` opens the one before.
- **Pass.** After a click or Enter on a `#thumb`, `imageLightbox` is `{index:<its position>, count}`; after `escape` it is `null` and the focus is back on that thumbnail. `state.session.images[]` is `{path, state: shown|failed|loading, width, height, reason, label, fullFailure, minimized, cached, read, colors}` for each picture near the view: `read` is the tool call it belongs to, `null` for the file itself, and `colors` gives the centre pixel of each cached size (`{thumb: "c81e1e", full: …}`), so two versions of one path can be told apart; `imageLightbox` is `{index, count}` or `null`; `imageStrips["gallery:<row>"]` has `{scrolled, overflow}`; `imageCache` (also top-level `state.imageCache`) has `{bytes, budget, peak, entries, pinned, evicted, refused, multiFrame}`. A path the session never named reads `unreferenced`.
- **Visual.** A card's preview fits 560×320 at the image's ratio and is never scaled up. Thumbnails are 96 px tall. The lightbox is size X4.
- **Reach.** here. `crates/hyprlayer-e2e/tests/gpui_session_images.rs` is the scenario.

## Image failure chips (#535)
- **Drive.** Name a file over 10 MiB (`cp` a PNG, `truncate -s 11534336`), a `.webp`, or a path that doesn't exist. Click the chip (`image:<row>:<path>`).
- **Pass.**
  - Too large: `{state:"failed", reason:"tooLarge", label:"Image too large to preview (11.5 MB)"}` (decimal MB). No `#external`, and a click leaves `imageRetries`, `effects` and `imageLightbox` unchanged.
  - Can't preview: `reason:"unsupported"`, label "Can't preview this kind of image" (every WebP, a wrong magic number, an unknown extension).
  - Missing: `reason:"missing"`, "File not found". Create the file and click: `imageRetries` rises and the image shows.
- **Visual.** A one-line chip with an image glyph, the path in mono and the label muted. A user message that names the path gets the same chip.
- **Reach.** here.

## Sent images across a restart (#535)
- **Drive.** Send a pasted and a dropped image. Then:
  1. `{"op":"quit"}`, relaunch the client, open the workstream and `key ctrl-home`.
  2. `kill -9` the server's own pid and serve it again; wait for `connected`.
  3. Quit and relaunch the client again, so its image cache is empty and the new server must serve the images from the session log.
- **Pass.** After each step, `state.session.id` is the same, the sent row's `gallery:<row>` is painted, and every stored path in `session.images` is `shown`. The log carries them in `UserMessage.attachments`; `sent_docs` is in memory only.
- **Reach.** here, in socket mode: SKILL.md has the server kill and `serve`.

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
  - The drawer: `drawer:strip` expands it, `drawer:minimize` folds it, `drawer:row:<n>` opens a child's tab or toggles a run's detail (`drawer:detail:<n>`), and `drawer:answer:<n>` shows on a row that needs you.
- **Pass.** `composer.activity`, `composer.background` (labels), and `composer.drawer`, absent while it has no rows: `{expanded, agents:"N agent(s)", needsYou, ticker:"<title> · <step>", rows:[{title, workstream, harness, step, ask, open, timed}]}`. `rows[].workstream` names a child's workstream when it isn't the drawer's own. A terminal child's `step` is its activity on one line, whitespace collapsed (#553), while `list_pty_agents` keeps the raw `activity` with its newlines.
- **Visual.** The background list is a 288 px float. The drawer sits above the composer without covering the send button: its bottom is at or above `composer:input`'s top.
- **Reach.** here. The Lead's copy is [board-lead.md](board-lead.md#lead-chat-agent-drawer-531).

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
- **Drive.** Open a replaced Lead's chat from wherever the app lists it. It shows in the board's panel, never in a tab. Then `click lead-replaced:open`.
- **Pass.** `state.shell.lead.view.past` is `true`, then `false` with `view.session` the current Lead's.
- **Reach.** here (Restart Lead, [board-lead.md](board-lead.md)).
