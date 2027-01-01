# GPUI feature map (`hyprlayer-native`)

One file per area. Each `##` is a feature, with a drive path, a functional pass condition, a visual note and a reach. Launch, the drive bridge and `container.sh` are in [SKILL.md](../../SKILL.md#the-gpui-client-hyprlayer-native).

Synced with main at #563 (49f66af26). The `@` agents, critters, Omarchy bar, `--open`, `watch --json` and limited-agent entries were written from source at #808 (6a4d09c34) and not driven yet.

| File | Features | Covers |
|---|---|---|
| [shell.md](shell.md) | 21 | The connection card and blocked dialog, the title bar, routes, drawers, toasts, tabs and splits, search, quick settings, Open in, quit, Full Disk Access, notifications, account, updates, the tour, the setup wizard, appearance and zoom, `--open`, `watch --json`, the Omarchy bar panel, the window |
| [projects.md](projects.md) | 17 | Home, first run, Discover, the graph, Add project, the rail and its tile faces, its tooltips and light-mode fill, control fills by ground, panel menus, remove project, project settings and the Icon page, the server menu and dialogs, Settings → Servers, Start servers at login, archived worktrees |
| [terminal.md](terminal.md) | 11 | PTY agent tabs, the unhooked detector, Restart, restore after a client or server restart, opencode and codex tracking, the PTY tasks glance, terminal view, scripts dock, file editor, diff tab |
| [board-lead.md](board-lead.md) | 18 | The board and its table, workstream create, rename, archive and attach PR, the Lead dock and panel, the Lead's agent drawer, Restart Lead, rule pickup, the Lead's own workstream, the Lead card, child notices |
| [session.md](session.md) | 25 | Native chat: the transcript, folded tool runs, the asks, the queue and steer, the composer, `/` menu, mode, Shift-Tab and the mode tooltip, starting as a Workshop agent with `@`, a limited agent's blocked Send and Allow network, attachments, images in the transcript with thumbnails and the keyboard, their failure chips and restarts, history, activity, handoff, the tasks panel, chips, badges, status bar controls, the model menu wheel |
| [changes-review.md](changes-review.md) | 14 | The Changes aside, stage and discard, commits, memory, fetch and update, the PR card and checks, commit, ship, the review workspace, comments, the ready card |
| [library.md](library.md) | 18 | The Library, its scopes, boxes, search, new thought, doc edit, the rail, sync, the rail tile's sync badge and card, the doc tab, prompts |
| [plan-goals.md](plan-goals.md) | 6 | The plan panel, the goal sheet, aside, chip, finished card and notice |
| [settings.md](settings.md) | 17 | Every Settings page, the Workshop shell, the agents and skills libraries |
| [host-restart.md](host-restart.md) | 1 (3 paths) | Server restart by the host OS's service manager: systemd here, launchd on the Mac, Windows on the test host |

That makes 148 features. With the reach notes below, the sweep drives 148 here: every feature at least partly. The parts that can't be reached here are reported as not checked.

## Visual checklist
Every feature's pass condition includes this list, read from a capture at 1x and at 2x ([Captures](#captures-at-1x-and-2x)). A feature's **Visual** line names only what's specific to it; this list applies everywhere. A failure here is a product finding, like a functional one.

1. **Sizing.** No window, dialog or popover is oversized, and nothing is clipped or off-screen. A dialog matches its ADR-0006 size class (`hyprlayer-ui/src/dialog.rs`): Sm 384, Md 448, Lg 512, Xl 576, X2 672, X3 768, X4 896 px wide, at 1x logical. Where a feature names a class, check the dialog's bounds from `ids`/`find` against it.
2. **Layering.** Popovers, menus, tooltips and toasts sit above their content. None is behind it, or cut off by a parent's bounds. Nothing glitches in z-order over a scrolled list: scroll it, then reopen.
3. **Text.** Text is crisp, not blurry. Watch fractional scales and subpixel offsets: compare the 2x capture's glyph edges with the 1x one's. It is on the type scale (`{"op":"fonts"}` shows no fallback). Nothing is truncated without an ellipsis.
4. **Feedback.** Every action shows progress within about 200 ms: a spinner, a state change, a toast or a disabled button. Read `state` right after the click. Nothing silently does nothing. Long operations show progress. A failure shows an error with a remedy: drive `{"op":"fail",...}` where the feature names one.
5. **Discoverability.** A first-time user can tell how to do it. Each control's purpose is clear from its label, icon or tooltip: `hover` an icon-only button and capture the tooltip.

Report each item per feature as pass, fail (with the capture) or n/a.

## Captures at 1x and 2x
`render:true` captures aren't built on Linux. Use the private headless sway in `sway.sh`. It never touches the user's Hyprland, and it never adds an output to it.
```bash
S=.claude/skills/verify-hyprlayer/sway.sh
$S start $R                     # headless sway, 2880x1800 (SWAY_MODE overrides)
eval "$($S env $R)"             # this shell's WAYLAND_DISPLAY now points at it; launch the client from here
$S scale $R 1; $S shot $R 1x.png
$S scale $R 2; $S shot $R 2x.png   # dies if the window doesn't fit at 2x: drive resize smaller
$S stop $R                      # stops only the sway it started
```
`shot` finds the client's window by `$R/client.pid`.

A live check drives the visible window on workspace 2 ([SKILL.md](../../SKILL.md#put-the-window-on-workspace-2-hyprland)); the private sway only adds a 2x capture of a state already driven there. That window is captured at 1x with `grim -T <identifier>`, which grabs only that toplevel. The drive bridge's `capture` (`grim -g`) would grab whatever the user is looking at. `grim -T` captures at the output's scale (1.6 here): multiply a `find` bound by it to crop. `toplevel.c` prints each toplevel's identifier and app id; build it once in a scratch dir:
```bash
X=/usr/share/wayland-protocols/staging/ext-foreign-toplevel-list/ext-foreign-toplevel-list-v1.xml
wayland-scanner client-header $X proto.h && wayland-scanner private-code $X proto.c
cc -O2 -o toplevel .claude/skills/verify-hyprlayer/toplevel.c proto.c -I. -lwayland-client
id=$(./toplevel | awk -F'\t' -v c="Hyprlayer-Debug-$NAME" '$2==c{print $1}' | tail -1)
grim -T "$id" 01-shot.png     # the id changes on every launch
```

On macOS, use `capture` with `render:true` (the bundle in SKILL.md) for 2x, and the display's own scale for 1x.

## Reach
Each feature's **Reach** line says where it runs:

- **here.** This Linux machine, with a container server and the stubs.
- **shared.** It needs a real claude, codex or opencode login, or a real update feed. claude and codex run on the test logins ([Real logins](../../SKILL.md#real-logins)), OpenCode and agy on stand-ins, never on the user's.
- **gh.** It needs `gh` and a GitHub repo: the private live-test repo (ADR-0012), never a real project.
- **remote-host.** It needs a real ssh host, for install, update and sign-in prompts.
- **macos / windows.** It needs that OS.

The sweep reports a feature it can't reach as **not checked**, with the prerequisite, never as failed.

Not reachable here (the not-checked list):

| Feature or part | Needs |
|---|---|
| host-restart: macOS (launchd) | macos: the Mac over ssh, in a scratch dir |
| host-restart: Windows (logon task, with `start.cmd` restarting after a crash, #472) | windows: the test host. Not checked if it's down |
| shell: the Omarchy bar panel's own drawing and clicks | a throwaway Omarchy session. The install and the switch are here |
| shell: the real Full Disk Access probe | macos. The env override is here |
| shell: the macOS app menu (`cmd-h`, Help → Copy Diagnostics) | macos |
| shell: an update offer and self-install | shared (feed), plus macos or windows for the install |
| settings: a real notification banner | macos bundle. Record mode is here |
| settings: skill install and update, skills.sh | network |
| projects: the Discover list, its org column, clone and create with GitHub | gh |
| projects: the Icon page's upload lock (too brief live; E2E holds the link), the owner avatar and its badge (GitHub avatars, or `HYPRLAYER_AVATAR_BASE_URL` on a debug server) | gh / E2E |
| session: a folded run's live tail of two or more calls (the stub holds only one) | shared |
| session: the mode tooltip's codex and OpenCode rules; a real Lead calling `spawn_agent` itself | shared |
| projects: remote install, update, ssh sign-in and prompts | remote-host |
| changes-review: PR card, merge, checks | gh |
| board-lead: Attach PR | gh |
| terminal: opencode tracking (#452), codex idle (#464), the PTY tasks glance, `/clear` and `/new` retitling | shared |
