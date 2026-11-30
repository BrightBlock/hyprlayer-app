---
name: verify-hyprlayer
description: Launch, health-check and drive the Hyprlayer desktop app (Tauri webview over the MCP bridge, or the GPUI client hyprlayer-native over its drive bridge) to prove a frontend or backend change at the real UI, with screenshots and side-effect evidence. Use whenever a change needs verifying in the running app, not just tests.
---

# Verify Hyprlayer in the running app

The surface is the Tauri desktop app's webview. Only a debug `tauri dev` build is drivable: `tauri-plugin-mcp-bridge` is compiled out of release builds. The server (`hyprlayer-server`) runs as a separate process the app spawns. Other surfaces (the `hyprlayer-server` CLI, remote hosts over ssh) are covered by `crates/hyprlayer-e2e`, not this skill.

The GPUI client is driven differently: see [The GPUI client](#the-gpui-client-hyprlayer-native).

Helper: `.claude/skills/verify-hyprlayer/verify.sh launch isolated|shared|attach <app-data-dir> | doctor <run-dir> | cleanup <run-dir>`. Run it from the repo root. It runs on macOS and Linux.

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

Pick the mode by what the feature needs:

- **isolated** (default): a throwaway Tauri identifier `ai.brightblock.hyprlayer.verify-<ts>`, its own empty SQLite, server and socket, and Vite on the first free port in 1431–1449. It runs beside the release app and anyone's `.dev` instance.
  ```bash
  .claude/skills/verify-hyprlayer/verify.sh launch isolated
  ```
  The script prints the run dir (`$TMPDIR/hl-verify/verify-<ts>`), then blocks until the log says `connected to this machine`, then runs doctor. It takes about 1–2 minutes warm and several minutes cold. Ready means doctor passed. Attach only after that: attaching while setup is still connecting deadlocks the app.
- **shared**: the `.dev` profile (`ai.brightblock.hyprlayer.dev`, Vite 1430), with the user's real projects, sessions and thoughts tree. Use it only for features that need real data, such as a plan under `thoughts/shared/plans`. If 1430 is already listening, the script says so and exits: attach to that instance, never start a competitor or kill it.
- **attach**: an isolated app that is a client of another profile's server, for a second desktop on one session (session-sync.md) or the `review_lifecycle` sandbox (review-workspace.md). It writes `hosts.json` with `localProfile` set to that server's app-data dir, waits for `connected to`, and never spawns a server of its own.
  ```bash
  .claude/skills/verify-hyprlayer/verify.sh launch attach <app-data-dir>
  ```
  The target server must already be serving. On macOS and Linux a server since 0.8.22 records its socket in `<app-data-dir>/.server-socket`, which the app reads. On Windows it records none (see [Windows](#windows-nexus-win)). On Linux an older one must also share the desktop's `XDG_RUNTIME_DIR`, or the app looks for the socket in the wrong place. <!-- src: crates/hyprlayer-server/src/socket.rs:36 -->
  A free 1430 can still leave a `.dev` server running with live agents. The app attaches to it and replaces it only when it's below `MIN_SERVER_VERSION`, so check its version in the `.dev` log first. Cleanup leaves that server running. `Hyprlayer Dev.app` is the `.main` profile, not `.dev`. <!-- src: src-tauri/src/supervisor.rs:134 -->

`launch` creates a non-git seed folder and records it as `SEED` in `<run-dir>/run.env`. Run dirs are canonical (`pwd -P`) because the app stores resolved paths: on macOS a `/var/…` path matches nothing stored under `/private/var/…`. Once the page renders (Drive, step 1), import the seed from `webview_execute_js`:
```js
(async () => { await window.__TAURI__.core.invoke('import_local_folder', { path: '<SEED>', directoryName: null }); location.reload(); })()
```
Then click `a[aria-label^="Home"]`. Don't use `location.replace('/')`: on load the router replays `hyprlayer:last-route`, so `/` lands back on the last route. <!-- src: src/router.tsx:203 -->
Use a non-git folder. A git import runs `thoughts init`, which writes the shared CLI config (see the platform table) that every profile uses.

Teardown is `cleanup` (below).

### Keep the window off the user's screen (Hyprland)

Each build reports its own window class: release `Hyprlayer`, the dev install `Hyprlayer-Dev`, and every debug build, this skill's included, `Hyprlayer-Debug`. <!-- src: src-tauri/src/window_class.rs:4 --> So one named class rule routes the verify window away from the user's workspaces without touching their windows. Hyprland's config here is Lua: `hyprctl keyword` is refused, so rules go through `hyprctl eval`. The agent shell may lack `HYPRLAND_INSTANCE_SIGNATURE` (take it from `ls $XDG_RUNTIME_DIR/hypr/`) and `WAYLAND_DISPLAY`/`DISPLAY` (copy them from a user terminal's `/proc/<pid>/environ`).

1. Snapshot the clients and the focus: `hyprctl clients -j | jq -S '[.[] | {address, pid, class, workspace: .workspace.name}] | sort_by(.address)' > before.json` and `hyprctl activeworkspace -j > aw-before.json`.
2. Add the rule before launch. Name it, so it can be turned off later. Without `render_unfocused` the GPUI client draws one frame on the unviewed workspace and then stops:
   ```bash
   hyprctl eval 'hl.window_rule({ name = "hlverify", match = { class = "^Hyprlayer-Debug$" }, workspace = "name:hlverify silent", no_initial_focus = true, render_unfocused = true })'
   ```
3. Prove the rule matches before you launch: `foot --app-id=Hyprlayer-Debug sleep 30 &`, check that `hyprctl clients -j` shows it on `hlverify` and that the active workspace did not change, then kill it.
4. Launch. Check that `hyprctl clients -j` shows the app's pid with class `Hyprlayer-Debug` on `hlverify`.
5. After `cleanup`, run `hyprctl eval 'hl.window_rule({ name = "hlverify", enabled = false })'`, then diff the snapshot again. Nothing may change.

Don't create a headless output when `hyprctl monitors` lists only `FALLBACK`, as a session with no display does. Hyprland moves FALLBACK's workspaces onto the new output, and Omarchy's `monitor-workspaces.lua` renumbers them into that output's block on `monitor.added`. The user's terminal went from workspace 1 to 52, and removing the output did not bring it back. Omarchy also records every new output in `~/.local/state/omarchy/monitor-workspaces`. A workspace rule has no name and can't be removed, so one that binds a workspace to an output stays for the rest of the session. A window on a workspace no one is viewing can stall `requestAnimationFrame` (see Gotchas), so drive a screenshot-heavy recipe only where the user isn't watching, or ask first.

## Doctor

```bash
.claude/skills/verify-hyprlayer/verify.sh doctor <run-dir>
```
It is read-only. It checks that `tauri dev` is alive, that the app binary is this repo's `target/debug/Hyprlayer`, that Vite owns its port, that the bridge port is owned by that app pid, that the app connected, and that a `target/debug/hyprlayer-server` serves this profile (by its socket on macOS, by the `HYPRLAYER_APP_DATA_DIR` it was given on Linux). An attach run checks the target's server instead, and that the app spawned none. It prints the git build and the bridge port. Run it before the first drive, after anything surprising, and after any failed drive. A non-zero exit means don't drive.

## Drive

1. `driver_session start` with `port` set to the bridge port doctor printed (9223 unless another debug app took it). When two apps share a bundle id, pass the numeric port as `appIdentifier`.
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
It kills only the process tree under the recorded pnpm pid. For isolated and attach runs it stops that profile's own server (servers outlive the app by design; an attach run has none) and removes the identifier's config, data and log dirs. It also deletes the run dir, including the seed. It copies `dev.log` into the evidence dir first, and evidence is never removed. Run it after every failed iteration too. Afterwards nothing should listen on the Vite port (`lsof -nP -iTCP:<port> -sTCP:LISTEN`, or `ss -ltn` on Linux). Never `pkill Hyprlayer` or free port 1430: that kills the user's app.

## The GPUI client (`hyprlayer-native`)

A debug build serves a drive bridge: newline JSON on a Unix socket, or a named pipe on Windows, with the ops in ADR-0013 ("Drive bridge"). A release build serves it only with the `drive-bridge` feature. There is no MCP server and no `verify.sh` mode for it. Windows is [below](#windows-nexus-win).

Never run it bare. Its default profile is `.dev`, and its supervisor replaces a `.dev` server built from another tree. Always pass `--profile-dir`, and `--attach` to a server you started. The binary ignores `HYPRLAYER_APP_*_DIR`, but a server you start by hand reads them, so set all three. Keep the run dir under `$TMPDIR`: a socket path over ~104 bytes fails to bind.

```bash
node scripts/build-server-sidecar.mjs --debug
cargo build -p hyprlayer-desktop -p hyprlayer-server
R=$(mktemp -d "${TMPDIR:-/tmp}/hl-verify-native-XXXX"); mkdir -p $R/home $R/tmp $R/srv/config $R/srv/data $R/srv/logs
# Starts the server and waits until it listens: on Unix it records its socket in .server-socket on bind.
serve() { rm -f $R/srv/data/.server-socket
  env -i HOME=$R/home PATH=/usr/bin:/bin TMPDIR=$R/tmp USER=verify \
  HYPRLAYER_APP_CONFIG_DIR=$R/srv/config HYPRLAYER_APP_DATA_DIR=$R/srv/data HYPRLAYER_APP_LOG_DIR=$R/srv/logs \
  target/debug/hyprlayer-server serve 2> $R/srv/stderr.log & echo $! > $R/server.pid
  for _ in $(seq 1 120); do [ -S "$(cat $R/srv/data/.server-socket 2>/dev/null)" ] && return; sleep 0.5; done; echo "server did not listen"; }
serve
target/debug/hyprlayer-native --identifier ai.brightblock.hyprlayer.verify-native --profile-dir $R/client --attach $R/srv/data 2> $R/client.log &
echo $! > $R/client.pid
drive() { python3 -I - "$R/client/data" "$@" <<'EOF'
import socket, sys
s = socket.socket(socket.AF_UNIX); s.settimeout(30)
s.connect(open(sys.argv[1] + "/native-drive-socket").read().strip())
f = s.makefile("rw")
for op in sys.argv[2:]:
    f.write(op + "\n"); f.flush(); print(f.readline().strip())
EOF
}
until [ -f $R/client/data/native-drive-socket ]; do sleep 0.5; done
drive '{"op":"state"}' '{"op":"ids"}'
```

- Tracked ids: `projects`, `workstreams`, `sessions`, a row as `projects:<path>`, `workstreams:<id>` or `sessions:<id>`, `status`, and on the recovery screen `recovery`, `recovery-title`, `recovery-message`, `recovery-remedy` and `recovery-retry`. A list in `state` is `null` unless it was read on the live connection.
- A session (click `sessions:<id>`): `row:<item id>` per transcript row, `transcript:older`, `plan:<tool use id>`, `preview` and `preview:close`, `permission:<request id>:allow|session|deny`, `auth:<row id>` and `auth:<row id>:retry` (the sign-in card; its row carries `auth: true` in `state.session.rows`), `question:<request id>:option:<n>|other|back|submit|skip`, `queued:<n>:cancel`, and the composer's `composer:box`, `composer:input`, `composer:send`, `composer:stop` (while a turn runs), `composer:mode` (with `composer:mode:<stage>` while its menu is open, before the start only), `composer:goal`, `composer:clear` (started only; `clear-context-confirm` when live), `composer:attach` (with `composer:attach:files|screenshots`), `composer:suggestion:<n>`, `composer:attachment:<n>:remove`, `composer:pull`, `composer:send-anyway` and `composer:dismiss`. A fresh Agent tab has no session: `state.session` is `null` and its tab's `view` in `state.shell.tabs` is `{unstarted: true, composer}`; `type`, `paste` and `key` reach its composer, and Enter starts the session in the picked mode. `state.session.rows` is what the transcript painted (`painted` says whether the last frame drew the newest), `composer` its text, menu, notice and question. `{"op":"type","text":…}` then `{"op":"key","keystroke":"enter"}` sends; `cmd-enter`/`ctrl-enter` steers and `escape` interrupts. `paste` pastes the clipboard into the composer and `clipboard {image}` stages one, overwriting the user's clipboard, so save it first.
- A click hits the last frame's hitboxes: after `type`, send with `key enter`, or let a frame draw before clicking `composer:send`, which the last frame drew disabled. A covered macOS window draws no frames, so a click there lands on stale hitboxes while keys still reach the focused input.
- Server restart: `kill -9 $(cat $R/server.pid)`. `state` shows `lost` and `painted` lists `recovery`. Run `serve` again. The client retries 1, 2, 5 and 15 s after the drop, then every 30 s, so `state` turns `connected` within 30 s, with `connects` risen and the lists back. `drive '{"op":"click","id":"recovery-retry"}'` retries at once. The server also stops on its own when its last client leaves and no `claude` is installed, so restart it after quitting the client.
- `drive '{"op":"quit"}'` quits cleanly: it saves `$R/client/config/native-window.json` and ends any ssh relay. Then stop the server by its pid, and remove the bridge's socket dir, which lives outside `$R`, before `$R` itself: `S=$(cat $R/client/data/native-drive-socket) && rm -rf "${S%/drive.sock}"; rm -rf "$R"`.
- Without `--attach` the client starts its own server on `$R/client/data`, as a release launch does. Stop that one with `hyprlayer-server stop` under `HYPRLAYER_APP_CONFIG_DIR=$R/client/config`, `HYPRLAYER_APP_DATA_DIR=$R/client/data` and `HYPRLAYER_APP_LOG_DIR=$R/client/logs`.
- A second launch with the same `--profile-dir` exits and brings the first window forward.
- `state` answers `visible`, the window's `bounds` and `renders`, a count of drawn frames that stands still while the window is idle. When `visible` is `false` (the window is covered, minimised, hidden or on another Space), the window draws no frames on its own; `ids`, `find`, `click` and `state` draw one in place first, so `painted` is current. On macOS, launch the same command again to bring the window forward. An agent session behind a full-screen app may never get a visible window, so check `visible` before asserting `painted`. On Wayland `visible` stays `true` while the output is off (DPMS or a lock screen), so check `hyprctl monitors -j` too; `capture` there grabs whatever covers the window's rectangle, the lock screen included.
- macOS `capture` answers the window number it gave `screencapture -l`.
- Before a capture run:
  - nexus: `pgrep hyprlock` and `loginctl`'s `LockedHint` miss Omarchy's own locker. Open a test capture first and check it isn't the lock screen.
  - nexus, Lua config: `hyprctl dispatch 'hl.dsp.dpms({ action = "on" })'` turns outputs on; `dpms on` and `hl.dsp.dpms("on")` don't.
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
  $A/MacOS/hyprlayer-native --identifier ai.brightblock.hyprlayer.verify-native --profile-dir $R/client --attach $R/srv/data &
  ```
- Linux (Hyprland): a throwaway identifier's window class is `Hyprlayer-Debug`, so the `hlverify` rule above routes it. `.dev` is `Hyprlayer-Dev` and the release is `Hyprlayer`. `capture` runs `grim -g` on the geometry `hyprctl clients -j` gives for the app's pid. A copy check needs `{"op":"key","keystroke":"ctrl-c","mode":"compositor","focus":true}`, because an in-app key has no input serial. `focus` moves keyboard focus, and may switch the visible workspace, to the app's window; the G1 probe focused first. Only a single modifier is proven. Both need `HYPRLAND_INSTANCE_SIGNATURE` and `WAYLAND_DISPLAY` in the app's environment.
- Omarchy: `state.theme` reports the installed `mode`, the Omarchy theme name (`null` when following the OS), `surface` and gpui-component's `titleBar`, which match while the chrome follows. Never touch the user's own theme. On Linux, launch the client with `XDG_STATE_HOME` pointing at a throwaway dir, which `dirs::state_dir` honours when absolute. On macOS that var is ignored, so give the client `HOME=$R/chome` and use `$R/chome/Library/Application Support/omarchy` in place of `$X/omarchy`. `theme.name` must exist before launch, or nothing is watched:
  ```bash
  X=$R/xdg-state; T=~/.local/share/omarchy/themes; ls $T/tokyo-night/colors.toml $T/catppuccin-latte/colors.toml
  mkdir -p $X/omarchy/current
  echo tokyo-night > $X/omarchy/current/theme.name; ln -sfn $T/tokyo-night $X/omarchy/current/theme
  XDG_STATE_HOME=$X target/debug/hyprlayer-native --identifier ai.brightblock.hyprlayer.verify-omarchy --profile-dir $R/client --attach $R/srv/data 2> $R/client.log &
  until [ -f $R/client/data/native-drive-socket ]; do sleep 0.5; done
  drive '{"op":"state"}'    # theme.omarchy "tokyo-night", mode "dark"
  ln -sfn $T/catppuccin-latte $X/omarchy/current/theme; echo catppuccin-latte > $X/omarchy/current/theme.name
  until drive '{"op":"state"}' | grep -q '"omarchy":"catppuccin-latte"'; do sleep 0.5; done   # within 2 s; mode "light", surface == titleBar
  rm $X/omarchy/current/theme.name
  until drive '{"op":"state"}' | grep -q '"omarchy":null'; do sleep 0.5; done   # back to the OS appearance
  ```
  If `ls` finds no `colors.toml`, set `T=$PWD/crates/hyprlayer-core/tests/fixtures/omarchy`. Capture before and after for the PNGs.
- Terminal tabs: `drive '{"op":"terminal-spawn","command":"bash"}'` answers a `terminal` id that needs no workstream; `{"op":"terminal-open","kind":"attach","terminal":"<id>"}` opens it as a tab on the shown workstream's page (`shell`, `agent` and `script` too; pass `workstream` to name another, and the page opens). Every tab needs a workstream, so a project-less throwaway profile can't open one: serve a kept E2E sandbox instead (`HYPRLAYER_E2E_KEEP=1` on `gpui_terminal`, then G5's `mac-seam-15e3cd51/serve.sh` in the plan's assets). Type through `key` to test the key path, or `terminal-type` for raw bytes. Each terminal tab's `view` in `state.shell.tabs.panes[].tabs[]` has `painted` (what the grid drew) beside `screen` (its `FrameScreen`); a live program like `top` changes between the two. Its `cell` is the grid's pixel cell, so a click lands at `terminal-grid`'s origin plus `cell` × (col + 0.5, row + 0.5). Mouse goes to a program that tracks it unless `shift` is set on `drag` and `scroll`. A shell with bracketed paste (zsh, bash 5.3) holds a pasted line until Enter.
- macOS draws no frames for a covered window, so the bridge's reads draw one in place without raising or moving it. That updates `painted`, not the screen: bring the window forward before a `capture`. Never send `resize` to force a frame: a run that flipped the width 1280↔1281 before each read made the window visibly jiggle on the user's screen. `capture` needs Screen Recording; without it, state dumps are the evidence.
- Never run `claude` in a tab against the real home. On Unix give the server a throwaway `HOME`. On Windows set `CLAUDE_CONFIG_DIR` and `USERPROFILE` in the tab's own shell, not inside a nested `pwsh -Command`, where the outer shell expands the variables first: a G5 run started claude on the real profile that way, and its account sync rewrote credentials and synced skills.
- The repeatable version of these checks is `cargo test -p hyprlayer-e2e --features gpui --test gpui_skeleton`. The terminal's is `--test gpui_terminal`, and an idle window's (no frames, fixed bounds, a covered window's read in place) is `--test gpui_idle`.

### Windows (`nexus-win`)

The scripts are in `windows/`, from the G5, G7, G10 and G11 runs. After any edit, run `windows-check.sh` on the Mac: it builds `hlwin.cs` as C# 5 against .NET Framework 4.8 (the box's `csc`), checks every `.ps1` against Windows PowerShell 5.1 syntax and ASCII, and exercises `wrun.sh`'s helpers. These are rules, not tips. A run that can't keep one stops.

1. **Never start claude, codex or a server on the user's real profile.** Every process you start in the session gets `HOME`, `USERPROFILE`, `APPDATA`, `LOCALAPPDATA`, `TEMP`, `TMP`, `CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `XDG_{CONFIG,DATA,STATE,CACHE}_HOME` and the three `HYPRLAYER_APP_*_DIR` inside the run dir. `hlwin.exe start` sets them, prints each as an `env` line, and refuses a start whose env leaves the run dir or names a dir that doesn't exist. `build-helper.ps1` makes those dirs, and `run\home\AppData\{Roaming,Local}`: the CLI config resolves through `USERPROFILE`'s `AppData\Roaming`, and without it the server reads `.\hyprlayer\config.json` from its cwd. `e2e.ps1` moves the home and temp variables, and the harness sandboxes the servers it starts. Each var is there because a run leaked without it: claude's MCP log cache went to the real `%LOCALAPPDATA%\claude-cli-nodejs` (G7), and the server's codex version probe wrote `~\.codex\tmp\arg0-windows` (G7k).
2. **Never open a console window in the user's session.** Start in-session processes only through `hlwin.exe`, a winexe that starts children with `CreateNoWindow`. A task whose action is `powershell` or `cmd` flashes Windows Terminal, even with `-WindowStyle Hidden`; one flashed over a game. The client's own window is the only window a run opens.
3. **Over SSH, run a binary directly or `powershell -NoProfile -ExecutionPolicy Bypass -File`; never `-Command`.** A nested `pwsh -Command` expanded the paths in the outer shell and started claude on the real profile. `wrun.sh`'s `ps1` and `bps1` wrap `-File`. Read and append files with `rf.ps1` and `af.ps1`. Every check runs before cleanup deletes the scripts; G11b and G11d each slipped to `-Command` for a pipe listing after that.
4. **Run only while the user is idle, measured in their session.** `idle_ok` takes six `GetLastInputInfo` samples through the task and stops unless there are exactly six, each at least 2 min, with explorer in the foreground. An SSH-side check reads uptime, not input, and passed while the user was playing. Gate before anything starts, and before keep-awake, whose mouse moves reset input idle.
5. **Leave the user's processes alone** (codex, node, their `hyprlayer-server` and claude). Stop only the pids `wrun start` printed, with `stop.ps1`: it refuses a pid whose exe or command line isn't under `$B`, and stops that pid's descendants, skipping any child older than its parent. A bare `taskkill /PID` left the server's claude and its MCP server running. Snapshot `procs.ps1` before and after.
6. **Never touch the user's credential files: claude's `.credentials.json`, codex's `.codex\auth.json` and OpenCode's `opencode\auth.json`.** Don't read, copy, hash or check the expiry of any of them. `mtimes.ps1` lists the two `auth.json` files by timestamp and size from file metadata, never opening them. A claude turn on nexus-win uses the E2E stub claude. A run that truly needs a real login stops and asks the Lead, who asks the user.

**Set up**, from the repo root on the Mac. `N` names the task and `%USERPROFILE%\<N>`, `W` is a local scratch dir and `EV` the evidence dir:
```bash
N=hl-verify W=<scratch> EV=<evidence>; source .claude/skills/verify-hyprlayer/windows/wrun.sh   # sets B and R from the box's USERPROFILE
ssh nexus-win "mkdir $N"; scp -q .claude/skills/verify-hyprlayer/windows/* nexus-win:$N/
ps1 .claude/skills/verify-hyprlayer/windows/build-helper.ps1 -Name $N   # csc rc=0, then the /IT task
idle_ok > $EV/idle-check.txt || exit 1   # the user is active: stop
bps1 procs.ps1 > $EV/processes-before.txt; bps1 mtimes.ps1 > $EV/mtimes-before.txt; date -u +%FT%TZ > $EV/since.txt
```

**E2E tier.** Built on the box from a bundle of the branch. `e2e.ps1` filters PATH, because zig aborts on dirs SSH can't read (WinGet's links, Codex's `bin`). It redirects every home and temp variable into `%USERPROFILE%\<N>` and runs the cross-platform scenarios: `-Tests` with `--features gpui`, `-CoreTests` without it. The checkout converts goldens to CRLF, so it compares each report with line endings normalised. It audits the user's dirs before and after.
```bash
git bundle create $W/src.bundle <branch> && scp -q $W/src.bundle nexus-win:$N/
ps1 .claude/skills/verify-hyprlayer/windows/e2e.ps1 -Branch <branch> | tee $EV/e2e.log   # "<t> matches golden", no "AUDIT CHANGED"
```

**Live check.** A debug cross-build compiles its shaders at run time from the build machine's path, so a live check runs a release exe with the bridge, cross-built in the windows builder image into `target/win-live/`. Use fresh named volumes and remove them afterwards:
```bash
mkdir -p target/win-live
docker run --rm --platform linux/arm64 -v "$PWD":/src:ro -v "$PWD/target/win-live":/out \
  -v hl-verify-target:/target -v hl-verify-cargo:/usr/local/cargo/registry \
  --entrypoint bash hyprlayer-builder/windows -c 'cd /src && export CARGO_TARGET_DIR=/target \
  && eval "$(cargo xwin env --target x86_64-pc-windows-msvc)" && cargo build --locked --release --target x86_64-pc-windows-msvc \
  -p hyprlayer-desktop --features hyprlayer-desktop/drive-bridge -p hyprlayer-server -p hyprlayer-e2e --bin hyprlayer-native --bin hyprlayer-server --bin goal_claude \
  && cp /target/x86_64-pc-windows-msvc/release/{hyprlayer-native,hyprlayer-server,goal_claude}.exe /out/'
```
Then start the server and the client in the session. Each `wrun start` writes its `env` lines and a `pid` line to keep for cleanup:
```bash
scp -q target/win-live/hyprlayer-*.exe nexus-win:$N/
ssh nexus-win "mkdir $N\\bin" && scp -q target/win-live/goal_claude.exe nexus-win:$N/bin/claude.exe
printf '{"worktreeRoot":"%s/wt","reposRoot":"%s/repos","binaryOverrides":{"claude":"%s/bin/claude.exe"}}' "${R//\\//}" "${R//\\//}" "${B//\\//}" > $W/settings.json
scp -q $W/settings.json nexus-win:$N/run/srv/config/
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
ssh nexus-win "schtasks /Delete /TN $N /F & rmdir /s /q $B"
ssh nexus-win "schtasks /Query /TN $N" || ssh nexus-win "dir $B" || echo clean   # both must fail
```
- `processes-after.txt` must list the same user pids as before, and no `hlwin` or `hyprlayer` process of yours. It must show no `hl-native-*` pipe, and no `hyprlayer-*` pipe except the user's.
- Diff `mtimes-after.txt` with `mtimes-before.txt` and account for every changed line. A claude or codex the user runs rewrites its own files, which `processes-before.txt` shows.
- `scan.txt` covers `.claude`, `.claude.json`, `.codex`, `.agents`, `.config`, `.local`, `thoughts`, `%APPDATA%\hyprlayer`, `%LOCALAPPDATA%\claude-cli-nodejs`, the top levels of the real `%APPDATA%` and `%LOCALAPPDATA%`, new `%TEMP%` entries, and (`named` lines) anything under AppData to depth 4 named for the run. It resolves the real dirs from the known folders, not the env. Account for every hit: the `%LOCALAPPDATA%\Temp` top-level entry (SSH shells touch it), codex's `models_cache.json` and `logs_2.sqlite` from the user's running codex, and the user's own server fetching its repos are known.
- Also delete the registry keys above and the Docker volumes.

## Gotchas

- Never type `/model <x>` or press Enter in claude's `/model` picker inside a PTY tab. From claude 2.1.330 that Enter is "save": it writes the user's default model to `~/.claude/settings.json` and their claude account, which no isolated profile covers. Use the picker's `s` (this session only) or the status bar's model pill, or start the tab with `--model`.
- An isolated profile does not isolate OpenCode's own config. Setting OpenCode's default model in Settings writes the user's global `~/.config/opencode/opencode.json` (`model`), and a run of an older `opencode` binary with the real `HOME` re-pins `~/.config/opencode/package.json`. Copy both into the evidence dir before touching OpenCode settings and restore them before cleanup; pick the model per session in the status bar instead of changing the default where you can.
- A sign-in action opens the user's real default browser, with their real profile, on the provider's authorize page. On Linux, wrapping `window.__TAURI_INTERNALS__.invoke` in the page to catch `plugin:opener` calls did not stop it: clicking `Sign in with ChatGPT` in Settings → OpenCode launched Chromium anyway. To stop at the authorize URL, read it from the RPC instead of clicking: `opencode_begin_sign_in` (`{ provider, methodId }`) returns the attempt's `url`. Then call `opencode_cancel_sign_in`, which closes the attempt's loopback. If a browser does open, cancel the dialog and close only the window the click started. Never complete a sign-in. <!-- src: src/lib/browser.ts:18 -->
- Plain `tauri dev` uses the release identifier, so single-instance forwards to the user's app and the dev build exits 0 with an empty log. Always pass a config; the helper does.
- `tauri dev` doesn't rebuild the externalBin sidecar. After a server change, run `node scripts/build-server-sidecar.mjs --debug` first, or the stale sidecar overwrites `target/debug/hyprlayer-server` (symptom: `unsupported_command`).
- The shell exports the release profile's `HYPRLAYER_APP_*` dirs. A hand-run `hyprlayer-server stop` without overriding all three stops the release server. The helper's cleanup sets them.
- Webview storage persists per Vite origin, so an isolated run on a port an earlier run used opens on that run's last route ("No hyprlayer project is mapped at …"). Click the rail's Home; a reload replays the stale route.
- An occluded dev window stalls `requestAnimationFrame`: terminals never open and screenshots go stale. Check `document.hidden`.
- Bridge clicks send no pointer events, so `onPointerDown` handlers never fire. `:hover`/`:focus` styles don't apply while the window lacks OS focus.
- A git checkout switch (e.g. `gh pr merge --delete-branch`) makes Vite reload every module, and the dev app may exit. Run doctor again.
