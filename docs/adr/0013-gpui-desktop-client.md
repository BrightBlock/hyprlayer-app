# ADR 0013: The desktop client is GPUI

**Status:** proposed · 2026-11-28 (G4 of `thoughts/shared/plans/2026-11-27-gpui-desktop-client.md`; accepted at G14)

## Decision

The desktop becomes one native Rust binary on GPUI. It links `hyprlayer-client` and talks to
`hyprlayer-server` over the same socket or SSH relay as the Tauri app. The runtime stays in
the server (ADR-0009). Until the cutover the binary is `hyprlayer-native`, a dev build only.

### Library and pins

- `gpui-component =0.13.0` is the component library. It is built against exactly
  `gpui-pre =0.3.16`, and a window also needs `gpui-pre-platform =0.3.16`. The three are pinned
  together with `=`, in `hyprlayer-ui` and `hyprlayer-desktop`, and move together in one PR.
  `hyprlayer-ui` also names `gpui-base` at gpui-component's own version (`=0.13.0`), for the rich
  text view under gpui-component's; it moves with gpui-component.
  The E2E crate's `gpui` feature pins `gpui-pre-platform` and, on macOS, `gpui-pre-apple` to the
  same version: `gpui_fonts` measures with the real text system, and the Mac platform only builds
  on the main thread.
- `cargo tree -d | grep -i gpui` shows one `gpui-pre`. A second `gpui` in the tree is the
  September spike's failure and blocks the PR that adds it.
- Zed's GPL crates (`editor`, `terminal_view`, `markdown`, `ui`) are reference reading only.
- The fallbacks, if a pin ever fails to build, are upstream Zed GPUI, `gpui-unofficial` and
  `gpui-ce`, in that order.

### Crate layering

```text
hyprlayer-client   connection, supervisor, hosts, ssh, identity, geometry (no UI)
       ▼
hyprlayer-ui       theme tokens, type scale, row tiers, Dialog, Popover, icons, the tracker,
                   the terminal grid and its ghostty-vt input encoders
       ▼
hyprlayer-desktop  connection entity, Query<K, T>, views, shell, drive bridge, hyprlayer-native
```

Cargo enforces the direction: `hyprlayer-ui` cannot name `hyprlayer-desktop`. The server
crates (`hyprlayer-{models,core,server,proto}`) gain no GPUI dependency. ADR-0006's semantic
rules (row tiers, hover, `Dialog` sizes, type tokens, icon keys) become `hyprlayer-ui` types.
Its CSS-only rules do not apply.

Server state goes through one generic `Query<K, T>` entity per read. `events::topics_for` maps
each `RuntimeEvent` to the topics it invalidates. A reconnect and an `EventsMissed` re-read
every query. A query's value counts as current only if it was read on the live connection, so a
lost link never presents stale rows.

### Paths and profiles

- The client resolves the same per-identifier dirs Tauri does (`hyprlayer_client::paths`). The
  default identifier is the Tauri dev app's, `ai.brightblock.hyprlayer.dev`, so both dev
  clients share one profile, one server and one `hosts.json`. A `packaged` build defaults to the
  release identifier (see "Packaged builds and updates"). Any other build takes
  `HYPRLAYER_DESKTOP_IDENTIFIER` at compile time as its default instead, which the dev install
  (`dev-install-*.sh --gpui`) sets to the Tauri dev install's `ai.brightblock.hyprlayer.main`.
- `--identifier`, `--profile-dir <dir>` (config, data and logs under `<dir>`) and
  `--attach <server-data-dir>` choose the profile. `--attach` connects to a running server and
  never spawns or replaces one.
- The client ignores `HYPRLAYER_APP_{CONFIG,DATA,LOG}_DIR`. A shell may export the release
  profile's dirs, and the supervisor evicts a mismatched server on its own profile
  (`replaces_own_build`).
- Its own files never collide with the Tauri app's: `hyprlayer-native.log` (5 MB, five kept),
  `native-window.json`, `native-instance.lock` and the `native.sock` single-instance socket,
  which sits beside `drive.sock`. On Windows both are named pipes,
  `hl-native-<profile hash>-native` and `-drive`, apart from the server's `hyprlayer-<hash>`.
- The window class is `Hyprlayer` for the release identifier, `Hyprlayer-Dev` for `.dev`,
  `Hyprlayer-Debug-<suffix>` for `ai.brightblock.hyprlayer.<suffix>`, and `Hyprlayer-Debug` for
  any other identifier. A verify run's Hyprland rule matches its own window, never the user's or
  another run's.

### Coexistence

Both clients may run at once on one profile (the server already serves several desktops).
Both read the one `MIN_SERVER_VERSION`, so neither evicts the other's server for being too old.
`hosts.json` writes merge. Client-local state starts from defaults in the GPUI client and never
touches the webview's storage. New user-facing features land only in the GPUI client once G7
merges.

### Packaged builds and updates

*(Amended 2026-12-03 — `thoughts/shared/plans/2026-12-03-gpui-release-rc-channel.md`.)* The GPUI
client succeeds the Tauri app under its names: one identity, `ai.brightblock.hyprlayer` (dirs,
server, hosts, AUMID, macOS bundle id), the window class `Hyprlayer`, and Tauri's update path.
The cargo feature `packaged` marks a release build. It sets:

- the default identifier `ai.brightblock.hyprlayer`; a plain `cargo run --release` stays on `.dev`;
- the updater (`hyprlayer_client::update`, ADR-0008's third exception), which reads the
  `install-source` file packaging writes beside the real binary. On macOS the source is inferred
  from the `.app/Contents/MacOS` path. No source means a dev build, which never checks;
- the idle server auto-update (`features/hosts/update.rs`).

The release channel is per device, in `native-release-channel.json` beside `hosts.json`: stable
reads `https://www.hyprlayer.dev/updates/latest.json`, and the release-candidate channel reads
`rc.json` as well and offers the greater, so leaving it never downgrades. An AUR install's
package is its channel. macOS swaps the bundle (`<name>.app.old`, tidied or restored at launch),
Windows runs the installer with Tauri's `/P /R /UPDATE`, and Linux shows the package manager's
command. `HYPRLAYER_UPDATE_BASE` applies in every build, so a shipped build's upgrade path can be
tested against staging; downloads are still checked against the built-in key.
`HYPRLAYER_UPDATE_{PUBKEY,SOURCE}` apply only in a debug or `drive-bridge` build.
The crate keeps its own version line through release candidates (`0.10.0-rc.1`); What's New
reads the shared `changelog.json`, whose RC entries carry their `-rc.N`.

### Drive bridge

Debug builds serve newline JSON. On Unix it is `hl-native-<profile hash>/drive.sock` under
`$TMPDIR` (macOS) or `$XDG_RUNTIME_DIR/hyprlayer` (Linux), short enough for `sun_path`. It is
not the server's `socket::runtime_dir`, because a server starting on the same profile deletes
every socket there. On Windows it is the named pipe `\\.\pipe\hl-native-<profile hash>-drive`.
The path is logged and written to `<data dir>/native-drive-socket`. Every answer is one line
with `"ok"`.

A release build serves it only with the `drive-bridge` feature, which no shipped build turns on.
It is for Windows live checks: a debug build for Windows built off Windows carries empty
placeholder shaders, so the portable exe is a release one, built on the Windows test host with
`cargo build --release -p hyprlayer-desktop --features drive-bridge`.

| Op | Does |
|---|---|
| `ids` | every tracked element painted in the last frame, with window bounds; this and `find`, `click`, `right_click`, `hover`, `drop` and `state` first draw one frame in place, since the window may draw none on its own |
| `find {id}` | one element's bounds |
| `click {id}` | mouse move, down and up at its centre, dispatched in-app |
| `right_click {id}` | the same with the right button, which opens a `context_menu`; its items built with `track::menu_item` are then found and clicked by id |
| `hover {id}` | a mouse move to its centre, for hover-only surfaces |
| `key {keystroke}` | an in-app keystroke (`cmd-q`, `ctrl-c`) |
| `key {keystroke, mode: "compositor", focus?}` | the key through Hyprland's `hl.dsp.send_shortcut`, focusing the window first if asked |
| `type {text, target?}` | text typed into the open session's composer, which it focuses; with `target: "editor"`, into the focused pane's doc or file tab at its cursor |
| `paste` | pastes from the drive bridge's in-app clipboard into the composer |
| `drop {id, paths}` | the OS file-drop events (enter, over, drop) for `paths` at the element's centre, as a Finder or Explorer drop |
| `clipboard {image?, text?}` | stages an image file or text in the bridge and answers what it holds |
| `state` | `Desktop::dump` (connection state, lists, fetch counts, the open session with its painted `rows`, `window` and `composer`, painted ids, `renders`, the installed `theme`, the recorded `effects`), the window's `bounds` and whether it is `visible` |
| `capture {path}` | `screencapture -l <window>` on macOS, `grim -g` under Hyprland, PowerShell's `CopyFromScreen` over the window's DWM frame on Windows (what the screen shows there) |
| `capture {path, render: true}` | the last frame's scene drawn offscreen at device scale, with no native chrome; works with the screen locked; needs `--features render-capture` |
| `notify {title, body}` | one notification through the client's notifier |
| `terminal-spawn {command}` | a PTY running `command`, with no workstream; answers its `terminal` id |
| `terminal-open {kind, workstream?, terminal?, engine?}` | a `terminal` tab on the shown or given workstream's page: `shell`, `agent`, `script`, or `attach` to an id |
| `terminal-type {text}` | bytes to the active tab's PTY, bypassing the key path |
| `project-settings {path}` | `ProjectSettingsDialog` for a project path, as a project row's menu opens it |
| `drag {from, to, shift?}` and `scroll {from, lines, shift?}` | pointer events in window coordinates |
| `resize {width, height}` | the window's size, clamped to the app's minimum (`MIN_W`×`MIN_H`, 1180×620), for a check of resizing itself; never to force a frame, since the user sees the window jump |
| `pick {path}` | the path the next prompt import or export file picker answers with, so a check gets past the native dialog |
| `fonts` | each type token's family, weight, size, `H` advance in font units, and whether the running text system fell back |
| `specimen {on?}` | shows every type token in place of the page, for a parity capture beside Tauri; answers the rows |
| `fail {effect, on?}` | the recorder answers that effect (`copy`, `openPath`, `reveal`, `notify`…) as failed until turned off |
| `tasks {on?}` | the focused session's tasks panel in a stand-in right aside, until the shell has one |
| `quit` | quits after answering, whatever confirm-quit says |

A terminal tab's `view` in `state.shell.tabs.panes[].tabs[]` puts the grid's painted text
(`painted`, recorded at the paint call) beside the `FrameScreen` it painted from (`screen`), with
`size`, `fit`, `cell` (its pixel size), `fontSize`, `owner`, `selection`, `viewportTop`, `history`,
`frames` and `resumes`. The terminal's own tracked ids are `terminal-grid` and `terminal-take-size`;
its tab is the shell's `tab:<pane>:<id>`.

Outside effects (clipboard, open a path or URL, reveal, sound, notification, quit) go through
`effects::run`. A drive build launched with `HYPRLAYER_EFFECTS=record`, and every E2E shell,
records them in `state.effects` instead of performing them, so a live check never writes the
user's clipboard or opens their browser; `effects` is `null` when they are performed.
`effects::fail_opens` makes the recorder answer each open as failed, for a scenario's failure
path. The Open in menu's apps come from `Config::editors`: `main` detects them, every E2E shell
starts with none, and a drive build takes `HYPRLAYER_EDITORS=<json file>` in place of detection.

Tracked ids are cleared at the top of each root render and recorded in prepaint, clipped to the
content mask, so `ids` lists what the last frame painted. On Wayland a synthetic in-app key has
no input serial and cannot set the clipboard, so copy checks use the compositor mode.

### Hosts

The client reaches its server as the Tauri app does: `hyprlayer-client`'s supervisor,
provisioning and ssh, with `hosts.json` as the switch. The launch connect never asks; a launch
that needed a sign-in gets one asking attempt, and a drop's retries may ask. A cancelled sign-in
or a protocol mismatch halts the retries until the user acts. ssh's questions are answered in the
window, through this binary as `SSH_ASKPASS` (`main` answers before GPUI starts). A host switch
relaunches with the same `--identifier` and `--profile-dir`, never `--attach`; the new process
waits up to 10 s for this one's instance lock (`HYPRLAYER_NATIVE_RELAUNCH`). The idle server
auto-update runs only in a `packaged` build or with `HYPRLAYER_AUTO_UPDATE_SERVER` set, and never
for another profile's server: a debug build reads every rebuild as outdated, and a drive-bridge
exe would restart whatever server it was pointed at.

### Quitting

`cx.quit()` runs quit observers but no destructors, so `kill_on_drop` never fires. The quit
observer saves the window bounds and calls `supervisor::stop_relays()`, which ends each ssh
relay by pid. The local server is left running as the detached orphan ADR-0009 makes it, shared
with every other client of the profile. Closing the window quits.

### Notifications

One blocking `notify::send`: `UNUserNotificationCenter` on macOS, `notify-rust` elsewhere. On
macOS the client first checks for a bundle identifier, because the center raises in an
unbundled binary. Its delegate presents banners while the app is frontmost, which the system
otherwise silences.

On Windows the toast's AUMID is the identifier when `HKCR\AppUserModelId\<identifier>` exists,
and PowerShell's (`notify-rust`'s default) otherwise. Windows shows nothing at all for an AUMID
nothing registered, while PowerShell's toast shows, labelled "Windows PowerShell". Registering
is the installer's: it writes `HKCU\Software\Classes\AppUserModelId\<identifier>`
(`DisplayName`, `IconUri`), which this check reads, and puts the same AUMID on the Start-menu
shortcut so a click reaches the app. A shortcut alone, as Tauri's installer makes, isn't seen. The
shell keeps the label an AUMID's first toast showed, so the key must exist before that toast.

### The release gate

`scripts/release.sh` runs nextest with `--exclude hyprlayer-ui --exclude hyprlayer-desktop`,
so a broken GPUI crate cannot fail a server release. The GPUI E2E tier is
`cargo test -p hyprlayer-e2e --features gpui --test gpui_skeleton --test gpui_session`. The `gpui` feature makes
`hyprlayer-desktop` an optional dependency of the E2E crate, so no default build pulls GPUI in.
`scripts/check-server-compat.mjs` reads both GPUI crates, so their RPC calls meet
`MIN_SERVER_VERSION`.

### Windows build

Windows releases compile on Windows. `gpui-pre-d3d11` compiles its HLSL with `fxc.exe`, which
only runs on Windows. Off Windows, a release build for Windows panics unless `GPUI_SHADERS_DIR`
names a dir of prebuilt `.cso` files, and a debug build gets empty placeholders that cannot
create a renderer. So `scripts/builders/run.sh windows … --desktop` sends the release's source
tarball to the Windows test host over ssh (`scripts/builders/windows/compile-native.sh`), compiles
`hyprlayer-native` and `hyprlayer-server` there in release, and brings the exes back. jsign and
`makensis` then sign and pack them in the windows builder container, which alone holds the signing
credentials. The compile clears `GPUI_SHADERS_DIR` and fails unless every shader object is a DXBC
container, so fxc output is the only thing that ships. Nothing is vendored or committed for the
shaders, and a `gpui-pre` bump needs no shader step. If the host is down, the release stops. It
never falls back to cargo-xwin.

The container cross-build stays for what needs no renderer: `win-clippy`, `cargo check` of the
library crates, and the retiring Tauri app. The host needs Visual Studio's C++ tools and Windows
SDK, rustup (it installs `rust-toolchain.toml`'s pin) and mise.toml's Zig (docs/RELEASING.md,
"Build containers").

## Rationale

The plan's motivation is WebKitGTK performance on Linux. GPUI with `gpui-component` gives
native widgets on all three platforms, and the pinned pair from crates.io compiled as one
`gpui` in G1 where the September spike's mix failed. Keeping the client a thin layer over
`hyprlayer-client` means the compiler checks the RPC contract against the server crate it links.

## Consequences

- Adding the GPUI crates grew `Cargo.lock` and patch-bumped crates the server shares. Review
  such bumps in the PR that causes them.
- `@fontsource` ships only woff and woff2, which neither Core Text nor fontdb loads, and cosmic
  loads a variable face at its default weight only. `scripts/gpui-fonts.py` builds static TTFs
  from the same upstream files into `hyprlayer-ui/assets/fonts`, and `fonts::register` embeds them
  on every OS under `Hyprlayer …` family names, so an installed face of the same name can't win.
- Settings → Appearance's Interface and Code fonts pick among the embedded families (Tauri's
  seven, Geist, IBM Plex Sans, Geist Mono and Fira Code included). The pick is process-wide
  (`fonts::pick`), as text size is, and every type token, code face and the terminal follow it.
- GPUI has no letter spacing, so each tracked token has its own face with the tracking in its
  advances. GPUI rounds line boxes where WebKit truncates them, so `typed()` sets the truncated
  pixel height outside Windows. `gpui_fonts` checks every token's face.
- A window AppKit reports occluded (covered, minimised, hidden or on another Space) stops its
  display link and draws nothing on its own, and on Hyprland a locked session holds the window's
  frames while `visible` stays true. So every read (`ids`, `find`, `click`, `state`) draws one
  frame in place first, and `painted` is current; the screen shows it only once the window does.
- Settings > Appearance offers the webview's eight theme modes. Until the user picks one, a
  parsed Omarchy palette moves `system` to `omarchy` and an uninstall moves it back
  (`refreshOmarchyTheme`); after a pick it stays. A palette that fails to parse keeps the last
  one. The client polls `theme.name` and `theme/colors.toml` every 2 s on the io thread, as the
  Tauri shell does, and re-sends the terminal theme and `COLORFGBG` on a change. Only Linux
  honours `XDG_STATE_HOME`; macOS and Windows read `omarchy/current` under the config dir.
- The theme, zoom, text size, fonts and terminal font size are machine-wide: `appearance` sits
  beside `hosts` in `native-client-state.json`, as the webview keeps them out of its per-host
  keys. So does the Browser card's `browser` (`hyprlayer:browser`).
- Zoom is `Window::set_rem_size` at 16px × 1.2^level, levels 0–8. GPUI's `px` doesn't follow the
  rem, so the crates size with `hyprlayer_ui::scale::zpx`, a rem length. After merging a branch
  that adds `px(..)` lengths, run `node scripts/zoomable-px.mjs`; a site that needs real
  `Pixels` stays `gpui::px`, and the codemod skips it: window geometry, the drive bridge's
  points, `Popover::offset`, the terminal's cell paint (its size is the terminal font size, a
  setting of its own), the markdown tests' hit points, the tour's geometry on tracker bounds,
  the pop shadow, and text measured at zoom 1, whose width callers apply through `zpx`. Text
  size scales the type tokens only.
  The macOS traffic lights don't move with the zoom.

### Terminal

Each tab feeds its frame stream into a `FrameScreen` and paints that `ghostty-vt` viewport. It
renders at the size `resized` gives; it asks for the size only with "Use this window's size"
(`terminal_take_size`), as the Tauri `TakeSizeButton` does. Keys and mouse are encoded by
ghostty from the client terminal's modes; plain text goes through the platform input handler so
IME composes. Frames carry the program's kitty keyboard flags and modifyOtherKeys, so keys go out
in the encoding the program asked for.

Tabs are the `terminal` kind of G9's `tabs::kinds`. The spec's key is what the tab runs (`shell`,
`agent:<engine>`, `script:<kind>`), then `@<terminal id>` once started, so a relaunch reattaches
while the PTY lives and says it ended otherwise. The focused pane's shown tab takes keyboard focus
when it changes (`TabKind::focus`), or the shell does, since GPUI leaves focus on a hidden view.

GPUI runs a matching binding before the view's key handler. The shown terminal takes a bound chord
only where the Tauri app's xterm consumes it (`Keyboard.ts`'s `evaluateKeyboardEvent`: ctrl+letter,
ctrl+space, ctrl+3 to 8 and ctrl+[ \ ], Alt off macOS, and named keys such as Escape and Tab), plus
its own copy and paste. So on Linux and Windows ctrl+r and ctrl+w are the program's, while ctrl+1 to
9, ctrl+shift chords and ctrl+comma stay the app's. `terminal.*` is always the app's, as Tauri keeps
ctrl+_ for zoom. `terminal.open` opens a shell tab and `scripts.run` starts or stops the Run script;
`terminal.toggleFullscreen` has no dock to act on.

## Open items

- The unsupported-GPU screen is not built yet.
- `hosts.json` is read once at launch, so a host switch made in the Tauri client needs a
  relaunch.
- The Tauri app's quit confirmation (`settings.quit.confirm`) is not built yet.
- Notifications need a bundle: G4's live check posted a banner from an ad-hoc-signed `.app`
  after the user clicked Allow. On Linux the D-Bus `Notify` call reached the daemon. On Windows
  toasts from a build no installer registered read "Windows PowerShell".
- On Wayland, `visible` stays true while the output is off.
- Tauri's Appearance alternates (Geist, Geist Mono, IBM Plex Sans, Fira Code) are not embedded.
- On macOS a volatile `AppleFontSmoothing = 0` stops GPUI's glyph dilation, but CoreGraphics' own
  smoothing stays on, so light text draws a little heavier than Tauri's `antialiased`.
