# Shell and navigation (GPUI)

Every capture here gets [the visual checklist](README.md#visual-checklist). `d` is `container.sh drive <run>`. Chords are Linux's: `mod` is ctrl, and the dashboard and Library are `alt-1`/`alt-2` (macOS `ctrl-1`/`ctrl-2`). <!-- src: crates/hyprlayer-desktop/src/keymap.rs:74 -->

## Connection card and blocked dialog
- **What.** If the link drops after it was up, the shell stays usable. A card shows bottom-right, titled "Lost connection to the Hyprlayer server", with `recovery-message` saying what dropped: this machine's server stopped and Hyprlayer is starting it again ("Start it now", "Starting…"), another profile's server stopped (with `recovery-remedy`), or a host's link dropped while its sessions keep running ("Retry now", "Reconnecting…"). A failed reconnect shows its message and remedy. The status bar reads `retrying`, or `offline · <age>`. If the first connect never comes up, the not-closable hosts dialog covers the shell instead. <!-- src: crates/hyprlayer-desktop/src/features/statusbar/mod.rs:425 --> <!-- src: crates/hyprlayer-desktop/src/features/hosts/layer.rs:147 -->
- **Drive.**
  - Lost (socket mode): `kill -9` the server's pid from `docker top <name> -o pid,args`, then `$C serve $R`. Then `click recovery-retry`, or wait: retries run at 1, 2, 5 and 15 s, then every 30 s.
  - Blocked: launch with `--attach` at a data dir that has no server.
- **Pass.**
  - Lost: `state.connection.state` is `lost`, `ids` lists `recovery`, `recovery-title`, `recovery-message` and `recovery-retry`, and `state.shell.status.label` starts `retrying` or `offline`.
  - Back: `connected`, `state.connects` has risen, `recovery` is gone and the lists are no longer `null`.
  - Blocked: `state.connection` is `{state:"blocked", title, code, message}`. `ids` lists `hosts-dialog`, `hosts-badge` ("Not connected"), `hosts-message`, `hosts-remedy`, `hosts-use-local` and `hosts-relaunch`.
- **Visual.** The card is 340 px wide, 40 px above the status bar, and replaces the toast while lost. The blocked dialog is size X2, pinned to the top. Read its message and remedy at 2x: a long remedy line must wrap or end in an ellipsis.
- **Reach.** here.
- **Notes.**
  - A planned restart or a server update shows no card.
  - "Retry now" does nothing once a halt code (`protocol_version_mismatch`, `remote_sign_in_cancelled`) has stopped retries. Only `hosts-sign-in` clears a halt.

## Title bar and breadcrumb
- **Drive.** On a board or a workstream the strip centres the project (`titlebar-project`); `click titlebar-changes`. Library pages add `breadcrumb-back|library|box|doc`, and Servers adds `settings-crumb-back`. The panel has no title-bar toggle: `key ctrl-b` (`view.toggleProjectSidebar`) or a click on the selected project's tile folds it.
- **Pass.** `state.shell.route` is `{page, project, workstream}`. `ctrl-b` flips `state.shell.sidebarCollapsed` on a project page only, and `titlebar-changes` flips the aside.
- **Reach.** here. Seed a project and a workstream first ([projects.md](projects.md)).

## Routes, back and Escape
- **Drive.** `key alt-1` (Home), `alt-2` (Library, which toggles back), `ctrl-[` (back), `escape`. The rail: `rail-home`, a tile per project (`projects:<path>`), `projects-add`, `rail-library`.
- **Pass.** `state.shell.route.page` changes, and `state.shell.back` counts the history. Escape closes the newest layer first.
- **Reach.** here.

## Drawers and narrow layout
- **Drive.** `{"op":"resize","width":620,"height":800}`, then `key ctrl-b`. Close it with `click drawer-scrim` or `escape`. `sidebar-resize` drags the docked sidebar.
- **Pass.** `state.shell.drawer` is `project`, `diff` or `library`, and `state.shell.narrow` and `compact` follow the width. Below 900 the changes aside slides over, and below 640 the sidebar becomes a drawer.
- **Visual.** The drawer leaves a 72 px peek, and nothing hides under the scrim's edge.
- **Reach.** here.

## Toast
- **Drive.** `{"op":"fail","effect":"copy"}`, then Copy diagnostics ([settings.md](settings.md#about)), or any RPC failure.
- **Pass.** `state.shell.toast` is `{message, bad}`, plus `body`, `tone`, `action` and `left` when they apply, and `busy:true` while its action runs. `ids` lists `toast`, `toast:title` and `toast:dismiss`.
- **Visual.** It sits bottom-right, 288–384 px wide, above any composer. A plain toast counts down 5 s.
- **Reach.** here.

## Tabs, panes and splits
- **Drive.** On a workstream:
  - `key ctrl-t` adds a tab. With the multiplexer on it opens `menu:new-agent:*` (`:chat`, `:<engine>`, `:configure`).
  - `ctrl-\` splits right, and `ctrl-shift-\` (`ctrl-|`) splits down.
  - `ctrl-w` closes a tab, `ctrl-shift-t` reopens one, and `ctrl-1..9` and `ctrl-pagedown`/`pageup` switch.
  - `click tab-split:<pane>` opens `menu:split:right|down|zoom|close`, and `right_click pane:<n>` opens the same menu.
  - `split-resize:<key>` is the divider.
  - Closing a working agent asks `stop-archive-confirm`.
- **Pass.** `state.shell.tabs` is `{workstream, focused, panes:[{id, active, tabs:[{id, title, kind, key, origin, dot, view}]}], strips, archived}`. The tab kinds are `session`, `terminal`, `file`, `diff`, `goal`, `doc` and `web`.
- **Visual.** The menus are floating dropdowns over the strip, and a split with no room says "Not enough room". The stop dialog is size Md. Overflowing strips show `tab-scroll-left|right:<pane>`.
- **Reach.** here. The stop dialog needs a running turn (the stub's `slow` control).

## Search palette
- **Drive.** `key ctrl-p`. The input takes no drive `type`, so send each character as `{"op":"key","keystroke":"g"}`. Then `key enter`, or `click search:workstream:<id>`. Other rows are `search:command:<id>`, `search:agent:<session>` and `search:doc:<id>`.
- **Pass.** `state.shell.overlay` is `{kind:"search", index, hits}`. After the pick, `overlay` is `null` and the route changed.
- **Visual.** Modal, 560 px wide, at most 420 tall, over a 25% black backdrop. The Documents group appears from 3 characters.
- **Reach.** here. Documents need a thoughts doc ([library.md](library.md)).

## Quick settings
- **Drive.** `key ctrl-,` or `click quick-settings`. Then a row:
  - `quick-settings:appearance:light|dark|system`.
  - `:server-stats`, `:notify`, `:confirm-quit`, `:auto-update`.
  - `:harness`, then `:harness:<key>`.
  - `quick-settings:link:workshop|servers|archived|tour|whats-new|keyboard|all-settings`.
- **Pass.** `state.shell.quickSettings` is `{open, appearance, serverStats, autoUpdate, server:{defaultHarness, notify, confirmQuit}, pending, error, links}`. Read the result back with `$C rpc $R get_app_settings`.
- **Visual.** A 306 px popover end-aligned under the gear. It closes when the link drops.
- **Reach.** here.

## Open in
- **Drive.** Launch with `HYPRLAYER_EFFECTS=record HYPRLAYER_EDITORS=<json>`. Then `click open-in`, and `click open-in:item:copy-path` or `key 1`.
- **Pass.** `state.shell.openIn` is `{shown, open, dir, items, failed}`, and `state.effects` gets `openPath` or `copy`. With `{"op":"fail","effect":"copy"}`, `openIn.failed` is set.
- **Visual.** A popover 240–320 px wide.
- **Reach.** here. A container server is remote, so detection finds nothing without `HYPRLAYER_EDITORS`.

## Quit and confirm-quit
- **Drive.** Under record: `key ctrl-q`, then `click quit:dont-ask` (optional) and `click quit:confirm`. `quit:cancel` closes it.
- **Pass.** `state.shell.system.quit` is `{open, title, dontAskAgain, busy, error}`, and `state.effects` gets `{op:"quit"}`. With "Don't ask again" ticked, `get_app_settings` has `quit.confirm` false.
- **Visual.** Modal, size Md. Quit shows a busy spinner.
- **Reach.** here.

## Full Disk Access notice
- **Drive.** Launch with `HYPRLAYER_FULL_DISK_ACCESS=denied HYPRLAYER_EFFECTS=record`. Then `click toast:action` or `toast:dismiss`.
- **Pass.** `state.shell.system.fullDiskAccess` is `denied`. The toast has `tone:"warn"`, `action:"Open Settings…"` and no countdown. The action records `openUrl` `x-apple.systempreferences:…`. Dismissing it sets `full_disk_access_notice_dismissed` in `get_app_settings`.
- **Reach.** here (the env fixes the probe). The real probe is macOS-only.

## Runtime notifications
- **Drive.** A goal transition ([plan-goals.md](plan-goals.md)), or `{"op":"notify","title":"t","body":"b"}`.
- **Pass.** Under record, `state.effects` gets `{op:"notify", title, body, workstream_id}`. No notification posts while the session is visible in the focused window.
- **Reach.** here for goals and the op. An agent's own `notify_user` needs a real harness (shared).

## Account popover
- **Drive.** Under record: `click account`, `click account:sign-in`, then `click account:cancel`.
- **Pass.** `state.shell.account.status` is one of `signedOut`, `signedIn`, `loading` and `error`. `signIn.state` turns pending (`account:waiting` shows), and `state.effects` gets the sign-in `openUrl`.
- **Visual.** A 306 px popover. A spinner shows while loading.
- **Reach.** here up to pending and Cancel. Signing in needs a real GitHub login (shared): never complete one.

## Updates
- **Drive.** Check for Updates in Settings → Updates (`settings:updates:check`, [settings.md](settings.md)).
- **Pass.** `state.updates` is `{running, source, channel, checking, lastCheck, offer, install}`. A debug build has no source, so it toasts "This build doesn't check for updates".
- **Reach.** here for that toast. An offer needs `HYPRLAYER_UPDATE_BASE` with `_PUBKEY` and `_SOURCE` and a manifest server (shared). Self-install is macOS and Windows only.

## Tour, What's new and release notes
- **Drive.** `click quick-settings`, then `quick-settings:link:tour` or `:whats-new`.
  - The coach: `tour-next`, `tour-back`, `tour-skip-step`, `tour-skip-tour`, `tour-pause` (or `escape`), `tour-fix`.
  - Resume: `tour-resume`, then `tour-resume-resume|restart`.
  - What's new: `whats-new-walkthrough`, `whats-new-show:<id>`, `whats-new-later`, `whats-new-tour`, `whats-new-dismiss`.
  - Release notes: before launch, write `{"seenVersion":"<older>"}` to `<run>/client/config/native-release-notes.json`, then `release-notes-all` and `release-notes-dismiss`.
- **Pass.** `state.tour` is `{active:{path, step, index, total, anchor, target}, card, paused, resumeOpen, firstRun, whatsNew, releaseNotes}`. `tour-highlight` sits over `active.target`'s bounds.
- **Visual.** The coach is 344 px wide (480 for the intro), and the other cards 392. The highlight must frame its target and not sit behind a panel.
- **Reach.** here. A step with an unmet need (no engine in the container) shows `tour-fix`, and a first run is owed only on a fresh profile with no projects.

## Setup wizard
- **Drive.** Shown when the server has no CLI config: start a container without the onboarding RPC, or click `setup-required` in the sidebar. Step through with `setup-next` and `setup-back`.
  - CLI: `setup-install:<method>`, `setup-redetect`, `setup-locate`.
  - Thoughts: `setup-mode:create|clone|disk`, `setup-browse` (answer the picker with `{"op":"pick","path":…}` first), `setup-skip`, `setup-submit`.
  - The text inputs take `key` per character.
- **Pass.** `state.setup` is `{step, config, canContinue, state}`, and `null` once the wizard exits to Home.
- **Reach.** here. Installing the CLI needs the network.

## Appearance, zoom and Omarchy
- **Drive.** `key ctrl-=`, `ctrl--`, `ctrl-0`. Appearance via quick settings, or Settings → Appearance. Omarchy: the recipe in SKILL.md.
- **Pass.** `state.zoom` is `{level, factor, remSize, textSize, terminalFontSize}`, and `state.theme` is `{mode, omarchy, choice, resolved, surface, titleBar}`.
- **Visual.** Capture each theme. Text stays on the type scale at every zoom level, and nothing clips at level 8.
- **Reach.** here.

## Open an exact place: `--open` (#805)
- **Drive.** Run the launch command again with `--open '<target>'`, both with the app closed and with it running. A target is `{"serverId":"local","projectPath":"<path>","workstreamId":"<ws>","target":{"kind":"session","sessionId":"<sid>"}}`. Other kinds: `terminal` (`terminalId`), `workstream` (`workstreamId`), `queue` and `mergeQueue` (`projectPath`), `server`. In an ssh-mode run `serverId` must be the container's `destination` in `hosts.json`: `local` switches the client to this machine and starts a server on it.
- **Pass.**
  - Closed: the app starts at the target. Running: the second process exits 0, and the first goes there.
  - Session: `state.shell.route` is the workstream, `state.session.id` the session and `state.session.following` is true, also from a closed tab or a scrolled-up chat. A queue target opens the board.
  - A session that's gone opens its workstream, and a workstream that's gone the project's board, with no toast.
  - Malformed JSON exits 2 and prints `invalid --open target`.
- **Reach.** here. Another server needs two hosts in `hosts.json` (remote-host): the app switches to it and relaunches.

## Live status feed: `watch --json` (#793, #803)
- **Drive.** From an ssh-mode run, with the client signed in:
  ```bash
  (sleep 20) | env -u HYPRLAYER_AGENT_TOKEN TMPDIR=$R/tmp XDG_CACHE_HOME=$R/cache HYPRLAYER_SSH=$R/ssh/ssh target/debug/hyprlayer-native watch --json --profile-dir $R/client
  ```
  It runs until stdin closes. With the agent token set it refuses and exits 2. It takes no `--attach`, so a socket-mode run can't drive it. Always pass `--profile-dir`, or it reads the user's own servers.
- **Pass.** Each line is one JSON object. The first `snapshot` has `servers` (`id`, `state`), `needs`, `running`, `ready` and `projects`. `ask` on a chat adds it to `needs`, and answering takes it out. A row's `clickTarget` works as an `--open` target. This machine, which has no server in the run dir, reads `notRunning` in `servers`, and the container's rows still update.
- **Visual.** n/a.
- **Reach.** here for one host. `cargo nextest run -p hyprlayer-e2e --test e2e -E 'test(/^watch::/)'` covers several, and the server's own `hyprlayer-server watch --json`.

## Omarchy bar panel (#794, #803, #805)
- **Drive.** A debug build never touches the bar: without the overrides the switch is off, disabled and has a note. To drive the install, use SKILL.md's Omarchy recipe and add these to the launch, all inside the run dir:
  - `HYPRLAYER_OMARCHY_BAR=1`.
  - `HYPRLAYER_OMARCHY_CONFIG_DIR=$R/omarchy`. Create it first. Without it the app writes to the user's `~/.config/omarchy`.
  - `HYPRLAYER_OMARCHY_BIN=$R/bin/omarchy`, the stand-in script from `crates/hyprlayer-e2e/tests/omarchy_bar_install.rs`. Without it the app calls the real `omarchy`.

  Then open Settings → Appearance and click `settings:omarchy-bar`.
- **Pass.** `state.shell.settings.page.omarchyBar` is `{visible, on, busy, canToggle, record, note, noteIsError}`.
  - First start: `on:true`, `record:"placed"`, and `$R/omarchy/plugins/hyprlayer.status/` holds the plugin.
  - Off: `on:false`, `record:"off"`, the folder is gone, and both stay so after a relaunch.
  - Edited: change `Panel.qml` there and relaunch. The edit stays, and `note` says so.
- **Visual.** On a real bar, the panel lists Needs you, Running, Ready to review, Queue and Servers, and hides an empty section. The logo's top layer takes the Omarchy theme's alert colour while an agent needs you. A row click opens what `--open` opens.
- **Reach.** here for the switch and the install, on Linux only. The panel itself is QML in the user's own shell, which the bridge can't drive: report it as not checked unless the user offers a throwaway Omarchy session.

## Window and single instance
- **Drive.** `{"op":"quit"}`, then relaunch with the same command. A second launch while the first runs exits.
- **Pass.** `<run>/client/config/native-window.json` keeps the bounds, the second process exits 0, and the first logs `a later launch asked this window to come forward`.
- **Reach.** here. The macOS app menu (`cmd-h`, Help → Copy Diagnostics) is macOS-only.
