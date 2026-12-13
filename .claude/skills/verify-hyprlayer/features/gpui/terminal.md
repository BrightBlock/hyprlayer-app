# Terminals, PTY agents, scripts, web, files (GPUI)

Every capture here gets [the visual checklist](README.md#visual-checklist). Seed a git workstream first ([projects.md](projects.md)).

**A PTY engine the sweep can drive.** The container's `goal_claude` paints no TUI and fires no hooks, so a PTY agent on it stays `starting`. Use the E2E stub PTY_CLAUDE instead. It answers SessionStart and Stop hooks. Typing `work` replies `done: work`, and typing `clear` starts a new conversation `<sid>-cleared`. <!-- src: crates/hyprlayer-e2e/src/agent_stub.rs:72 -->
```bash
P=$($C stub $R pty-claude)
$C settings $R '.multiplexer.enabled = true | .multiplexer.engines |= map(if .id == "claude-code" then .command = "'"$P"'" | .enabled = true else . end)'
```
The settings travel camelCase (`agentControl`, `binaryOverrides`). A new engine needs `enabled: true`, because the field defaults to false. The stub logs each launch to `<HHOME>/agent-control/<terminal id>/` (`argv`, `hooks.log`). `pty-codex` and `screen-tui` are the other stubs. Real codex and opencode behaviour needs `shared`.

## PTY agent tab
- **Drive.**
  - Open it with `{"op":"terminal-open","kind":"agent","engine":"claude-code"}`, or `tab-new:<pane>` and then `menu:new-agent:claude-code` with the multiplexer on.
  - On Linux a focused terminal swallows `ctrl-t`, so click `tab-new:<pane>` instead.
  - `{"op":"terminal-type","text":"work\n"}`.
- **Pass.**
  - The tab: `state.shell.tabs.panes[].tabs[]` has `kind:"terminal"`, `key:"agent:claude-code@<T>"` and `view.terminalId` T.
  - Its dot: `dot.tone` goes `idle`, `working`, then `ok` after the reply, and `ids` lists `tab-dot:<pane>:<tab>:<tone>` and `tab-engine:<tab>:claude-code`.
  - The control strip: `state.extras.pty.terminal` is T.
  - The server row: `$C rpc $R list_pty_agents '{"workstream_id":null}'` row T has `state`, `providerSessionId` and `lastReply:"done: work"`.
  - The dot alone can't tell `starting` from `idle`, so read `state` from that RPC.
- **Visual.** The grid fills the pane with no gutter and no clipped last row at 1x and 2x. The working dot pulses.
- **Reach.** here (PTY_CLAUDE).

## Unhooked detector (#463)
- **Drive.**
  - Make the agent unhooked: add an engine with an id the server doesn't hook (`$C settings $R '.multiplexer.engines += [{id:"probe", label:"Probe", enabled:true, command:"/bin/sh", args:["-c","while read l; do case $l in ask) printf \"Continue? (y/n)\";; done) printf \"\\033[2K\\rok\\n\";; *) printf \"line\\n\";; esac; done"]}]'`), or set `.agentControl.level = "off"`.
  - Open it with `terminal-open {"kind":"agent","engine":"probe"}`.
  - `terminal-type "ask\n"`, then `"done\n"`.
- **Pass.** `dot.tone` is `warn` after `ask`. Once `done` erases the prompt in place, it turns `working` and then `ok` within about 1 s. Before #463 it stayed `warn`.
- **Reach.** here.

## Restart (#427, #428)
- **Drive.** With PTY_CLAUDE:
  1. Open the agent tab (T1) and `terminal-type "work\n"`.
  2. `terminal-type "clear\n"`. `providerSessionId` becomes `<sid>-cleared`.
  3. Optionally `$C rpc $R set_pty_agent_title '{"terminal_id":"<T1>","title":"Long task"}'`.
  4. Make the resume check pass: create `<HHOME>/.claude/projects/<project key of the worktree>/<sid>-cleared.jsonl` in the container. Without it, Restart starts a fresh conversation.
  5. `click status:restart`.
- **Pass.**
  - The tab: its key becomes `agent:claude-code@<T2>`, and `state.extras.pty.terminal` is T2.
  - The rows: `list_pty_agents` drops T1, and T2 keeps T1's `providerSessionId`, `lastReply` and `title`. It reads `starting`, then `idle`.
  - The relaunch: `<HHOME>/agent-control/<T2>/argv` has `--resume <sid>-cleared`.
- **Other paths.**
  - Follow: a tab left on `[agent exited]` while the server runs the agent again just reattaches. `view.attaches` rises and the key stays.
  - Adopted: an `attach@T` tab (`terminal-open {"kind":"attach","terminal":"<T>"}`) restarts in place under the same id.
  - A refusal toasts `Agent not restarted: <reason>` (`state.shell.toast.message`).
- **Visual.** There is no spinner. The grid clears and repaints within a second, and the tab title doesn't change.
- **Reach.** here (PTY_CLAUDE). Tasks carrying over need a real claude, codex or opencode (shared): the stub sends no transcript path.

## Restore after a client restart
- **Drive.** `{"op":"quit"}`, relaunch with the same `--profile-dir`, then `click workstreams:<id>`.
- **Pass.**
  - A running agent: the tab keeps its key and `view.terminalId`, `view.attaches` is 1, and `view.screen` shows the agent.
  - An ended agent: `view.exited` is set, `view.error` is `null`, the view paints `terminal-ended` ("The agent exited.") with `terminal-restart`, and the tab's dot is `ended` (a ring). Its tab's saved spec (`<profile>/config/native-client-state.json`) keeps `"session":"<sid>"`, and `click status:restart` resumes it: `argv` has `--resume <sid>`, given the transcript the Restart drive's step 4 makes, and the new row's `lastReply` is the transcript's last reply. `click terminal-restart` does the same.
  - A shell tab whose PTY ended opens a fresh shell.
- **Reach.** here.

## Restore after a server restart (#429)
- **Drive.** Socket mode: `kill -9` the server, then `$C serve $R` ([shell.md](shell.md#connection-card-and-blocked-dialog)). [host-restart.md](host-restart.md) is the host-OS service variant.
- **Pass.**
  - The tab keeps `agent:claude-code@<T1>`. `view.screen` briefly ends `[agent exited]`, then repaints with `exited:null` and `attaches` risen.
  - `list_pty_agents` T1 has the same `providerSessionId`.
  - The server log has `terminal <T1>: started claude-code in place` and `brought back 1 of 1 PTY agent(s)`.
  - `hooks.log` gets a second `SessionStart`. With PTY_CLAUDE, `argv` names the same session with `--session-id`, because the stub leaves no transcript to `--resume`. A real claude gets `--resume`.
  - An unhooked agent stays exited until Restart. A failed reopen is in `list_stopped_pty_agents`.
  - `lastReply` survives when the conversation is there to resume. PTY_CLAUDE leaves no transcript, so without the Restart drive's step 4 file the server starts it fresh under the same id (`started claude-code in place`, `--session-id`) with `lastReply:null`, as it should. With the file it logs `resumed` and keeps `lastReply`.
  - An opencode row (PTY_CLAUDE as opencode's `command`; set its `provider_session_id` and `last_reply` in `<run>/srv/data/hyprlayer.db` while the server is down) comes back `resumed opencode in place` with `--session <sid>` and its `lastReply`.
- **Reach.** here (PTY_CLAUDE).

## opencode tracking (#452) and codex idle (#464)
- **Drive.** `terminal-open {"kind":"agent","engine":"opencode"}`, then ask it for a todo list. For codex, `engine:"codex"` with no prompt.
- **Pass.**
  - opencode: its `list_pty_agents` row has `hooked:true` and `tasks:{done,total,active}`.
  - codex: the row goes `starting` → `idle` with no prompt sent, and again after a Restart with `--resume`. The dot reads `idle` either way, so only the RPC proves it.
- **Reach.** shared. PTY_CODEX fires SessionStart at launch and paints no composer, so it can't exercise #464.

## Tasks glance for PTY agents
- **Drive.** The board: `board-view-table`, `table-rows-agents`, `table-row:<T>`, `table-details` ([board-lead.md](board-lead.md#board-table)).
- **Pass.** `list_pty_agents` `tasks`. The cell has no id, so read it from a capture: a meter, `done/total`, and the detail's `· now: <active>`. The aside's `tasks:*` panel is the native chat's only.
- **Reach.** shared. It needs a hooked real claude, codex or opencode.

## Terminal view
- **Drive.**
  - `{"op":"terminal-spawn","command":"bash"}`, then `terminal-open {"kind":"attach","terminal":"<id>"}`. `shell` and `script` are kinds too.
  - Type through `key`, or send raw bytes with `terminal-type`.
  - `drop` on `terminal` pastes a path. `ctrl-shift-=`, `ctrl-shift--` and `ctrl-shift-0` change the font size.
  - `terminal-take-size` shows when another client owns the size.
- **Pass.** The tab's `view` has `{kind, terminalId, size, owner, exited, error, attaches, painted, screen, cell, fontSize}`.
  - A click lands at `terminal-grid`'s origin plus `cell` × (col + 0.5, row + 0.5).
  - Mouse input goes to a program that tracks it unless `shift` is set on `drag` and `scroll`. Both take points: `{"op":"scroll","from":{"x":…,"y":…},"lines":-3}` and `{"op":"drag","from":{…},"to":{…}}`.
- **Visual.** Text is crisp at 2x, with box-drawing joined.
- **Reach.** here.

## Scripts dock
- **Drive.**
  - Seed: `$C rpc $R set_scripts '{"project_path":"<p>","scripts":{"setup":"echo setup","run":"python3 -m http.server 8765","archive":""}}'`.
  - Open and run: `key` ``ctrl-` `` toggles it, `ctrl-r` runs, `ctrl-shift-f` is full height. Or click `scripts-button`, `scripts-dock:run`, `scripts-dock:open-port`, `scripts-dock:new-terminal`, `scripts-dock:position` or `scripts-dock:resize`.
  - Tabs: `scripts-dock:tab:setup|run|terminal:<n>`.
  - Options: `scripts-dock:options`, then `scripts-dock:menu` and `scripts-dock:configure`.
- **Pass.** `state.shell.scripts` has `{position, height, maximized, running, dock:{shown, fold, tab, shells, running, status, view}}`, and `open-port` lands in `state.effects`.
- **Visual.** On the right it is 420 px wide, 760 maximized. At the bottom it resizes 140–760 px. Run turns into a red Stop while running, and the options menu floats above the dock.
- **Reach.** here. The container has no `python3`, so pick a run command it has.

## Web preview
- **Drive.** `click tab-preview:<pane>`, then `click web-url:<tab>`, `type "localhost:3000"` and `key enter`. Then `web-reload:<tab>` and `web-open:<tab>`.
- **Pass.**
  - The tab: its key is `http://localhost:3000/`, its title `localhost:3000`, and its `view` is `{url, opened}`.
  - Under record, `state.effects` gets `openUrl`.
  - The ids: `web-opened:<tab>` replaces `web-empty:<tab>`.
- **Visual.** Open in browser stays disabled until a URL is set.
- **Reach.** here.

## File viewer and editor
- **Drive.**
  - Open: `changes-pane:files`, then `files-file:README.md`.
  - Edit: `click editor-text`, `type`, then `key ctrl-s`.
  - Conflict: change the file with `$C sh` while the buffer is dirty, then save. `editor-reload` answers it.
  - Markdown preview: `ctrl-shift-v`, or `editor-preview-toggle`.
- **Pass.** The tab's `view` has `{loaded, dirty, saving, status:"Unsaved"|"Saved", readOnly, error.code, preview}`. A conflict shows `error.code:"file_conflict"`.
- **Visual.** "Saving…" shows while it writes, and `editor-error` carries a remedy.
- **Reach.** here.

## Diff tab
- **Drive.** `click change:u:<path>` (or `commit-file:<sha>:<path>`), then `diff-mode:unified|split`.
- **Pass.** The tab's `view` has `{key:"working:<path>", heading, badge, shown:"text"|"binary"|"tooLarge", error}`, and the mode survives a relaunch.
- **Visual.** In split mode the two sides line up, and long lines scroll rather than overflow the pane.
- **Reach.** here (a git workstream: a folder project shows only Files).
