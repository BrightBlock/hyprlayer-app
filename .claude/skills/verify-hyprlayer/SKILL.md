---
name: verify-hyprlayer
description: Launch, health-check and drive the Hyprlayer desktop app (Tauri webview over the MCP bridge, or the GPUI client hyprlayer-native over its drive bridge) to prove a frontend or backend change at the real UI, with screenshots and side-effect evidence. Use whenever a change needs verifying in the running app, not just tests.
---

# Verify Hyprlayer in the running app

The surface is the Tauri desktop app's webview. Only a debug `tauri dev` build is drivable: `tauri-plugin-mcp-bridge` is compiled out of release builds. The server (`hyprlayer-server`) runs as a separate process the app spawns. Other surfaces (the `hyprlayer-server` CLI, remote hosts over ssh) are covered by `crates/hyprlayer-e2e`, not this skill.

The GPUI client is driven differently: see [The GPUI client](#the-gpui-client-hyprlayer-native).

A server a live check starts runs in a Docker container, and so does a remote host; the client runs on the real machine (plan Decision 27). See [Test servers in containers](#test-servers-in-containers).

Helper: `.claude/skills/verify-hyprlayer/verify.sh launch isolated|shared|container <run> | doctor <run-dir> | cleanup <run-dir>`. Run it from the repo root. It runs on macOS and Linux.

## Platform paths and keys

| | macOS | Linux |
|---|---|---|
| Profile config (`settings.json`, `hosts.json`, `account.json`) | `~/Library/Application Support/<ID>/` | `~/.config/<ID>/` |
| Profile data (`hyprlayer.db`) | `~/Library/Application Support/<ID>/` | `~/.local/share/<ID>/` |
| Server socket | `<data dir>/hyprlayer.sock` | `$XDG_RUNTIME_DIR/hyprlayer/<hash>.sock` <!-- src: crates/hyprlayer-server/src/socket.rs:11 --> |
| Shared CLI config | `~/Library/Application Support/hyprlayer/config.json` | `~/.config/hyprlayer/config.json` <!-- src: crates/hyprlayer-core/src/env.rs:118 --> |
| Run dirs | canonical `/private/var/…` | plain `/tmp/…` |
| `mod` in a chord | ⌘ (`Meta` in `webview_keyboard`, `metaKey` in a `KeyboardEvent`) | Ctrl (`Control`, `ctrlKey`) <!-- src: src/lib/keybindings/chord.ts:98 --> |
| File mode | `stat -f %Sp` | `stat -c %A` |

Recipes write ⌘ chords; read them as Ctrl on Linux. A few defaults differ by platform beyond that: `nav.dashboard` and the Library are `ctrl+1`/`ctrl+2` on macOS but `alt+1`/`alt+2` elsewhere. <!-- src: src/lib/keybindings/commands.ts:47 -->

## Launch

Every mode's server runs in a container (Decision 27); `verify.sh` never starts one on this machine.

- **isolated** (default): `tauri dev --no-watch`, so an edit elsewhere in the tree doesn't rebuild the app mid-recipe, with `HYPRLAYER_EFFECTS=record`, so Sign in opens no browser, a throwaway Tauri identifier `ai.brightblock.hyprlayer.verify-<id>` and a reserved port pair for Vite and the bridge (1431–1449 and 9231–9249). It starts its own container (`container.sh start ssh` on macOS, `socket` on Linux), seeds `verify-demo` there, writes the identifier's `hosts.json` to reach it, and `cleanup` stops it. Run `container.sh build` once first.
  ```bash
  .claude/skills/verify-hyprlayer/verify.sh launch isolated
  ```
  The script prints the run dir (`$TMPDIR/hl-verify/verify-<id>`) and the container's run dir (`BOX` in `run.env`), then blocks until the log says `connected to`, then runs doctor. It takes 1–2 minutes warm and several minutes cold. Ready means doctor passed. Attach only after that: attaching while setup is still connecting deadlocks the app.
- **container**: an isolated app on a container another step started, such as a second desktop on one session (session-sync.md) or a kept E2E sandbox (review-workspace.md): `verify.sh launch container <run>`. `cleanup` leaves that container running.
- **shared**: the user's running `.dev` instance (Vite 1430), with their real projects, sessions and thoughts tree, for the few recipes that need real data. It only attaches: with nothing on 1430 it refuses, because starting `.dev` would start its server on this machine. Never kill or restart it. `Hyprlayer Dev.app` is the `.main` profile, not `.dev`.

`launch` records the seed's path inside the container as `SEED` in `<run-dir>/run.env`, and the container's run dir as `BOX`. On macOS (ssh mode) `SEED` is `/home/e2e/verify-demo`, which only the container sees: read or change it with `container.sh sh <BOX> '<script>'`. On Linux (socket mode) it's under the mounted run dir, so the host sees it at the same path. The CLI config, `~/thoughts` and `~/.claude` a recipe touches are the container's, not the user's. Its claude is the stub (`goal_claude`): each turn replies `counter is <n>`, and the controls in `crates/hyprlayer-e2e/src/goal_stub.rs` script asks, permission requests, crashes and slow turns. A step that needs a real model's words can't run in a container. Once the page renders (Drive, step 1), import the seed from `webview_execute_js`:
```js
(async () => { await window.__TAURI__.core.invoke('import_local_folder', { path: '<SEED>', directoryName: null }); location.reload(); })()
```
Then click `a[aria-label^="Home"]`. Don't use `location.replace('/')`: on load the router replays `hyprlayer:last-route`, so `/` lands back on the last route. <!-- src: src/router.tsx:203 -->
Run dirs are canonical (`pwd -P`), because the app stores resolved paths: on macOS a `/var/…` path matches nothing stored under `/private/var/…`.

Teardown is `cleanup` (below).

### Keep the window off the user's screen (Hyprland)

Each build reports its own window class: release `Hyprlayer`, the dev install `Hyprlayer-Dev`, the `.dev` debug build `Hyprlayer-Debug`, and a debug build on a throwaway identifier `ai.brightblock.hyprlayer.<suffix>` `Hyprlayer-Debug-<suffix>`, in both clients. <!-- src: src-tauri/src/window_class.rs:6 --> <!-- src: crates/hyprlayer-desktop/src/shell.rs:46 --> So a rule per run routes that run's window, and no one else's, away from the user's workspaces. Hyprland's config here is Lua: `hyprctl keyword` is refused, so rules go through `hyprctl eval`. The agent shell may lack `HYPRLAND_INSTANCE_SIGNATURE` (take it from `ls $XDG_RUNTIME_DIR/hypr/`) and `WAYLAND_DISPLAY`/`DISPLAY` (copy them from a user terminal's `/proc/<pid>/environ`). Export them before `verify.sh` or `container.sh`.

With `HYPRLAND_INSTANCE_SIGNATURE` set, the scripts manage the rule. `verify.sh launch` adds one named `verify-<ts>` for the Tauri app and `cleanup` disables it. `container.sh start` adds one named after the run (`hl-verify-<suffix>`) for the GPUI client on the identifier it prints, and `stop` disables it. Each sends its window to a silent workspace of the same name, with `render_unfocused`, without which the GPUI client draws one frame on the unviewed workspace and then stops.

1. Snapshot the clients and the focus: `hyprctl clients -j | jq -S '[.[] | {address, pid, class, workspace: .workspace.name}] | sort_by(.address)' > before.json` and `hyprctl activeworkspace -j > aw-before.json`.
2. Launch. Check that `hyprctl clients -j` shows the app's pid with its run's class on the workspace of the same name, and that the active workspace did not change.
3. After `cleanup` or `stop`, diff the snapshot again. Nothing of the user's may change; other agents' runs may come and go.

Don't create a headless output when `hyprctl monitors` lists only `FALLBACK`, as a session with no display does. Hyprland moves FALLBACK's workspaces onto the new output, and Omarchy's `monitor-workspaces.lua` renumbers them into that output's block on `monitor.added`. The user's terminal went from workspace 1 to 52, and removing the output did not bring it back. Omarchy also records every new output in `~/.local/state/omarchy/monitor-workspaces`. A workspace rule has no name and can't be removed, so one that binds a workspace to an output stays for the rest of the session. A window on a workspace no one is viewing can stall `requestAnimationFrame` (see Gotchas), so drive a screenshot-heavy recipe only where the user isn't watching, or ask first.

## Doctor

```bash
.claude/skills/verify-hyprlayer/verify.sh doctor <run-dir>
```
It is read-only. It checks that `tauri dev` is alive, that the app binary is this repo's `target/debug/Hyprlayer`, that Vite owns its port, that the bridge port is owned by that app pid, that the app connected, that the run's container is running, and that the app spawned no server of its own. It prints the git build and the bridge port. Run it before the first drive, after anything surprising, and after any failed drive. A non-zero exit means don't drive.

## Drive

1. `driver_session start` with `port` set to `BRIDGE_PORT` from `run.env`. When two apps share a bundle id, pass the numeric port as `appIdentifier`.
   - A session left from an earlier run answers `Already connected` while pointing at a dead identifier. Run `driver_session status` and check its `identifier` against `IDENTIFIER` in `run.env`; if they differ, `stop` and `start` again.
   - Then wait for the page to render: doctor passing doesn't mean Vite has served the page. A first load took about 2 minutes. Poll `webview_execute_js` with `document.readyState === 'complete' && document.getElementById('root').childElementCount > 0` every ~10s.
   - `webview_wait_for` gives up after about 5s whatever its `timeout`, so it's no good for this wait. `webview_execute_js` has the same ~5s cap, so poll with one call per check (an in-script wait of ≤4s), not a loop.
2. Resize to ≤1800 logical px wide before screenshotting (`manage_window resize`, e.g. 1400×860). Wider windows time out.
3. Prefer stable handles: `aria-label`s (`Settings`, `Add project`, `New workstream in <project>`, `Server: <name>`, `Open manual checks`), `data-testid`s (`plan-goal-action`, `phase-goal-action`, `criterion-outcome`), dialog titles and placeholders. `webview_interact` with `strategy: "text"` clicks by label, and `right-click` opens context menus.
   - Names repeat across the sidebar, the header breadcrumb, the Files pane and the dashboard (`Verify map seed`, `README.md`, `Agent` vs `Agent 2`), so a text selector often needs `nth`. An XPath scoped by role, such as `//*[@role="tab"][normalize-space()="Agent"]`, is steadier.
   - `strategy: "text"` resolves to the nearest interactive ancestor. Text inside a non-interactive `label` can resolve to a whole dialog and click its center; use an XPath like `//div[@role="dialog"]//label[span[normalize-space()="<text>"]]`.
   - The rail's Home is `a[aria-label^="Home"]`: its label becomes `Home (Multiplexer mode on)`. <!-- src: src/routes/Root.tsx:1087 -->
4. `webview_keyboard type` replaces a controlled input's value (it never appends), so retype to change a field. Enter doesn't submit a form under the bridge, so click the submit button.
   - `press` with `modifiers` reaches `window` keydown handlers: `Meta`+`k` on macOS (`Control`+`k` on Linux) and the keybinding recorder work. A synthetic `contextmenu` dispatched from JS doesn't open the sidebar's row menus; use `webview_interact` `right-click`.
   - It can't empty a field: `press Backspace` doesn't edit the value. Type the next value over it, or, as a seed, set it through the native `value` setter and dispatch `input`.
   - In xterm, `press Enter` sends nothing. End the `type` text with `\n` instead.
5. To read or set live app state, import the exact module URL the page loaded. After HMR it carries a `?t=` stamp, and a plain `import('/src/…')` returns a stale duplicate instance:
   ```js
   const u = performance.getEntriesByType('resource').map(e => e.name).filter(n => n.includes('planPreviewStore')).pop();
   const store = await import(u);
   ```
6. Raw IPC: `window.__TAURI__.core.invoke('<snake_case_command>', { camelCaseArgs })`. Every required key must be present (e.g. `list_workstreams` needs `includeArchived`). Raw IPC skips react-query invalidation, so the UI won't refresh from it. A bare top-level promise comes back as `{}`, so wrap the call in an async IIFE.

The feature recipes are in [features/README.md](features/README.md).

## Evidence

Write everything to the `EVIDENCE` dir from `<run-dir>/run.env`, which is `target/verify/<run-id>/` (gitignored). Use `webview_screenshot` with `format: "png"` and a `filePath` inside it, and number files in drive order (`00-launched.png`, `01-dialog.png`, …). Proof standards:

- Drive the user's path (clicks, menus, typed text). Use IPC and store imports only to seed or to read back, never as the action under test.
- Capture the action and the resulting state, not just the final screen.
- Read side effects back through a second view: a list RPC's JSON, the file on disk, `git` refs. Save them as `.json`/`.txt` beside the screenshots.
- A file you edit in the shared thoughts tree is committed and pushed by auto-sync within seconds. Copy it into the evidence dir first, revert it right after, and use the `thoughts/` symlink path, never `~/thoughts`. An app write can reset the file mode, and `cp` over it keeps the new mode, so check `git -C thoughts/shared diff --summary` after the revert.
  - An isolated profile with no mapped git project doesn't sync: a scratch doc it created stayed uncommitted for two minutes. <!-- src: src/features/library/useThoughtsSync.ts:65 -->
  - A Library save keeps the mode: a `755` doc stayed `755` (#403). A plan tick once reset one to `644` (plan-tab.md); on Linux a tick kept a `755` plan at `755`.
- `localStorage` in the shared profile holds the user's routes and scopes. Snapshot it into `sessionStorage` at attach (it survives a reload) and restore any changed keys before cleanup.

## Cleanup

```bash
.claude/skills/verify-hyprlayer/verify.sh cleanup <run-dir>
```
It kills only the process tree under the recorded pnpm pid and removes the identifier's config, data and log dirs. For an isolated run it then runs `container.sh stop` on the run's container, which audits `~`; a `container` run leaves its container to whoever started it. It copies `dev.log` into the evidence dir first, and evidence is never removed. Run it after every failed iteration too. Afterwards nothing should listen on the Vite port (`lsof -nP -iTCP:<port> -sTCP:LISTEN`, or `ss -ltn` on Linux). Never `pkill Hyprlayer` or free port 1430: that kills the user's app.

## Test servers in containers

A live check never starts `hyprlayer-server` on the machine itself. `container.sh` runs it in a container built from the E2E container tier's images (`crates/hyprlayer-e2e/containers/`), with the server and the stub claude (`goal_claude`) built from this tree in the tier's builder. The container's only mount is the run dir, `/tmp/hlc-XXXXXX`, so the server can't write the machine's profiles or home. The client runs on the machine and draws real windows. Run it from the repo root:

```bash
C=.claude/skills/verify-hyprlayer/container.sh
$C build                      # images, then the server and goal_claude into target/e2e/linux[-amd64]/release
$C start ssh                  # or: start socket (Linux). Onboards the server, prints the run dir and the client's command line
$C start ssh --profile <dir>  # serves an existing profile dir laid out as an E2E sandbox, mounted at its own path
$C attach <run>               # prints that command line again
$C sh <run> '<script>'        # runs in the container as the server's user, from its home
$C rpc <run> <cmd> '<json>'   # one raw RPC; cmd start takes {"ws","input"} and starts a claude session
$C drive <run> '<op>'...      # the client's drive bridge, one reply per op
$C serve <run>                # socket mode: start the server again after a kill
$C stop <run>                 # refuses while the client runs; saves logs, removes the container by name, audits ~, removes the run dir
```

- Every container is named `hl-verify-<suffix>` and labelled `hyprlayer-verify=1` and `hyprlayer-verify.run=<run dir>`. Every subcommand that acts on a run checks the container's label against the run dir first. `stop` removes only that exact name, and if the container is already gone it still cleans up the run dir. List your own with `docker ps --filter label=hyprlayer-verify=1`. Leave other labels alone: `hyprlayer-e2e=1` is the tier, and other agents use their own.
- `--profile <dir>` mounts that dir only and runs the server on its `app-config`, `app-data`, `logs` and `home`. In ssh mode `~/.ssh/environment` points the relay's server at them, and since the mount reads as root-owned, the container user's `~/.gitconfig` includes the profile's and sets `safe.directory = *` for git and libgit2. `stop` leaves the profile dir alone. [review-workspace.md](features/review-workspace.md) serves a kept E2E sandbox this way.
- The client gets `TMPDIR` and `XDG_CACHE_HOME` inside the run dir. `TMPDIR` holds its drive socket and ssh control sockets. Without `XDG_CACHE_HOME`, Mesa's Vulkan driver writes `~/.cache/radv_builtin_shaders` on the Linux test host.
- `start` touches `<run>/audit.stamp` first. `stop` lists every path under `~` changed since then (a metadata walk, `find -newer`) into `$EV/audit-*.txt`. It skips `node_modules`, `target` and, on macOS, the TCC-protected folders, whose access would put a prompt on the user's screen. It sees only paths that still exist: a dir created and removed during the run shows up only as its parent's mtime. It prints two counts that must be zero: paths naming the run, and `~/.ssh`, `~/.hyprlayer`, Saved Application State and Mesa's shader caches. Other agents and apps write under `~` all the time, so attribute every other line in the list. `thoughts/shared/plans/assets/2026-11-30-verify-containers/` has worked examples.
- `start` onboards a fresh server (`init_thoughts_repo`), because a session launch needs the CLI config; it lands in the container. Seed a project the way `remote_host` does:
  ```bash
  H=$(sed -n 's/^HHOME=//p' <run>/run.env)
  $C sh <run> 'mkdir -p notes && printf hi > notes/README'
  $C rpc <run> import_local_folder "{\"path\":\"$H/notes\",\"directory_name\":null}"
  $C rpc <run> create_workstream "{\"project_path\":\"$H/notes\",\"title\":\"Check\",\"base\":null,\"mode\":\"folder\",\"branch\":null,\"branch_prefix\":null}"
  $C rpc <run> start '{"ws":"<id>","input":"bump the counter"}'   # the stub answers "counter is 1"
  ```
  Then click `projects:$H/notes`, `workstreams:<id>`, `status-sessions` and `sessions:<id>`, and read `state.session.rows`. The sessions button shows only on a workstream page and lists that workstream's sessions.

**macOS: `start ssh`.** The Mac runs no Docker: `container.sh` and `verify.sh` point `DOCKER_HOST` at the Linux test host (`scripts/remote-host.sh env`, x86_64, so the images are native amd64) unless `DOCKER_HOST` is already set. `build` rsyncs the tree to `~/hl-src/<worktree>` there, builds in the tier's builder on its cache volumes, and copies the binaries back to `target/e2e/linux/release`. The client reaches the container over the path it takes to any remote host: `ssh <host> "$HOME/.hyprlayer/server/<version>/hyprlayer-server" relay`. `start` publishes sshd on the test host's `127.0.0.1` only, and its firewall drops outside traffic to published ports anyway, so `<run>/ssh/config` reaches it with a `ProxyCommand ... -W 127.0.0.1:%p` hop through the test host. It installs the server at the version-keyed path and writes `<run>/client/config/hosts.json` with the container as the active host. It also stages the same binary in the client's `server-cache`, so `provision::inspect` compares the host's bytes with its own. `HYPRLAYER_SSH` points the client at a wrapper running `ssh -F <run>/ssh/config`, so `~/.ssh/config`, `known_hosts` and the user's agent never take part in the container's own hop. Socket mode and `--profile` need a local daemon: a Unix socket or a bind-mounted dir doesn't cross the network. A rebuild takes seconds.
- This covers the real supervisor, ssh, provisioning check, relay and handshake, as a remote host does. It doesn't cover what only a local server does: spawning and evicting it, the `.server-socket` handoff, the local CLI config, `SSH_AUTH_SOCK`/`DISPLAY` in the env overlay (dropped for a remote), local paths in the Files pane, and opening an editor or a folder on this machine. A change in those needs Linux socket mode or the E2E tier.
- The client's ssh ControlMaster outlives the client until `stop` removes the container.

**Linux: `start socket`.** `start` bind-mounts `<run>/srv` at the same path in the container and runs `serve` there as your uid, with `HOME` and the three `HYPRLAYER_APP_*_DIR` inside it and `XDG_RUNTIME_DIR` unset. The socket and `.server-socket` land in `<run>/srv/data` and mean the same on both sides, so `--attach <run>/srv/data` and `rpc` reach it directly. This covers the local attach path. `start ssh` works on Linux too. To restart the server, take its pid from `docker top <name> -o pid,args` (the line whose args are `/opt/hl/hyprlayer-server serve`), `kill -9` that exact pid, then run `$C serve <run>`. The client goes `lost`, then `connected` with `connects` risen.
- Build the client from a bundle in a scratch clone under `/var/tmp`, never the user's checkout, with `CARGO_TARGET_DIR` beside it and `ZIG=~/.local/share/mise/installs/zig/0.16.0/zig`. `/tmp` is a 14 GB tmpfs, too small for a target dir.

**The Tauri dev app.** `verify.sh launch isolated` starts and seeds its own container, and `launch container <run>` puts a second app, or an app on a `--profile` sandbox, on an existing one (see [Launch](#launch)). Proven on macOS (ssh mode) with doctor, a seed import, the kept `review_lifecycle` sandbox and two apps on one container, and on Linux (socket mode). The app's own profile (`~/Library/Application Support/<identifier>`, WebKit data) belongs to the client, and `cleanup` removes it.

## The GPUI client (`hyprlayer-native`)

A debug build serves a drive bridge: newline JSON on a Unix socket, or a named pipe on Windows, with the ops in ADR-0013 ("Drive bridge"). A release build serves it only with the `drive-bridge` feature. There is no MCP server and no `verify.sh` mode for it. Windows is [below](#windows).

Never run it bare. Its default profile is `.dev`, and its supervisor replaces a `.dev` server built from another tree. Always pass `--profile-dir` in the run dir, and point it at a container server (above): `--attach <run>/srv/data` in socket mode, `hosts.json` in ssh mode. Launch it with the command line `container.sh start` prints, which also sets `TMPDIR` and `XDG_CACHE_HOME`:

```bash
cargo build -p hyprlayer-desktop --bin hyprlayer-native
C=.claude/skills/verify-hyprlayer/container.sh
$C build
R=$($C start ssh | sed -n 's/^run: //p')    # macOS; on Linux, start socket
$C attach $R                                 # run the printed command; it writes $R/client.pid
drive() { $C drive $R "$@"; }
until [ -f $R/client/data/native-drive-socket ]; do sleep 0.5; done
drive '{"op":"state"}' '{"op":"ids"}'        # connection.state "connected"
```

**The feature map is [features/gpui/README.md](features/gpui/README.md):** every GPUI feature with its drive path, pass condition and reach, plus the standing [visual checklist](features/gpui/README.md#visual-checklist) each capture gets at 1x and 2x. Helpers for it:
- `sway.sh start|env|scale|shot|stop <run>` runs a private headless sway for 1x and 2x captures on Linux. It leaves the user's Hyprland alone ([Captures](features/gpui/README.md#captures-at-1x-and-2x)).
- `container.sh settings <run> '<jq filter>'` rewrites the container server's AppSettings (camelCase, as `get_app_settings` answers them): `'.multiplexer.enabled = true'`.
- `container.sh stub <run> pty-claude|pty-codex|screen-tui` installs one of `hyprlayer-e2e`'s PTY stubs in the container's `engines/` and prints its path, for an engine's `command`.
- `RPC_FULL=1` in front of `container.sh rpc` prints the whole answer instead of its first 3000 characters.
- On Linux the chords are ctrl where macOS has ⌘: `ctrl-q`, ``ctrl-` ``, `ctrl-r`, `ctrl-shift-f`. The `cmd-` keystrokes below are macOS's: on Linux, send `ctrl-` in their place.

- Launch it with `HYPRLAYER_EFFECTS=record` in front of the printed command line. Copy, Open, Sign in, sounds, notifications and Quit then land in `state.effects` (`[{"op":"openUrl","url":…}]`) instead of touching the machine; without it `effects` is `null`. Only call sites moved onto `effects::run` are covered: the account popover's browser, the title bar's Open in menu, quitting, the Full Disk Access notice's Open Settings…, Copy diagnostics, Reveal logs, Send test, an agent's needs-you notification, Settings' Config row (copy, Reveal in Finder, Edit config), Claude's settings file, Codex's and OpenCode's Open in Finder, the harness Docs links, and every link the Browser card steers (`effects::open_link`: a terminal link, the web preview, OpenCode's sign-in page), which records `browser` when one is chosen. Settings → Servers' Start servers at login is not covered: see its bullet below. More recent call sites are covered too: the PR pill, the check rows, the lifecycle card's Open PR, the review's Open, `library-web-url`, Updates' copy, the providers' Docs, a skill's copy and `skill-repo`. `skill-menu:reveal` and `doc-reveal` bypass `effects` and open the real file manager, so don't click them unrecorded on a shared screen. `{"op":"fail","effect":"copy"}` (or `openPath`, `reveal`, `notify`…, `"on":false` to stop) makes the recorder answer that effect as failed, for a failure toast or note. `HYPRLAYER_FULL_DISK_ACCESS=denied|granted|unknown` fixes the Full Disk Access status, so the notice shows without touching the machine's privacy settings (`thoughts/shared/plans/assets/2026-11-30-gpui-g11h/system/`). A container server is remote, so Open in detects no apps there, as in Tauri; `HYPRLAYER_EDITORS=<json file>` (a list of `EditorTarget`s) gives the menu a fixed list instead, and on Tauri `queryClient.setQueryData(['editor-targets'], list)` does the same (`thoughts/shared/plans/assets/2026-11-30-gpui-g11h/open-in/`). `HYPRLAYER_BROWSERS=<json file>` does the same for the Browser card (`['browser-targets']` on Tauri), whose detection otherwise reads this machine's apps (`thoughts/shared/plans/assets/2026-11-30-gpui-g11h/system/`).
- Fonts: `{"op":"fonts"}` lists each type token's resolved family and whether it fell back, which a state dump can't show. For a type parity check, `{"op":"specimen"}` shows every token in place of the page and answers the rows. Render the same rows over the Tauri app with the `index.css` classes, size the GPUI window 34 pt taller for its title bar, and compare with `thoughts/shared/plans/assets/2026-11-30-gpui-fonts/scripts/side-by-side.py`.
- Tracked ids: `projects`, `workstreams`, `sessions`, a row as `projects:<path>`, `workstreams:<id>` or `sessions:<id>`, `status`, and on the lost-connection card (bottom-right, over the page) `recovery`, `recovery-title`, `recovery-message` and `recovery-retry`. A blocked connection (`state.connection` `blocked`: a wrong `--attach`, a host that refuses) shows the hosts dialog instead: `hosts-dialog`, `hosts-badge`, `hosts-message`, `hosts-remedy`, `hosts-use-local` and `hosts-relaunch`. Never click the last two in a verify run: a relaunch drops `--attach` and the client spawns a server on this machine. A list in `state` is `null` unless it was read on the live connection.
- A session (open the sessions popover with `status-sessions`, then click `sessions:<id>`; the rows exist only there): `row:<item id>` per transcript row, `transcript:older`, `plan:<tool use id>`, `preview` and `preview:close`, `permission:<request id>:allow|session|deny`, `auth:<row id>` and `auth:<row id>:retry` (the sign-in card; its row carries `auth: true` in `state.session.rows`), `question:<request id>:option:<n>|other|back|submit|skip`, `queued:<n>:cancel`, and the composer's `composer:box`, `composer:input`, `composer:send`, `composer:stop` (while a turn runs), `composer:mode` (with `composer:mode:<stage>` while its menu is open, before the start only), `composer:goal`, `composer:clear` (started only; `clear-context-confirm` when live), `composer:attach` (with `composer:attach:files|screenshots`), `composer:suggestion:<n>`, `composer:attachment:<n>:remove`, `composer:pull`, `composer:send-anyway` and `composer:dismiss`; the prompt stack's `history:bar:<n>` (`history:preview` while one is hovered, `history:more` past eight); and the tasks panel under Changes in the workstream aside: `tasks:panel`, `tasks:header`, `tasks:row:<n>` and `tasks:spinner` (an in-progress task while the turn works), with `tasks`, `tasksDone` and `tasksCollapsed` in `state.session`. That panel reads a native chat's transcript only; a PTY agent's tasks show in the board table (below). The composer's `/` menu: `state.session.composer.menu` is `null` while closed, else `{kind: "Command"|"File", query, active, rows}`, each row its sigil and name (`/clear`; codex lists `$` rows). The rows are the harness's built-ins and the server's skills and commands, not the stub's `init`, and they come back after a reconnect. Esc closes the menu for that token only: delete the `/` and type it again and it reopens. Enter on an open menu picks the active row and leaves no newline. `/model`, `/effort` and `/permissions` open the status bar's menu (`state.shell.controls.open`); a command only claude's terminal UI has (`/vim`) leaves the draft as typed and sets `composer.error` (`/vim only works in the Claude Code terminal UI.`). A fresh Agent tab has no session: `state.session` is `null` and its tab's `view` in `state.shell.tabs` is `{unstarted: true, composer}`; `type`, `paste` and `key` reach its composer, and Enter starts the session in the picked mode. `state.session.rows` is what the transcript painted (`painted` says whether the last frame drew the newest), `composer` its text, menu, notice and question. `{"op":"type","text":…}` then `{"op":"key","keystroke":"enter"}` sends; `cmd-enter`/`ctrl-enter` steers and `escape` interrupts. `clipboard {image}` or `clipboard {text}` stages content in the drive bridge. `paste` sends it to the composer. `{"op":"drop","id":"composer:input","paths":[…]}` drops files on the chat as Finder does: an image is copied in, any other file attaches by path.
- `click` draws a frame in place first and hits that frame's hitboxes, on a covered window too.
- Server restart (socket mode): `kill -9` the server's pid from `docker top <name> -o pid,args`. `state` shows `lost` and `painted` lists `recovery`. Run `$C serve $R`. The client retries 1, 2, 5 and 15 s after the drop, then every 30 s, so `state` turns `connected` within 30 s, with `connects` risen and the lists back. `drive '{"op":"click","id":"recovery-retry"}'` retries at once. The server also stops on its own when its last client leaves and no `claude` is installed, so restart it after quitting the client.
- `drive '{"op":"quit"}'` quits cleanly, whatever confirm-quit says (⌘Q and the window's close button ask first while it is on): it saves `$R/client/config/native-window.json` and ends any ssh relay. Wait for `$R/client.pid` to exit, then `$C stop $R`.
- Never launch it without `--attach` or an active host in `hosts.json`: it would spawn a server on this machine, as a release launch does.
- A second launch with the same `--profile-dir` exits and brings the first window forward.
- `state` answers `visible`, the window's `bounds` and `renders`, a count of drawn frames that stands still while the window is idle and rises by one per read. A window can draw no frames on its own: on macOS when it is covered, minimised, hidden or on another Space (`visible` is `false`), and on Hyprland behind a lock screen (`visible` stays `true`). So `ids`, `find`, `click`, `hover` and `state` each draw one frame in place first, and `painted` is current either way. On macOS, launch the same command again to bring the window forward. On Wayland check `hyprctl monitors -j` before trusting a `capture`, which grabs whatever covers the window's rectangle, the lock screen included.
- macOS `capture` answers the window number it gave `screencapture -l`.
- Before a capture run:
  - Omarchy: `pgrep hyprlock` and `loginctl`'s `LockedHint` miss Omarchy's own locker. Open a test capture first and check it isn't the lock screen.
  - Hyprland, Lua config: `hyprctl dispatch 'hl.dsp.dpms({ action = "on" })'` turns outputs on; `dpms on` and `hl.dsp.dpms("on")` don't.
  - macOS: `capture` needs Screen Recording for the app; without it the reply is `could not create image from window`.
- macOS notifications: the bare binary answers `notify` with `no bundle identifier`. To test one, bundle it, then accept the permission prompt on the first `notify`. The bundle sits under the worktree, not `$TMPDIR`: a three-key plist in `$TMPDIR` is refused with "Notifications are not allowed" and no prompt, while this one reached the prompt (which of the changes matters is untested). A human must click Allow; an unattended prompt was recorded as denied after about 5 s:
  ```bash
  A=$PWD/target/live/HyprlayerNative.app/Contents; mkdir -p $A/MacOS
  cp target/debug/hyprlayer-native target/debug/hyprlayer-server $A/MacOS/
  plutil -create xml1 $A/Info.plist
  plutil -insert CFBundleIdentifier -string ai.brightblock.hyprlayer.verify-native $A/Info.plist
  plutil -insert CFBundleExecutable -string hyprlayer-native $A/Info.plist
  plutil -insert CFBundleName -string HyprlayerNative $A/Info.plist
  plutil -insert CFBundlePackageType -string APPL $A/Info.plist
  plutil -insert CFBundleShortVersionString -string 0.1.0 $A/Info.plist
  plutil -insert CFBundleVersion -string 1 $A/Info.plist
  codesign -s - --force --deep $A/..
  TMPDIR=$R/tmp XDG_CACHE_HOME=$R/cache HYPRLAYER_SSH=$R/ssh/ssh $A/MacOS/hyprlayer-native --identifier ai.brightblock.hyprlayer.verify-native --profile-dir $R/client &
  ```
- Linux (Hyprland): a throwaway identifier's window class is `Hyprlayer-Debug-<suffix>`, and `container.sh start` routes it (above). `.dev` is `Hyprlayer-Dev` and the release is `Hyprlayer`. `capture` runs `grim -g` on the geometry `hyprctl clients -j` gives for the app's pid. A copy check needs `{"op":"key","keystroke":"ctrl-c","mode":"compositor","focus":true}`, because an in-app key has no input serial. `focus` moves keyboard focus, and may switch the visible workspace, to the app's window; the G1 probe focused first. Only a single modifier is proven. Both need `HYPRLAND_INSTANCE_SIGNATURE` and `WAYLAND_DISPLAY` in the app's environment.
- Omarchy: `state.theme` reports the installed `mode`, the Omarchy theme name (`null` when following the OS), `surface` and gpui-component's `titleBar`, which match while the chrome follows. Never touch the user's own theme. On Linux, launch the client with `XDG_STATE_HOME` pointing at a throwaway dir, which `dirs::state_dir` honours when absolute. On macOS that var is ignored, so give the client `HOME=$R/chome` and use `$R/chome/Library/Application Support/omarchy` in place of `$X/omarchy`. `theme.name` must exist before launch, or nothing is watched:
  ```bash
  X=$R/xdg-state; T=~/.local/share/omarchy/themes; ls $T/tokyo-night/colors.toml $T/catppuccin-latte/colors.toml
  mkdir -p $X/omarchy/current
  echo tokyo-night > $X/omarchy/current/theme.name; ln -sfn $T/tokyo-night $X/omarchy/current/theme
  TMPDIR=$R/tmp XDG_CACHE_HOME=$R/cache XDG_STATE_HOME=$X target/debug/hyprlayer-native --identifier ai.brightblock.hyprlayer.verify-omarchy --profile-dir $R/client --attach $R/srv/data 2> $R/client.log &
  until [ -f $R/client/data/native-drive-socket ]; do sleep 0.5; done
  drive '{"op":"state"}'    # theme.omarchy "tokyo-night", mode "dark"
  ln -sfn $T/catppuccin-latte $X/omarchy/current/theme; echo catppuccin-latte > $X/omarchy/current/theme.name
  until drive '{"op":"state"}' | grep -q '"omarchy":"catppuccin-latte"'; do sleep 0.5; done   # within 2 s; mode "light", surface == titleBar
  rm $X/omarchy/current/theme.name
  until drive '{"op":"state"}' | grep -q '"omarchy":null'; do sleep 0.5; done   # back to the OS appearance
  ```
  If `ls` finds no `colors.toml`, set `T=$PWD/crates/hyprlayer-e2e/fixtures/omarchy`. Capture before and after for the PNGs.
- Scripts dock: `{"op":"key","keystroke":"cmd-`"}` toggles it (`terminal.open`), `cmd-r` runs or stops Run, `cmd-shift-f` is full height. `state.shell.scripts` has `position`, `height`, `maximized`, `running` (any workstream) and the shown workstream's `dock` (`shown`, `fold`, `tab`, `shells`, `running`, `body`, `status`, and the shown terminal's `view`). Tracked ids: `scripts-button` (`scripts-button:running`), `scripts-dock`, `scripts-dock:resize`, `:header`, `:minimize`, `:position`, `:tab:setup|run|terminal:<n>` (`:tab:terminal:<n>:close`, `:tab:run:running`), `:tabs-left|right`, `:new-terminal`, `:open-port`, `:clear`, `:run`, `:options` (`:configure`), `:body`, `:start-run`, `:edit-scripts`, `:setup-configure`, and `scripts-aside` when it sits right. A dock terminal paints `terminal-grid` too, so with the dock open that id may name either grid. Bounds parity against Tauri: `thoughts/shared/plans/assets/2026-11-30-gpui-scripts-dock/scripts/`.
- Web preview tab: the globe (`tab-preview:<pane>`) appends a `web` tab whose `key` is the normalized URL (`null` until Enter). Its `view` is `{url, opened}`, `opened` listing every URL handed to the system browser. Enter, Reload and Open in browser go through `effects::open_link`: under `HYPRLAYER_EFFECTS=record` they land in `state.effects`, otherwise they open the real browser. A restored tab never opens. Tracked ids: `web-bar:<tab>`, `web-url:<tab>`, `web-reload:<tab>`, `web-open:<tab>`, `web-empty:<tab>` or `web-opened:<tab>`, `web-title:<tab>`, `web-body:<tab>`. Bounds parity against Tauri: `thoughts/shared/plans/assets/2026-11-30-gpui-web-preview/scripts/`.
- Lead dock (any git project's board, before the Lead starts too): `state.shell.lead` has `dock` (the phase: `closed`, `growing`, `open`, `fading`, `shrinking`), `reply` (the collapsed header's latest reply), `chat` (the expanded chat's rows), `width` (the Lead panel's), `running`, `host` (`cores`, `meters`), `remoteControl`, `remoteUrl`, `note` and `question`. Tracked ids: `board-page`, `lead-dock`, `lead-dock-header`, `lead-dock-expand`, `lead-dock-remote` (the toggle), `lead-dock-open` and `lead-dock-copy` (while a link exists), `lead-dock-input`, `lead-ask-send`; expanded, `lead-dock-panel`, `lead-dock-panel-header`, `lead-dock-minimize`, `lead-dock-panel-remote|open|copy`, `lead-dock-split`, `lead-panel-edge` (drag it), `lead-panel`, `lead-panel-queue`, `lead-panel-running` with `lead-running:<workstream>` rows, `lead-panel-host` around `lead-panel-stats` and `lead-host` (`lead-host:cpu|memory|swap`). Copy link and Open in Claude go through `effects`, so launch with `HYPRLAYER_EFFECTS=record` and read them in `state.effects`; without it they reach the user's clipboard and browser. The container's `goal_claude` answers Remote Control with `https://claude.ai/code/session_e2e_lead`. Also tracked: `lead-dock-panel-restart` (Restart Lead), `lead-dock-harness-pending`, `lead-chip`, `lead-card`, `lead-note` (`lead-note-dismiss`) and a queued item's `lead-queue:<id>`. Bounds parity against Tauri: `thoughts/shared/plans/assets/2026-11-30-gpui-lead-dock/scripts/`.
- Session extras: `state.extras` has `chips` (the shown project's pinned prompts), `sessions` (the sessions popover: `open`, `view`, `workstream`, `current` and `archived` rows), `badges` (the focused pane's `pane`, `spawnedBy`, `presence`) and `pty` (the focused terminal agent's `engine`, `terminal`, `permission`, `choices`, `bypass`, `model`, `effort`, `efforts`, `adopted`). Tracked ids: `prompt-chip:<n>`, `status-sessions`, `sessions-popover`, `sessions-view:current|archived`, `sessions-filter`, `sessions:<id>` (`sessions:pty:<terminal>`), `sessions-archive:<id>`, `archived:<key>` with `archived-restore:<key>` and `archived-delete:<key>` (`<key>` is `session:<id>` or `tab:<n>`), `archived-delete-confirm`, `badge-spawned-by:<pane>`, `badge-presence:<pane>`. A terminal agent's controls are the status bar's (next bullet). `view.toggleArchivedAgents` (⌘⇧A) opens the archive on a workstream page. Bounds parity against Tauri: `thoughts/shared/plans/assets/2026-12-01-gpui-session-extras/scripts/`.
- Status bar controls, for a chat or a terminal agent alike: `state.shell.controls` has `harness`, `interactive`, `context`, `permission`, `model` (`label`, `active`), `effort`, `efforts`, `open` (the open menu: `model`, `effort`, `permission`), `cursor`, `probes` and `goal`. Tracked ids: `status:model`, a row `status:model:<key>` (a terminal claude's `status:model:claude:<key>`), `status:model:more:<group>`, `status:model:separator:<group>`, `status:model:harnesses`, `status:effort` (`status:effort:<key>`), `status:permission` (`status:permission:<mode>`), `status:restart`. A harness group with no models paints `status:model:empty:<group>`, reading `Not installed` when the bootstrap reports its binary missing and `No models` otherwise; the note is not in `state`, so read it with `ids` or `painted`. In the container codex and opencode aren't installed, and the stub's empty model probe gives claude the fallback catalog, so only `Not installed` shows. A terminal claude's model pick is driven server-side through claude's own `/model` picker, More models included, or relaunches an idle agent with `--model`; a refusal toasts `Model not changed: <reason>` in `state.shell.toast.message`. The container's `goal_claude` paints no TUI, so a terminal agent's pick needs a real claude (shared); `PTY_CLAUDE --stub-tui` covers it in E2E.
- Board table: `board-view-table`, then `table-rows-workstreams` or `table-rows-agents`; a row is `table-row:<key>` (the terminal id for a terminal agent, the session id for a chat, the workstream id for a workstream), with `table-details`, `table-detail-close`, `table-context:<key>` and `table-harness:<key>`. `state.shell.board` has no rows, so read a hooked terminal claude's or codex's tasks with `$C rpc $R list_pty_agents '{"workstream_id":null}'` (`tasks`: `done`, `total`, `active`) and the TASKS cell with a `capture`. A chat row's TASKS comes from its transcript and is reachable here. A terminal row's needs a real hooked claude, codex or opencode (shared).
- Settings → Servers, Start servers at login: `quick-settings`, `quick-settings:link:servers` (or `settings-nav:servers`), then the switch `servers-autostart`. `state.shell.settings.page.autostart` has `on` and `detail`. Drive it from a debug build only, or with `HYPRLAYER_NO_AUTOSTART=1`: a release build with `drive-bridge` installs a login service (a systemd user unit, a LaunchAgent or a logon task) for a server it owns, and over ssh a service on the host at every connect, and `HYPRLAYER_EFFECTS=record` doesn't catch either. In a debug build the switch only writes or removes `$R/client/config/server-autostart-off`, and `detail` names the connected server without any install's outcome, so a drive proves the switch, its saved choice and which server the line names, not the install. The install and the host OS's restart have their own release-profile drive, with its mandatory cleanup: [features/gpui/host-restart.md](features/gpui/host-restart.md). No E2E scenario covers the install or the remote script: prove them live, from a release build on a throwaway host (check the unit, LaunchAgent or logon task it writes, then turn the switch off and check it's gone). The swap follow is verify-server-switch-over's `svc` configs.
- Terminal tabs: `drive '{"op":"terminal-spawn","command":"bash"}'` answers a `terminal` id that needs no workstream; `{"op":"terminal-open","kind":"attach","terminal":"<id>"}` opens it as a tab on the shown workstream's page (`shell`, `agent` and `script` too; pass `workstream` to name another, and the page opens). Every tab needs a workstream, so a project-less throwaway profile can't open one. Seed a folder workstream in the container (above), or serve a kept E2E sandbox (`HYPRLAYER_E2E_KEEP=1` on `gpui_terminal`) with `container.sh start <mode> --profile "$SB"`, never G5's host `serve.sh`. Type through `key` to test the key path, or `terminal-type` for raw bytes. Each terminal tab's `view` in `state.shell.tabs.panes[].tabs[]` has `painted` (what the grid drew) beside `screen` (its `FrameScreen`); a live program like `top` changes between the two. Its `cell` is the grid's pixel cell, so a click lands at `terminal-grid`'s origin plus `cell` × (col + 0.5, row + 0.5). Mouse goes to a program that tracks it unless `shift` is set on `drag` and `scroll`. A shell with bracketed paste (zsh, bash 5.3) holds a pasted line until Enter. A terminal agent's tab title is `state.shell.tabs.panes[].tabs[].title`: after `/clear` (claude) or `/clear` and `/new` (codex) it keeps the old title until the new conversation is titled, unless the tab was an action's (Commit, Validate). `list_pty_agents` then shows a new `providerSessionId`, with `title` and `tasks` cleared, and a codex keeps the bar's model, effort and mode. PTY_CLAUDE's `clear` starts a new conversation (a fresh `providerSessionId`). Retitling needs a real claude or codex (shared).
- A covered macOS window, or a Wayland one behind a lock screen, draws no frames on its own, so the bridge's reads draw one in place without raising or moving it. That updates `painted`, not the screen: bring the window forward before a `capture`. Never send `resize` to force a frame: a run that flipped the width 1280↔1281 before each read made the window visibly jiggle on the user's screen. `capture` needs Screen Recording; without it, state dumps are the evidence.
- Never run `claude` in a tab against the real home. On Unix the container server's `HOME` is throwaway. On Windows set `CLAUDE_CONFIG_DIR` and `USERPROFILE` in the tab's own shell, not inside a nested `pwsh -Command`, where the outer shell expands the variables first: a G5 run started claude on the real profile that way, and its account sync rewrote credentials and synced skills.
- The repeatable version of these checks is the E2E tier: `scripts/e2e.sh affected` runs the scenarios the branch reaches (`gpui_skeleton`, the terminal's `gpui_terminal`, an idle window's `gpui_idle`: no frames, fixed bounds, a read's one frame in place on a covered or unpresented window). Validators run `affected` too; `scripts/e2e.sh full` runs once on main per batch, and validators reuse the builder's parity captures rather than re-shooting them.

### Windows

The scripts are in `windows/`, from the G5, G7, G10 and G11 runs. After any edit, run `windows-check.sh` on the Mac: it builds `hlwin.cs` as C# 5 against .NET Framework 4.8 (the box's `csc`), checks every `.ps1` against Windows PowerShell 5.1 syntax and ASCII, and exercises `wrun.sh`'s helpers. These are rules, not tips. A run that can't keep one stops.

1. **Never start claude, codex or a server on the user's real profile.** A live check's server runs in a Linux container (Decision 27; [Container server](#container-server-on-windows) below). Every process you start in the session gets `HOME`, `USERPROFILE`, `APPDATA`, `LOCALAPPDATA`, `TEMP`, `TMP`, `CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `XDG_{CONFIG,DATA,STATE,CACHE}_HOME` and the three `HYPRLAYER_APP_*_DIR` inside the run dir. `hlwin.exe start` sets them, prints each as an `env` line, and refuses a start whose env leaves the run dir or names a dir that doesn't exist. `build-helper.ps1` makes those dirs, and `run\home\AppData\{Roaming,Local}`: the CLI config resolves through `USERPROFILE`'s `AppData\Roaming`, and without it the server reads `.\hyprlayer\config.json` from its cwd. `e2e.ps1` moves the home and temp variables, and the harness sandboxes the servers it starts. Each var is there because a run leaked without it: claude's MCP log cache went to the real `%LOCALAPPDATA%\claude-cli-nodejs` (G7), and the server's codex version probe wrote `~\.codex\tmp\arg0-windows` (G7k).
2. **Never open a console window in the user's session.** Start in-session processes only through `hlwin.exe`, a winexe that starts children with `CreateNoWindow`. A task whose action is `powershell` or `cmd` flashes Windows Terminal, even with `-WindowStyle Hidden`; one flashed over a game. The client's own window is the only window a run opens.
3. **Over SSH, run a binary directly or `powershell -NoProfile -ExecutionPolicy Bypass -File`; never `-Command`.** A nested `pwsh -Command` expanded the paths in the outer shell and started claude on the real profile. `wrun.sh`'s `ps1` and `bps1` wrap `-File`. Read and append files with `rf.ps1` and `af.ps1`. Every check runs before cleanup deletes the scripts; G11b and G11d each slipped to `-Command` for a pipe listing after that.
4. **Run only while the user is idle, measured in their session.** `idle_ok` takes six `GetLastInputInfo` samples through the task and stops unless there are exactly six, each at least 2 min, with explorer in the foreground. An SSH-side check reads uptime, not input, and passed while the user was playing. Gate before anything starts, and before keep-awake, whose mouse moves reset input idle.
5. **Leave the user's processes alone** (codex, node, their `hyprlayer-server` and claude). Stop only the pids `wrun start` printed, with `stop.ps1`: it refuses a pid whose exe or command line isn't under `$B`, and stops that pid's descendants, skipping any child older than its parent. A bare `taskkill /PID` left the server's claude and its MCP server running. Snapshot `procs.ps1` before and after.
6. **Never touch the user's credential files: claude's `.credentials.json`, codex's `.codex\auth.json` and OpenCode's `opencode\auth.json`.** Don't read, copy, hash or check the expiry of any of them. `mtimes.ps1` lists the two `auth.json` files by timestamp and size from file metadata, never opening them. A claude turn on the Windows test host uses the E2E stub claude. A run that truly needs a real login stops and asks the Lead, who asks the user.

**Set up**, from the repo root on the Mac. `N` names the task and `%USERPROFILE%\<N>`, `W` is a local scratch dir and `EV` the evidence dir:
```bash
N=hl-verify W=<scratch> EV=<evidence>; source .claude/skills/verify-hyprlayer/windows/wrun.sh   # sets WH (HL_WINDOWS_HOST), and B and R from its USERPROFILE
ssh $WH "mkdir $N"; scp -q .claude/skills/verify-hyprlayer/windows/* $WH:$N/
ps1 .claude/skills/verify-hyprlayer/windows/build-helper.ps1 -Name $N   # csc rc=0, then the /IT task
idle_ok > $EV/idle-check.txt || exit 1   # the user is active: stop
bps1 procs.ps1 > $EV/processes-before.txt; bps1 mtimes.ps1 > $EV/mtimes-before.txt; date -u +%FT%TZ > $EV/since.txt
```

**E2E tier.** Built on the box from a bundle of the branch. `e2e.ps1` filters PATH, because zig aborts on dirs SSH can't read (WinGet's links, Codex's `bin`). It redirects every home and temp variable into `%USERPROFILE%\<N>` and runs the cross-platform scenarios: `-Tests` with `--features gpui`, `-CoreTests` without it. The checkout converts goldens to CRLF, so it compares each report with line endings normalised. It audits the user's dirs before and after.
```bash
git bundle create $W/src.bundle <branch> && scp -q $W/src.bundle $WH:$N/
ps1 .claude/skills/verify-hyprlayer/windows/e2e.ps1 -Branch <branch> | tee $EV/e2e.log   # "<t> matches golden", no "AUDIT CHANGED"
```

**Live check.** A live check runs a release exe with the bridge, built on the box: gpui's shaders compile only with Windows' fxc, and a debug build for Windows made elsewhere has empty ones. `live-build.ps1` builds `hyprlayer-native`, `hyprlayer-server` and `goal_claude` from the bundle, like the E2E tier, and copies them into `$N`:
```bash
git bundle create $W/src.bundle <branch> && scp -q $W/src.bundle $WH:$N/
ps1 .claude/skills/verify-hyprlayer/windows/live-build.ps1 -Branch <branch> | tee $EV/live-build.log   # "build rc=0"
```
#### Container server on Windows

Unproven: the box was offline when Decision 27 landed. A named pipe can't cross into a Linux container, so `--attach` can't reach a containerized server, and the route is ssh mode, as on the Mac. Run these read-only checks at its next boot, after the idle gate, and stop at the first failure:
1. `docker version --format '{{.Server.Os}}'` prints `linux`: Docker Desktop on the WSL 2 backend. Try it over SSH and through `wrun start` (the engine's pipe may only answer in the user's session). With no Docker or no Linux engine, stop and ask the Lead; never install Docker Desktop or WSL.
2. `C:\Windows\System32\OpenSSH\ssh.exe` exists.
3. Under `hlwin`'s env, `ssh.exe -G hl-verify` reads `run\home\.ssh\config`. If it does, the client needs no `HYPRLAYER_SSH` wrapper. If it reads the real profile's, stop: a `.cmd` wrapper may open a console window (rule 2).

Then the recipe:
1. On the Mac, `container.sh build`. Copy `hyprlayer-e2e/remote-host:amd64` to the box (`docker save | gzip`, then `docker load` there) with `target/e2e/linux-amd64/release/{hyprlayer-server,goal_claude}`.
2. On the box, do what `container.sh start ssh` does: `docker run` with `--label hyprlayer-verify=1`, `--publish 127.0.0.1::22` and no mounts, a fresh key in `run\home\.ssh`, the server at `~/.hyprlayer/server/<version>/` and `goal_claude` as `~/bin/claude` in the container, and the container's `settings.json`. Write `run\home\.ssh\config` with `IdentityAgent none` and a `UserKnownHostsFile` in the run dir, and `hosts.json` in `run\client\config`.
3. Start only the client with `wrun start`, without `--attach`, then seed and drive as on the Mac. `rpc.cjs` takes a JSON argv as its first argument, so `["ssh.exe","hl-verify","\"$HOME/.hyprlayer/server/<version>/hyprlayer-server\" relay"]` reaches the container.
4. Remove the container by its exact name and the image you loaded, then run the audit below.

The in-session server below is how G5 to G11 ran. Use it only if the Lead says so after the checks above fail. Each `wrun start` writes its `env` lines and a `pid` line to keep for cleanup:
```bash
ssh $WH "mkdir $N\\bin && copy $N\\goal_claude.exe $N\\bin\\claude.exe"
printf '{"worktreeRoot":"%s/wt","reposRoot":"%s/repos","binaryOverrides":{"claude":"%s/bin/claude.exe"}}' "${R//\\//}" "${R//\\//}" "${B//\\//}" > $W/settings.json
scp -q $W/settings.json $WH:$N/run/srv/config/
wrun start "$B\\hyprlayer-server.exe" serve > $EV/server-start.txt || exit 1
wrun start "$B\\hyprlayer-native.exe" "--identifier ai.brightblock.hyprlayer.verify-<ts> --profile-dir $R\\client --attach $R\\srv\\data" > $EV/client-start.txt || exit 1
```
- The stub claude reads its controls from, and logs to, `$B\goal-control`, the folder beside its `bin` (`crates/hyprlayer-e2e/src/goal_stub.rs` lists them). With no controls each turn bumps `counter.txt` in the session's cwd and replies `counter is <n>`.
- Extra env goes in `KEY=VALUE` arguments after the args, and the guard checks it too. A shell command runs as `wrun start 'C:\Windows\System32\cmd.exe' '/c "… > out.txt"'`, still windowless (G10's `live_fixture`).
- The server writes no `.server-socket` on Windows. Its pipe is `\\.\pipe\hyprlayer-<hash>`, named by the `listening on` line in `run\srv\logs\hyprlayer-server.<date>.log`. The hash is the first 12 hex digits of 64-bit FNV-1a over `\\?\` plus the data dir's full path. `--attach` derives it on its own. Check that the same log's `config …` line points inside `run`. `bps1 rf.ps1 -Path <log>` reads the log while the server holds it open.
- `rpc <command> '<json args>'` sends one raw RPC to the run's server: `rpc.ps1` takes the pipe from that log and runs `rpc.cjs` under node. `rpc start '{"ws":"<id>","input":"…"}'` starts a claude session in the `general` stage and launches it.
- Clone a test repo in the session (`wrun start` on `git.exe clone` from a bundle), because git2 refuses a clone SSH made, which Administrators own. Set its push URL to a path that doesn't exist.
- The client's bridge pipe is in `<client data dir>\native-drive-socket`. `drive.ps1` relays one op per stdin line and prints UTF-8. Windows' sshd holds stdin until EOF, so send each batch in one call:
  ```bash
  printf '%s\n' '{"op":"state"}' '{"op":"ids"}' | bps1 drive.ps1 -Data "$R\\client\\data"
  ```
- A browser the app opens starts on a throwaway profile in `run\localappdata` (G5's Helium did). Close it in the session with `wrun close <pid>`, and never touch the user's own browser windows.
- Don't drive the Tauri debug build here. Its bridge binds `0.0.0.0:9223`, which raised a Windows Firewall prompt over the user's screen and left two Block rules (G7).
- `capture` runs PowerShell's `CopyFromScreen` over the window's DWM frame, so it grabs what the screen shows there. A sleeping display returns its last frame to every capture and holds toasts until it wakes. After the idle gate, start `wrun start 'C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe' "-NoProfile -ExecutionPolicy Bypass -File $B\\keepawake.ps1"`. It holds `SetThreadExecutionState(0x80000002)`, sends a zero-distance mouse move every 20 s, and exits after 90 min (`-Minutes`) or once `run` is gone. `run\keepawake.txt` must read `size 40 sent 1`; G5 and G7's 48-byte struct made every `SendInput` fail. Check the taskbar clock in the PNG. Use forward slashes in the `path`.
- `key` is in-app only. `notify` posts under PowerShell's AUMID, labelled "Windows PowerShell", until `HKCR\AppUserModelId\<identifier>` exists: Windows drops a toast whose AUMID nothing registered. A temporary `HKCU\Software\Classes\AppUserModelId\<identifier>` key tests the other branch; the shell keeps the label from an id's first toast, so register before posting. Delete it, its `HKCU\…\Notifications\Settings\<identifier>` key, and the run's toasts afterwards.
- Second-launch focus: minimise the window (`ShowWindow(hwnd, 6)`), launch the same command again, then read `IsIconic` and `GetForegroundWindow` from the interactive session. The first instance logs `a later launch asked this window to come forward`.

**Cleanup and audit.** Every check runs before the `rmdir`, while the scripts are still on the box.
```bash
printf '{"op":"quit"}\n' | bps1 drive.ps1 -Data "$R\\client\\data"
bps1 stop.ps1 -Id <pid> | tee -a $EV/stop.txt   # each pid wrun start printed: the server, keep-awake, a fixture; no REFUSED or LEFT
bps1 procs.ps1 > $EV/processes-after.txt; bps1 mtimes.ps1 > $EV/mtimes-after.txt
bps1 scan.ps1 -Since $(cat $EV/since.txt) -Out "$B\\scan.txt" && bps1 rf.ps1 -Path "$B\\scan.txt" > $EV/scan.txt
bps1 links.ps1 > $EV/links.txt || exit 1   # STOP: a link points outside the run dir; find out why before deleting anything
ssh $WH "schtasks /Delete /TN $N /F & rmdir /s /q $B"
ssh $WH "schtasks /Query /TN $N" || ssh $WH "dir $B" || echo clean   # both must fail
```
- `processes-after.txt` must list the same user pids as before, and no `hlwin` or `hyprlayer` process of yours. It must show no `hl-native-*` pipe, and no `hyprlayer-*` pipe except the user's.
- Diff `mtimes-after.txt` with `mtimes-before.txt` and account for every changed line. A claude or codex the user runs rewrites its own files, which `processes-before.txt` shows.
- `scan.txt` covers `.claude`, `.claude.json`, `.codex`, `.agents`, `.config`, `.local`, `thoughts`, `%APPDATA%\hyprlayer`, `%LOCALAPPDATA%\claude-cli-nodejs`, the top levels of the real `%APPDATA%` and `%LOCALAPPDATA%`, new `%TEMP%` entries, and (`named` lines) anything under AppData to depth 4 named for the run. It resolves the real dirs from the known folders, not the env. Account for every hit: the `%LOCALAPPDATA%\Temp` top-level entry (SSH shells touch it), codex's `models_cache.json` and `logs_2.sqlite` from the user's running codex, and the user's own server fetching its repos are known.
- Also delete the registry keys above and the Docker volumes.

## Gotchas

- On shared, never type `/model <x>` or press Enter in claude's `/model` picker inside a PTY tab. From claude 2.1.330 that Enter is "save": it writes the user's default model to `~/.claude/settings.json` and their claude account. A container's claude is the stub, so this only bites on shared. Use the picker's `s` (this session only) or the status bar's model pill, or start the tab with `--model`.
- On shared, the profile does not isolate OpenCode's own config (the container has no `opencode`). Setting OpenCode's default model in Settings writes the user's global `~/.config/opencode/opencode.json` (`model`), and a run of an older `opencode` binary with the real `HOME` re-pins `~/.config/opencode/package.json`. Copy both into the evidence dir before touching OpenCode settings and restore them before cleanup; pick the model per session in the status bar instead of changing the default where you can.
- A sign-in action opens the user's real default browser, with their real profile, on the provider's authorize page. On Linux, wrapping `window.__TAURI_INTERNALS__.invoke` in the page to catch `plugin:opener` calls did not stop it: clicking `Sign in with ChatGPT` in Settings → OpenCode launched Chromium anyway. To stop at the authorize URL, read it from the RPC instead of clicking: `opencode_begin_sign_in` (`{ provider, methodId }`) returns the attempt's `url`. Then call `opencode_cancel_sign_in`, which closes the attempt's loopback. If a browser does open, cancel the dialog and close only the window the click started. Never complete a sign-in. <!-- src: src/lib/browser.ts:18 -->
- Plain `tauri dev` uses the release identifier, so single-instance forwards to the user's app and the dev build exits 0 with an empty log. Always pass a config; the helper does.
- After a server change, run `container.sh build`: every launch serves that Linux build from a container, not `target/debug/hyprlayer-server`.
- The shell exports the release profile's `HYPRLAYER_APP_*` dirs. A hand-run `hyprlayer-server stop` without overriding all three stops the release server. The helper's cleanup sets them.
- Webview storage persists per Vite origin, so an isolated run on a port an earlier run used opens on that run's last route ("No hyprlayer project is mapped at …"). Click the rail's Home; a reload replays the stale route.
- An occluded dev window stalls `requestAnimationFrame`: terminals never open and screenshots go stale. Check `document.hidden`.
- Bridge clicks send no pointer events, so `onPointerDown` handlers never fire. `:hover`/`:focus` styles don't apply while the window lacks OS focus.
- A git checkout switch (e.g. `gh pr merge --delete-branch`) makes Vite reload every module, and the dev app may exit. Run doctor again.
