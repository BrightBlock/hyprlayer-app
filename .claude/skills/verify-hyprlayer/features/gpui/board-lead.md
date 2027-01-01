# Board, workstreams and the Lead (GPUI)

Every capture here gets [the visual checklist](README.md#visual-checklist). Seed a git project ([projects.md](projects.md)). `<gc>` is the stub's control dir: `$R/srv/goal-control` in socket mode, `/home/e2e/goal-control` in ssh mode.

**The stub as a Lead.** `goal_claude` can be a claude Lead. It launches, answers with `counter is N`, gives Remote Control `https://claude.ai/code/session_e2e_lead`, and logs `argv.log` and `agents.log` under `<gc>/<sid>/`. It never calls an MCP tool by itself. Whatever the Lead would do (spawn, `queue_add`, `notify_user`), the sweep does as the Lead, through `hyprlayer-server mcp` with the Lead's env:
```bash
$C sh $R 'env -i $(cat <gc>/<lead sid>/agent-env) /opt/hl/hyprlayer-server mcp' <<'EOF'
{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"sweep","version":"0"}}}
{"jsonrpc":"2.0","method":"notifications/initialized"}
{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"spawn_agent","arguments":{"prompt":"hi","title":"watched","stage":"general","harness":"claude","workstream_id":"<ws>"}}}
EOF
```
Take the env from the session's own `<gc>/<sid>/agent-env`: the top-level `<gc>/agent-env` is the latest launch's, often a one-shot's with no token. A token dies with its session's process, a server restart included (`agent_control_denied: … the agent that held this token has exited`); send that session a message to relaunch it, then read the file again. `crates/hyprlayer-e2e/tests/gpui_lead_ask.rs` drives the same calls. With `"harness":"claude"` the child is a chat, which the stub finishes at once; leave `harness` out (with the multiplexer on, a PTY child) or `touch <gc>/hold` first to keep a child busy for the [Lead's drawer](#lead-chat-agent-drawer-531). The sweep needs agent access at Full ([settings.md](settings.md#agent-access)).

## Board page
- **Drive.** `click projects:<path>`, then `board-view-triage|board|table`.
  - Columns are `column:planning|implementing|waiting|review|merged`. A card is `card:<id>`, and its fold is `card-fold:<id>` with `card-child:<id>` below it.
  - `board-new` opens the create dialog.
- **Pass.** `state.shell.board.view`. `state.shell.board.columns.<col>` lists the workstream ids. `branches` reads "N branches active", counting distinct branches, so two workstreams on main read "1 branch active". `board-page` shows once the project has an active workstream.
- **Visual.** Columns line up with no card overflowing its column. A busy column dot has its ring.
- **Reach.** here. A card's PR summary needs `gh`. A child workstream needs a `create_workstream` through MCP with a parent.

## Card menu
- **Drive.** `right_click card:<id>`, then `menu:attach-pr|change-pr|detach-pr|run-until-met`. Run until met shows only while a tab carries a plan.
- **Pass.** The items show in `ids`. Run until met opens a goal tab in `state.shell.tabs`.
- **Visual.** A floating menu over the card, not cut off by the column.
- **Reach.** here for the menu. The PR items need `gh`.

## Project picker
- **Drive.** `click project-picker`, then `project-picker:<path>`. This needs a second project.
- **Pass.** `state.shell.board.picker` is `{open:true, checked}`, and the route changes after the pick.
- **Visual.** A popover at least as wide as the title, at most 320 px tall.
- **Reach.** here.

## Blank board
- **Drive.** A project with no active workstream: `board-blank-new`, `board-blank-restore` (only when one is archived).
- **Pass.** `state.shell.board.blank` is `{title, action, archived}`.
- **Reach.** here. Once a Lead has started, its own workstream keeps the board from being blank.

## Board table
- **Drive.**
  - Open it: `board-view-table`, then `table-rows-workstreams` or `table-rows-agents`.
  - Rows: `click table-row:<key>`, then `table-details` and `table-detail-close`. Tooltips: hover `table-harness:<key>` or `table-context:<key>`.
  - A chat row's key is its session id, and a terminal row's is its terminal id. Opening an agent from the table is a double click, which the bridge can't send.
- **Pass.**
  - `state.shell.board` has no rows, so read them from `ids`. Any chat row paints `table-harness:<sid>`, whose tooltip reads "Claude · <model>".
  - #440: a hooked `claude-code` terminal row paints `table-harness:<T>`, which shows claude's mark. Before #440 the cell had no id and read "Claude…".
  - TASKS: a chat row's comes from the server glance. Feed it with the stub's `script` control emitting a TodoWrite ([session.md](session.md#tasks-panel)). A terminal row's tasks come from `list_pty_agents`. The cell has no id, so check it from a capture.
- **Visual.** Narrow pages drop TASKS first, then CONTEXT, then AGENT. No cell text runs into the next column.
- **Reach.**
  - Chat rows are here, and PTY_CLAUDE ([terminal.md](terminal.md)) gives a hooked terminal row for the #440 mark.
  - A terminal row's TASKS needs a real claude, codex or opencode (shared).

## Create workstream (#461)
- **Drive.** Open it: `board-new`, `board-blank-new` or `ctrl-shift-n`, then type the title.
  - Branch: `create-new-branch` or `create-branch:<name>`. Prefix: `create-prefix`, then `:<prefix>`. Base: `create-base`, then `:<branch>`.
  - Place: `create-where:worktree|here`.
  - Submit with `create-submit`, or `create-go` when the branch already has a workstream.
  - A dirty checkout offers `create-dirty`, then `create-discard` and `discard-confirm`.
- **Pass.** `state.shell.createWorkstream` has `{pick, place, mode, hint, owner, primary:{id, label, enabled}, pending, error}`, and the route moves to the new workstream.
- **#461.** Start the Lead first (below): it makes its own in-place "Lead Engineer" workstream. Then open the dialog on `create-branch:main`.
  - Expect `owner:null`, `primary.id:"create-submit"` and `place:"here"`.
  - Submitting works. Before #461, `create-go` pointed at the Lead's workstream.
- **Visual.** Size Md. While busy the primary button is disabled and its label names the step ("Provisioning worktree…"), and Esc does nothing.
- **Reach.** here.

## Rename workstream
- **Drive.** `right_click workstreams:<id>`, `menu:rename`, type, optionally `rename-branch-toggle`, then `rename-submit`.
- **Pass.** `state.shell.renameWorkstream` has `{title, offered, on, pending, error}`. Read it back with `$C rpc $R list_workstreams '{"project_path":"<p>","include_archived":false}'`.
- **Visual.** Size Md.
- **Reach.** here.

## Archive workstream
- **Drive.** `right_click workstreams:<id>`, `menu:archive`, then `archive-confirm`. A failing archive script (set it with the `project-settings` op) offers `archive-skip`. An archive with a working tab asks `stop-archive-confirm` first: use the stub's `hold` control.
- **Pass.** `state.shell.archiving` and `card-archiving:<id>` while it runs. Then the toast reads "Archived" and the id is in `state.shell.archived`, out of the columns.
- **Visual.** Size Md, with a busy confirm.
- **Reach.** here.

## Attach PR
- **Drive.** `menu:attach-pr`, then type into `attach-pr-input` and `click attach-pr-row:<n>`.
- **Pass.** `list_workstreams` `item.prNumber`. If Settings → Git → Archive on merge is on, the server archives any workstream once its PR merges, shown or not, unless it has uncommitted or unmerged work or a busy agent (#799): the row leaves the sidebar, and a shown one returns to the board.
- **Visual.** Size Md, with an `attach-pr-loading` spinner.
- **Reach.** `gh`.

## Lead dock and ask bar
- **Drive.** On a git project's board the dock shows before the Lead starts. `click lead-dock-input`, then one `key` per character (`space` for a space), then `key enter` or `click lead-ask-send`. `type` and `paste` answer `no session is open` here and in the expanded dock's `composer:input`: the bridge reaches only a tab's composer. `shift-;` types `;`, so keep `:` out of a typed prompt.
- **Pass.** `state.shell.lead` has `sending:true`, then `ask:""`. `session` gets an id, the dock opens (`dock:"open"`), and `reply` holds `counter is 1`.
- **Visual.** Send stays disabled while sending. The collapsed header shows the latest reply and its age.
- **Reach.** here.

## Expanded dock and Lead panel
- **Drive.**
  - Open: `lead-dock-expand`. Close: `lead-dock-minimize`. Resize: drag `lead-panel-edge` by 80 px.
  - Keys: `ctrl-shift-l` toggles the panel. `ctrl-shift-e` toggles the chat on the board; from a workstream it opens the board expanded, and a second press goes back.
  - The Lead's chat has no tab or page. Search, the sessions list, Home, notifications, the sidebar row and a route to its workstream all end here, with the panel open and the keyboard in it.
  - Ordinary agents and tabs in the Lead's workstream: `status-sessions` while expanded lists them, tabs with no agent as `sessions:tab:<id>`. One opens that workstream's page, which goes back to the board with its last tab.
  - Queue: `$C rpc $R add_lead_queue_item '{"project_path":"<p>","title":"t","summary":"s"}'`.
  - Remote Control: `lead-dock-remote`, then `lead-dock-open` and `lead-dock-copy` under record.
- **Pass.**
  - Dock: `dock` goes `growing`, `open`, `shrinking`, `closed`. `chat` holds the rows (only the rows since #531; the drawer is `drawer`) and `width` rises 80.
  - Panel: `queue` lists the item as `lead-queue:<id>`, `running` lists `lead-running:<ws>`, and `host.cores > 0` with `lead-host:cpu|memory|swap`.
  - Remote Control: `remoteUrl` is set and `state.effects` gets the open or copy.
- **Visual.** It slides over the board, and a spinner shows until the chat loads. Meters stay inside the panel at 2x.
- **Reach.** here. The queue's move and remove buttons have no id.

## Lead chat agent drawer (#531)
- **Drive.** Start the Lead, then have it spawn a child that stays busy:
  - A real claude Lead (shared): ask it to call `spawn_agent` once with the workstream id, a title and a prompt that runs `sleep 150`.
  - The stub Lead: the MCP heredoc above as the Lead, with a held chat child or a PTY child kept working (`hold` typed into PTY_CLAUDE, [terminal.md](terminal.md)).
  - Then `lead-dock-expand`, `drawer:strip`, `drawer:minimize`, `drawer:strip`, `drawer:row:0`.
- **Pass.** `state.shell.lead.drawer` (the expanded chat's `composer.drawer`, `null` until it has a row) reads `{agents:"1 agent", rows:[{title, workstream:<child's workstream title>, harness, step, ask:null, timed:true}]}` within seconds of the spawn. `expanded` follows the strip and minimize, and `drawer:row:0` is painted only while expanded. The row's click routes to the child's workstream with its tab open (`state.shell.route.workstream`, the tab's title in `state.shell.tabs`). A child of a replaced Lead row still counts; a finished one drops out. A terminal child's `step` is one line, whatever its activity holds: a heredoc's newlines collapse to spaces (#553), while `list_pty_agents` keeps them in `activity`. The stubs never send a multi-line command; pipe a `PreToolUse` with `"tool_input":{"command":"cat <<EOF\na\nEOF"}` into the `hook claude PreToolUse` command in `<HHOME>/agent-control/<terminal>/settings.json`, under that dir's `env`, with the child's `providerSessionId` as `session_id`. Wait about 1 s: activity changes go out every 500 ms.
- **Visual.** Expanded, an "Agents N running" panel sits directly above the Lead's composer with the title, workstream, harness, step and a timer per row; it doesn't cover the send button.
- **Reach.** here with the stub. A real Lead calling `spawn_agent` itself is shared.

## Restart Lead (#443)
- **Drive.** `lead-dock-expand`, then `lead-dock-panel-restart`. For a busy Lead: `touch <gc>/<lead sid>/hold`, send, click Restart, then `touch <gc>/release`.
- **Pass.**
  - Idle: the toast reads "Lead restarted", the log has a new `lead_prompt_hash` line with `resume true`, and the newest `<gc>/<lead sid>/argv.log` line has `--resume <sid>`.
  - Busy: the toast reads "The Lead restarts once its turn ends". The next send logs `relaunching the Lead for a person's Restart`.
- **Visual.** The button dims with a spinner while pending.
- **Reach.** here.

## Lead rule pickup (#462)
- **Drive.**
  1. Start the Lead. Its launch logs H1 with `resume false`.
  2. Settings → Lead: `settings-nav:lead`, then `settings:agent-control:rules:add`. Type the title, click `settings:agent-control:rules:draft:text`, type the rule, then `settings:agent-control:rules:draft:add`.
  3. Send the Lead another message.
- **Pass.**
  - `state.shell.settings.page.lead.rules` lists the rule.
  - The server log has `session <sid>: relaunching the Lead for its new rules`, then `session <sid>: Lead launched on Claude, resume true, lead_prompt_hash=<H2>` with H2 ≠ H1.
  - The newest `argv.log` line has `--resume`, and the newest `agents.log` holds the rule text.
- **Log.** The log is `hyprlayer-server.<date>.log`. In socket mode: `grep -h lead_prompt_hash $R/srv/logs/hyprlayer-server.*.log`. In ssh mode: `$C sh $R 'grep -h lead_prompt_hash ~/.local/share/ai.brightblock.hyprlayer/logs/hyprlayer-server.*.log'`.
- **Reach.** here for the relaunch. That claude follows the new rule needs a real claude, and a codex Lead needs codex (shared).

## The Lead's own workstream (#461)
- **Drive.** `$C rpc $R create_workstream '{"project_path":"<p>","title":"Mine","base":null,"mode":"inplace","branch":"main","branch_prefix":null}'`, then send to the Lead.
- **Pass.**
  - `state.shell.lead.workstream` is not Mine's id, and Mine stays in `state.shell.board.columns`.
  - `list_workstreams` has two in-place rows, one with `lead:true`.
  - The table lists "Lead Engineer" first.
- **Reach.** here.

## Lead note, question and harness strip
- **Drive.**
  - Note: as the Lead over MCP, `notify_user {title, body}`.
  - Question: `touch <gc>/<lead sid>/ask-question`, send, then answer with `question:<rid>:option:0` and `:submit`.
  - Harness strip: Settings → Lead, `settings:agent-control:lead:harness:codex`.
- **Pass.** `state.shell.lead.note` is `{title, body}`, `state.shell.lead.question` is the request id, and `lead-dock-harness-pending` shows.
- **Visual.** The question card sits in the dock, above the input. The note's dismiss has no id.
- **Reach.** here. Sending after the switch to codex needs codex (shared).

## Lead card
- **Drive.** `touch <gc>/<lead sid>/ask-question` and send the Lead a message. Then `click lead-card`.
- **Pass.** `state.shell.board.leadCard` is `{line:"Ship it?", answer:"answer below ↓"}`, and the click opens the Lead's chat in the board's panel.
- **Reach.** here. The same ask on a workstream's own card needs a real claude (shared).

## Child notices (#465)
- **Drive.** The steps of `gpui_lead_ask`:
  1. Agent access at Full, a workstream WS, and the Lead started (LS).
  2. As the Lead, `spawn_agent` (above). That gives the child C.
  3. Wait for C's first turn to end.
  4. `touch <gc>/<C>/ask`, then `$C rpc $R send_user_message '{"session_id":"<C>","text":"x","attached_docs":[],"prompt_name":null,"client_message_id":null,"base_rev":null}'`.
  5. `$C rpc $R kill_session '{"session_id":"<C>"}'`.
- **Pass.** Expand the dock: `state.shell.lead.chat` is `null` until it's mounted. Rows with `kind:"user"` and `incoming.kind:"hyprlayer"` say `Your agent "watched" (…)`:
  - after step 3, `finished its turn. Its report:` with `counter is 1`;
  - after step 4, an ask (`asks permission to run …`);
  - after step 5, exactly one settle row (`exited before its ask was answered…` or `was stopped before…`), and no `finished its turn with no reply` row.
- **Visual.** Incoming rows render as Hyprlayer cards, distinct from the Lead's replies.
- **Reach.** here.
