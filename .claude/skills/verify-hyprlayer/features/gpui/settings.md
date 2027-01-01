# Settings and Workshop (GPUI)

Every capture here gets [the visual checklist](README.md#visual-checklist).

**Reading the results.**
- **Settings.** Open with `key ctrl-,` (the quick-settings popover) and `quick-settings:link:all-settings`, or `settings-nav:<id>`. `state.shell.settings` is `{section, harness, store, menu, page}`, and `page` is the shown section's dump.
- **Where writes land.**
  - Server writes go to the container's `settings.json`. Read them back with `$C rpc $R get_app_settings` (camelCase).
  - Client writes go to `<run>/client/config/native-client-state.json`, or `native-release-channel.json`.
- **Widget ids.**
  - A select is `<id>`, with `<id>:<value>` while it's open.
  - A switch is `<id>`, and a segmented control is `<id>:<value>`.
  - A number is `<id>` (click, `ctrl-a`, type, Enter) plus `<id>:up|down`. A stepper is `<id>:dec|inc|reset`.
- **Visual.** The nav is 246 px wide and the body at most 720 px.

## Nav
- **Drive.** `settings-nav:general|appearance|keyboard|notifications|harnesses|lead|agentControl|goals|cliAgents|git|storage|servers|binaries|about|workshop`.
- **Pass.** `state.shell.settings.section` is the id. `workshop` changes the route instead.
- **Reach.** here. Servers is [projects.md](projects.md#settings--servers).

## General
- **Drive.**
  - Server: `settings:general:default-harness:<h>`, `:tab-titles`, `:title-model`, `:recaps`, `:confirm-quit`.
  - Client: `:browser`.
  - `:rerun-setup` opens the setup wizard.
- **Pass.** `page` has `{defaultHarness, tabTitles, recaps, confirmQuit, browser}`, and the server keys read back.
- **Reach.** here. Browser detection reads this machine's apps, so fix it with `HYPRLAYER_BROWSERS`.

## Appearance
- **Drive.**
  - Theme: `settings:theme:<volt|system|omarchy|light|claude|dark|solarized|cobalt|matrix>`, and `settings:volt-tone:<tone>` in Volt.
  - Critters (#795, #800): `settings:critters:<match-theme|classic|sci-fi|ring>`, with the samples in `settings:critters-preview`.
  - Omarchy bar (#805): the switch `settings:omarchy-bar`. Driving it is in [shell.md](shell.md#omarchy-bar-panel-794-803-805).
  - Zoom and text: `settings:zoom:dec|inc|reset`, `settings:text-size:<k>`.
  - Fonts: `settings:interface-font:<k>`, `settings:code-font:<k>`, `settings:terminal-font:dec|inc|reset`.
- **Pass.** `page` has `{theme, voltTone, critters, crittersSet, zoom, textSize, sansFont, monoFont, terminalFontSize, omarchyBar}`, alongside `state.theme`. These are client writes.
  - Critters: `critters` is the choice and `crittersSet` the set drawn. Match theme draws `ring` in Volt and `classic` in every other theme. An explicit choice stays through a theme change and a relaunch.
- **Visual.** Capture every theme at 1x and 2x: contrast, crisp text, no unthemed panel. Capture the sidebar in each critter set with one agent working (`slow`) and one waiting (`ask`): the waiting one's ring, or sci-fi face, is red, and a ring is otherwise its stage's colour.
- **Reach.** here. Omarchy needs the `XDG_STATE_HOME` sandbox (SKILL.md).

## Keyboard
- **Drive.** `settings:keyboard:<cmd>:edit`, then `{"op":"key","keystroke":"ctrl-alt-j"}`, then `:save`. `:reset` and `:unbind` too.
- **Pass.** `page` has `{recording, candidate, conflicts, reserved, overrides}` and `effective.<cmd>`, and the new chord works. These are server writes.
- **Reach.** here.

## Notifications
- **Drive.** `settings:notifications:enabled`, `:notify-on-blocked`, `:sound`, `:test`.
- **Pass.** `page` has `{enabled, sound, notifyOnBlocked, test}`. Under record, Send test lands in `state.effects`. With `{"op":"fail","effect":"notify"}`, `test` reads `failed`.
- **Reach.** here. Without record, Send test posts a real notification with a sound. A real macOS notification needs the bundle (SKILL.md).

## Harnesses
- **Drive.** `settings:harness:claude|codex|opencode|ollama`.
  - **Claude.**
    - Auth: `settings:harness:claude:auth:cli|api-key` and `:refresh`. `:login` opens the login dialog: size X2, a PTY running `claude auth login`.
    - API key: `:api-key` and `:api-key:save`, `:base-url`, `:bedrock`, `:vertex`.
    - Defaults: `:default-model`, `:default-effort`, `:plan-mode`, `:commit-model`.
    - Models: `:models:add` opens the picker (size Xl): `…:picker:search|model:<key>|save`. Then `:models:remove:<key>` and `:models:reset`.
  - **Codex.** Not installed in the container, so only the advanced, commit and models cards render.
  - **OpenCode.** `…:providers:add` (size Xl), `:provider:<p>:sign-in` (size Md), `:default-model`, `:install`.
  - **Ollama.** `:url` and `:url:save`, `:refresh`, `:model:<id>`.
- **Pass.** `page.claude` (`authMode`, `defaultModel`, `visibleModels`, `picker`), `page.codex.installed:false`, `page.opencode` (`installed`, `install.busy`), and `page.ollama` (`reachable`, `endpoint`).
- **Visual.** Install shows a busy label, and the picker's list scrolls inside the dialog.
- **Reach.** here for the claude settings and models, Codex's not-installed state and the Ollama endpoint. Logins, OpenCode providers and Ollama models need `shared`.
- **Never on this machine.**
  - Never click `settings:harness:claude:settings-open` without record: it opens this machine's `~/.claude/settings.json`.
  - OpenCode's and Ollama's writes rewrite the server host's `opencode.json` and `auth.json`. That is safe against the container, and never against a local server.

## Lead Engineer
- **Drive.**
  - Defaults: `settings:agent-control:lead:enabled`, `:lead:harness:claude|codex`, `:lead:model`, `:lead:effort`, `:lead:permission-mode`, `:lead:max-live-children`.
  - Rules: `:rules:add`, then `:rules:draft:title|text|add`. `:rules:<id>:enabled` and `:rules:<id>:remove` act on one rule.
- **Pass.** `page.lead.*` and `page.draft`. These are server writes (`agentControl.lead`).
- **Reach.** here. The pickup is [board-lead.md](board-lead.md#lead-rule-pickup-462).

## Agent access
- **Drive.** `settings:agent-control:access` (Read or Full), `:max-depth`, `:max-live-children`, `:max-agent-hops`.
- **Pass.** `page` has `{level, maxDepth, maxLiveChildren, maxAgentHops}`.
- **Reach.** here.

## Goals
- **Drive.** `settings:goals:evaluator-model`, `:iterations`, `:budget`, `:tokens`, `:minutes`.
- **Pass.** The page dump, then `get_app_settings` `.goals`.
- **Reach.** here.

## CLI agents
- **Drive.**
  - `settings:cli-agents:multiplexer` (the rest shows only while it's on).
  - Engines: `:engine:<id>` and `:engine:<id>:remove`. `:engine-add` opens a dialog (size Md): `:engine-add:name|command|args|submit`.
  - `:default-engine`, `:actions-in:cli|chat`.
- **Pass.** `page` has `{multiplexer, engines, defaultEngine, actionsIn}`.
- **Reach.** here.

## Git and branch types
- **Drive.**
  - Prefix: `settings:git:prefix:default|github|custom` and `:prefix-custom`.
  - Switches: `:delete-branch-on-archive`, `:archive-on-merge`, `:automerge`, `:prune-ignored-on-archive`.
  - Branch types: `:types:add`, then `:types:new:label|prefix|confirm`. `:types:<n>:edit|up|down|remove` act on a type.
- **Pass.** `page.prefix`, `page.types.stored` and `page.automerge`.
- **Reach.** here. The GitHub prefix needs `gh`.

## Storage
- **Drive.** `settings:storage:worktree-root`, `:repos-root`, and `<id>:browse` (the server folder picker). `:restart` restarts the server.
- **Pass.** `page` has `{worktreeRoot, reposRoot, restartNeeded, invalid}`.
- **Visual.** The restart banner shows a busy spinner.
- **Reach.** here. Restart stops the container server, so run `$C serve $R` next.

## Tools
- **Drive.** `settings:binaries:redetect`. For a binary, `{"op":"pick","path":…}` first, then `settings:binaries:<command>:locate`. `:reset` undoes it.
- **Pass.** `page.binaries[].{status, busy, error}`.
- **Reach.** here. A picked path names this machine, which the container can't run.

## About
- **Drive.**
  - Updates: `settings:updates:check` and `:channel`.
  - CLI and bundle: `settings:general:cli-update`, `:repair`, `:bundle-version`, `:bundle-install|update`.
  - Config file: `settings:general:config:path|reveal|edit`.
  - Diagnostics: `settings:about:reveal-logs`, `settings:about:copy-diagnostics`.
- **Pass.** `page.updates.status` and `page.hyprlayer` (`cli`, `bundle`, `repair`, `running`, `configRow`). Under record, `state.effects`. Copy diagnostics toasts "Diagnostics copied".
- **Reach.** here for diagnostics, the config row and the updates card ("This build doesn't check"). The CLI and bundle need the network.

## Workshop shell
- **Drive.**
  - Sections: `workshop-section:agents|system|skills|prompts`.
  - Scope: `workshop-scope`, then `workshop-scope:global|<project path>`.
  - Bundle: `bundle-refresh`, `bundle-update` (a report dialog, size Lg).
- **Pass.** `state.shell.workshop` has `{section, project, scopeOpen, counts, view, footer}`.
- **Visual.** The scope menu floats over the rail.
- **Reach.** here. A bundle update needs the network.

## Agents library and editor
- **Drive.**
  - The list: `agent-library:yours|system`, `agent-search`, `agent-new`, `agent-new-folder` (size Md), `agent-row:<path>`.
  - The row menu: `right_click agent-row:<path>`, then `agent-menu:open|duplicate|default|move|export|delete`.
  - The editor:
    - Tabs: `agent-editor-tab:setup|prompt|capabilities|permissions`.
    - Fields: `agent-field:name|description|prompt|folder`, `agent-model:<k>`, `agent-tool:<k>`.
    - Permissions: `agent-permission:<none|mode>`, `agent-rule-add`, `agent-rule:<id>:pattern`, `agent-rule:<id>:allow|ask|deny`, `agent-rule:<id>:remove`, and the switches `agent-network` and `agent-outside` (off is the limit).
    - `agent-save` and `agent-cancel`.
- **Pass.** `state.shell.workshop.view` is `{kind:"agents", tab, selected, editor:{tab, dirty, saving}}`. Read it back with `list_agent_files`; the limits read back from `get_app_settings`, and as `editor.network` and `editor.outsideWorktree`. While the agent's provider can't keep a limit, `editor.helperBlocked` is true and `agent-helper-blocked` says why. On OpenCode and Antigravity both switches are disabled and read "Not on" the provider.
- **Visual.** The move and delete dialogs are size Md.
- **Reach.** here. System agents need the bundle installed in the container.

## Skills library
- **Drive.**
  - The list: `skills-search`, `skills-filter:all|yours|installed|bundle|plugins`, `skill-row:<path>`.
  - A skill: `skill-tab:instructions|files`, then `skill-more` and `skill-menu:copy|remove`.
  - Add: `skills-add` (size Lg): `skill-add-link`, `skill-add-preview`, `skill-install-scope:project|global`, `skill-install-submit`.
  - Browse: `skills-browse`.
- **Pass.** `state.shell.workshop.view` has `{filter, browsing, selected, tab, detail}`. Read it back with `list_skill_locks`.
- **Reach.** The list and detail are here once a skill exists. Install, updates and skills.sh need the network.
- **Never.** Never click `skill-menu:reveal` in socket mode: it skips `effects` and opens this machine's file manager.
