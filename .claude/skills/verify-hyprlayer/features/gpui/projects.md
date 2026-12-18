# Home, projects, servers and archive (GPUI)

Every capture here gets [the visual checklist](README.md#visual-checklist).

**Seeding (socket mode).** `H` is `HHOME` from `<run>/run.env`.
```bash
$C sh $R 'git init -q -b main demo && cd demo && git config user.email e@x && git config user.name e && echo "# demo" > README.md && git add . && git commit -qm init'
$C rpc $R import_project "{\"path\":\"$H/demo\",\"branch\":null,\"directory_name\":null,\"thoughts_dir\":null,\"profile\":null,\"bootstrap_user\":null}"
$C rpc $R create_workstream "{\"project_path\":\"$H/demo\",\"title\":\"Change\",\"base\":null,\"mode\":\"isolated\",\"branch\":null,\"branch_prefix\":null}"   # item.id, item.worktreePath
```
A folder project is `import_local_folder '{"path":"<dir>","directoryName":null}'`.

**Never click `hosts-switch`, `hosts-use-local` or `hosts-relaunch` on a container run.** A relaunch drops `--attach` (`config.rs:88`), and the relaunched client spawns a server on this machine. <!-- src: crates/hyprlayer-desktop/src/config.rs:88 -->

## Home dashboard
- **Drive.** `click rail-home`.
  - Hero search: `dashboard:hero-search` opens search.
  - Pills: `dashboard:pill:documents`, and `dashboard:open-library`, open the Library unscoped (#441).
  - Activity: `dashboard:view-all` opens the archive, `dashboard:live:<ws>` and `dashboard:recent:<ws>` open a workstream, and `dashboard:pin:<ws>` (only in a wide window) opens a pin.
  - `dashboard:setup` shows while thoughts aren't set up.
- **Pass.** `state.shell.dashboard.home` has `pills`, `panels` and `pins`, and is non-null only on Home.
  - Each click: search sets `state.shell.overlay.kind` to `search`, the archive sets it to `archive`, and the Library sets `state.shell.library` non-null with no project scope.
- **Visual.** Glass panels, with the Live list capped at 170 px. Stat pills don't wrap mid-number.
- **Reach.** here.

## First run
- **Drive.** A profile with no projects: `firstrun:open`, `:clone`, `:connect`, `:finish-setup`.
- **Pass.** `state.shell.dashboard.firstRun` is set. `:open` sets `state.shell.addProject.mode` to `disk`, `:clone` sets it to `clone`, and `:connect` shows the Servers page.
- **Reach.** here.

## Discover
- **Drive.** `click dashboard:discover`, then type in the focused `discover:filter`. Then `discover:owner:<login>`, `discover:repo:<owner/name>:clone`, `discover:refresh`.
- **Pass.** `state.shell.dashboard.discover`, and `.recents` (`fetches`, `fetching`, `repos`). With no `gh`, `discover:empty` shows and `recents.repos` is `null`.
- **Visual.** Size X4, 600 px tall. The refresh spins while it fetches. The selected and hovered org row (`discover:owner:<login|-all>`) is `surface_2`: `#e9e9e9` in light.
- **Reach.** The empty state is here; a list needs `gh` (GitHub).

## Knowledge graph
- **Drive.** `hover`, `click`, `drag` and `scroll` on `graph:node:<docId>`.
- **Pass.** `state.shell.dashboard.graph` (`nodes`, `edges`, `hovered`, `dragged`, `view`, `opened`). A click opens the doc in the Library.
- **Reach.** here, with thoughts docs ([library.md](library.md)).

## Add project
- **Drive.** Open it with `projects-add`, `dashboard:add-repo` or `key ctrl-o`. Then pick a mode: `add-mode-disk|clone|create`.
  - Disk: type into `add-path`, `add-next`, then the thoughts step (`add-profile`, `add-folder`), then `add-submit`.
  - Socket mode: Browse opens the native picker, but its answer names a path on this machine, not in the container, so type the path instead. In ssh mode Browse opens the server folder picker (`browse`, `browse:<entry>`, `browse-up`, `browse-choose`; size Lg).
- **Pass.** `state.shell.addProject` (`phase`, `mode`, `path`, `primary`, `pending`, `error`), then `state.lists.projects` has the path. Create streams its steps as `add-step:<step>`.
- **Visual.** Size Md, with a spinner on each running step. `add-error` must carry a message you can act on.
- **Reach.** Disk is here. Clone, create and the GitHub options need `gh`.

## Rail tiles, panel rows and menus (#527)
- **Drive.**
  - Rail, top to bottom: `rail-home`, a tile per project (`projects:<path>`), then `projects-add` and `rail-library`. The whole rail is `rail`. A project tile opens the project at the workstream it last showed, else its Lead. On the selected project it folds or unfolds the panel instead, like `ctrl-b`. Opening another project while the panel is folded unfolds it.
  - Compact (below 640 logical px): a tile opens the project drawer (`drawer:project`, `drawer-scrim`), and the selected tile closes it. The window can't go below 1180 px, so zoom in instead: six `key ctrl-=` give a 2.07 factor and `compact: true`; `ctrl-0` resets.
  - Panel, for the selected project only: `projects-menu` (the name's ▾ menu), `projects-new:<path>` (the + beside it), `projects-lead:<path>` (the board and its Lead), then `workstreams:<id>`, pinned ones first.
  - Menus: `right_click projects:<path>` (`menu:open|new-workstream|project-settings|remove-project`) or `workstreams:<id>` (`menu:open|pin|rename|archive`, plus `menu:attach-pr`, or `menu:change-pr` and `menu:detach-pr` once a PR is attached). `projects-menu` holds the project items without `menu:open`.
- **Pass.** `state.shell.route` follows the click, and `state.shell.sidebarCollapsed` the selected tile's fold. Compact: `state.shell.drawer` is `project` with `compact: true`, then `null` after the second click. A pin adds the id to `state.shell.pins` and moves its row to the top with a pin glyph.
- **Visual.** The selected tile has a 32 px pill at the rail's edge, a hovered one 16 px, a busy one 8 px. The first tile's 2 px hover ring is whole at the top (#550). The context menu floats over the panel, clear of the rail.
  - Each tile draws its project's face (#544): `project-avatar:<path>` (the owner's avatar), `project-icon-letters:<path>:<initials>:<colour>`, `project-icon-glyph:<path>:<glyph>`, `project-icon-image:<path>`, or the grey fallback `project-avatar-letter:<path>` while no avatar is loaded (a folder project, or no reachable GitHub owner). Avatar tiles of one owner get a badge `project-avatar-badge:<path>:<initials>:<colour>` at the bottom-left; two of one owner never share initials and colour. The title bar draws the same face with a `titlebar-` prefix and no badge.
- **Reach.** here.

## Rail tooltip and caret (#530)
- **Drive.** `hover` a tile and wait about 1 s, straight from another tile or from anywhere else.
- **Pass.** One `tooltip:` id in `ids`:
  - `tooltip:Home`, `tooltip:Add a project`, `tooltip:Library`.
  - `tooltip:Home · Multiplexer mode on (Settings → CLI agents)` while the multiplexer is on. While the Library's sync card is open it replaces `tooltip:Library` ([library.md](library.md#library-rail-tile-and-sync-card-552-554-561)).
  - A project tile: `tooltip:<name>`, or on the selected tile in a docked layout `tooltip:Hide <name> panel`, and `tooltip:Show <name> panel` once folded. Compact always shows the plain name.
  - Geometry, from `find` on the tile (S, the 60×40 slot) and the tooltip (T) at zoom factor f: `T.x = S.x + S.w/2 + 33f` and T's centre y equals S's. At 1x: `rail-home` (0,40,60,40) gives `tooltip:Home` at (63,46,56,28).
- **Visual.** The bubble sits 12 px right of the tile with a caret on its left border pointing at the tile's centre, over the page's edge rather than under it. The caret isn't tracked: crop the capture around T's left edge to see it.
- **Reach.** here.

## Light-mode tile fill (#537)
- **Drive.** `quick-settings`, then `quick-settings:appearance:light` (or Settings → Appearance, `settings:theme:light`). An Omarchy light theme does not show this: named and Omarchy palettes set `surface_2` to their `panel_2`.
- **Pass.** `state.theme` reads `{choice:"light", resolved:"light", surface:"#f7f7f7"}`. `state.theme` has no `surface_2`, so read the pixels: 3 px inside the left edge of `rail-home`, `projects-add` or `rail-library`, at its centre y, is `#e9e9e9` against the `#f7f7f7` rail. The fallback `project-avatar-letter:` tile is `edge`, also `#e9e9e9` in light, so it proves nothing; a Glyph tile is `surface_2` and a Letters tile its colour.
- **Visual.** Every tile shows as a distinct grey square on the rail. In dark the fill is `#222226`, as before.
- **Reach.** here. The same token fills Discover's selected org row (`gh`) and the review's above-diff strip ([changes-review.md](changes-review.md#review-workspace)).

## Light-mode control fills on surface
- **Drive.** Light appearance as above. A control takes its fill from the `Ground` it sits on (`Tokens::fill`): `surface_2` on `surface`, `panel_2` on `panel`. Surface sites: Home's `dashboard:discover`, the review tab's file pane header (`review-mode:*`, the Open button, the notes tag) and its collapsed band (`diff-expand:<n>`), the goal tab's pickers and footer buttons, the scripts dock docked at the bottom, the setup wizard's Browse in Clone and Disk modes, the tour's `tour-use-prompt`, the terminal's `terminal-restart`, and the docked lead note's dismiss.
- **Pass.** Each fill reads `#e9e9e9` against `#f7f7f7`. In dark every pixel matches the build before the change. `cargo xtask lint`'s contrast check holds the token pairs (`crates/hyprlayer-ui/src/ground.rs`).
- **Reach.** here.

## Remove project
- **Drive.** `menu:remove-project`, optionally `remove-project-delete-files`, then `remove-project-confirm` or `-cancel`.
- **Pass.** `state.shell.removeProject` (`deleteFiles`, `pending`, `error`), then the path leaves `state.lists.projects`.
- **Visual.** Size Md, with a spinner on the confirm while pending.
- **Reach.** here.

## Project settings
- **Drive.** `{"op":"project-settings","path":"<p>"}` or `menu:project-settings`, then `psettings-nav:scripts|lead|files|branches|icon|health`, in that order. Lead, Files and Branches show for a git project only, Icon only when the server announces `project_icons` ([Icon page](#project-icon-page-544)).
  - Lead: `psettings-lead:harness`, `:remote`, `:open-rules`, `:rules-file`.
  - Files: type in `psettings-pattern-input`, then `psettings-pattern-add` and `psettings-pattern-remove:<n>`.
  - Scripts: `psettings-script:<kind>`. Health: `psettings-run-checks`.
- **Pass.** `state.shell.projectSettings` (`section`, `files.patterns`, `scripts.status`, `health.runs`, `lead.harness`, `icon`).
- **Visual.** Size X4, with a "Saving…" spinner.
- **Reach.** here. A real backend's health checks need `shared`.

## Project icon page (#544)
- **Drive.** Project settings, then `psettings-nav:icon` (`psettings-icon`). Each pick saves at once, with no Save button.
  - `icon-choice:owner|letters|glyph|image` (labelled Organization avatar, Letters, Icon, Image); Letters' swatches `icon-color:<slate|red|orange|amber|green|teal|blue|violet>`; Glyph's `icon-glyph:<name>` (`code`, `terminal`, `ship`…).
  - Image: `{"op":"pick","path":"<abs png>"}` first, then `icon-image-choose`; the pick answers the file dialog. The path is on the client's machine: the desktop reads it and uploads it. `crates/hyprlayer-e2e/fixtures/images/wide-300x200.png` works. A `.gif`, or a text file named `.png`, is refused; `icon-error:dismiss` clears it.
- **Pass.** `state.shell.projectSettings.icon` is `{available, current:{kind, color|glyph|image}, choice, saving, uploading, error, errorCode}`. Letters gives `current.kind:"letters"` with the hashed colour and paints `project-icon-letters:<p>:<initials>:<colour>` on the rail and with `titlebar-` in the title bar; `icon-color:teal` makes it `…:teal`. Glyph starts at `code`. An upload gives `kind:"image"`, `saving:false`, `project-icon-image:<p>`, and one 128×128 PNG in the server's `<data dir>/project-icons/`; any other choice, the RPC's included, removes it. A refused file gives `errorCode:"project_icon_unsupported"` and leaves `current` alone. `list_projects` reads the same icon back.
  - Stale: `set_project_icon` over RPC to Letters, then `upload_project_icon` with `expected:{"kind":"owner"}` is refused with `project_icon_stale`, and the page and rail keep Letters.
- **Visual.** The preview at the top matches the tile. The selected swatch has a 2 px ink border and a check. While an upload runs every choice dims and the button reads "Uploading…".
- **Reach.** here. The upload lock is too brief to catch live (the E2E scenario holds the link); the owner avatar and its badge need avatars from GitHub, or a debug server with `HYPRLAYER_AVATAR_BASE_URL` on a loopback stub. `crates/hyprlayer-e2e/tests/gpui_project_surfaces.rs` is the scenario.

## Server status menu
- **Drive.** `click status`, which opens `status-popover` while connected. The menu holds `server-menu:<rowKey>`, `server-menu-update` and `server-menu-manage`.
- **Pass.** `state.hosts.model.menu`. A row sets `confirm.kind` to `switch`; cancel it with `confirm-cancel`.
- **Visual.** A 306 px popover above the status bar.
- **Reach.** here, up to the confirm. Never confirm a switch.

## Server dialog, confirms and ssh prompts
- **Drive.** The dialog opens on its own while blocked ([shell.md](shell.md#connection-card-and-blocked-dialog)).
  - Host rows: `host-row:<dest>`, `host-test:<dest>`, `host-more:<dest>`, then `host-menu-edit|remove`.
  - Add a host: `hosts-add`, then `hosts-add-label|destination|confirm`.
- **Pass.** `state.hosts.model` (`dialog`, `blocking`, `confirm`, `install`, `checks`, `testing`, `prompts`) and `state.hosts.layer.list`.
- **Visual.** The dialog is size X2, a confirm is size Md, and an ssh prompt is size Sm.
- **Reach.** Lost and blocked are here. Install, update, ssh sign-in and the prompts need `remote-host`. `--attach` never offers an update.

## Settings → Servers
- **Drive.** `quick-settings`, then `quick-settings:link:servers`, or `settings-nav:servers`.
  - Header: `servers-info` toggles `servers-info-popover`, a panel inside the add card that covers nothing. `servers-add-destination` and `servers-add-label` take the new server, and `servers-add` adds it. `servers-test-all` tests every row; it shows only once a remote server is listed.
  - Each row has `server-install|retry|update|default|edit|remove:<key>`. Editing shows `server-edit-destination|label`, `server-save` and `server-cancel`.
- **Pass.** `state.shell.settings.page` (`rows[].{key, state, detail, actions}`, `draft`, `addError`, `editing`).
- **Visual.** The info popover is 320 px wide, and Esc closes it. A row spins while it tests.
- **Reach.** here. A real destination needs `remote-host`.

## Start servers at login (switch)
- **Drive.** `click servers-autostart`.
- **Pass.**
  - `state.shell.settings.page.autostart.on` flips, and `<run>/client/config/server-autostart-off` exists exactly when it is off.
  - The `detail` text: off reads "Your servers start when Hyprlayer opens." On reads "This machine's server starts when you log in, …", or "<label>'s server starts when <label> boots, …" over ssh (#439).
- **Reach.** here, from a debug build, which installs nothing. Under `--attach` the detail claims this machine's server starts at login, but nothing is installed. The install and the restart are [host-restart.md](host-restart.md).

## Archived worktrees
- **Drive.** Seed with `create_workstream`, then `archive_workstream`. Open it with `quick-settings:link:archived` or `dashboard:view-all`.
  - Filter: `archive-merged`.
  - Each row: `archive-restore:<id>`, `archive-keep:<id>`, `archive-delete:<id>`, then `archive-delete-confirm`.
  - All merged: `archive-purge`, then `archive-purge-confirm`.
  - If the old path is taken, a restore asks `restore-target-submit` (size Lg).
- **Pass.** `state.shell.overlay` is `{kind:"archive", rows[].{id, status, kept, exists}, purge, purged, error}`. A restore opens the workstream. Read it back with `list_archived_workstreams`.
- **Visual.** A 440 px popover at the gear. Each row and the purge show a spinner, and the confirms are size Md.
- **Reach.** here. A "merged" status needs a PR (`gh`).
