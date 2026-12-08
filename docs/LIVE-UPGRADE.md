# The live upgrade run

Installed apps, their real updaters, Developer ID signed artifacts and a used profile, taken from Tauri
0.9.3 to the GPUI client on macOS and Windows. Run it before releasing the 0.9.4 bridge or the first GPUI
release candidate. Everything is in `scripts/live-upgrade/`. Nothing is published: the update channel is a
loopback server on the driving machine, reached through ssh reverse tunnels.

## Scenarios

| # | From | To | Through |
| --- | --- | --- | --- |
| 1 | Tauri 0.9.3, installed from its dmg or setup | Tauri 0.9.4 | Tauri's in-app updater |
| 2 | 0.9.4, Settings → Dev | GPUI rc.1, still on Dev | Tauri's updater: the macOS bundle swap, the Windows `/P /R /UPDATE` install |
| 3 | GPUI rc.1 | GPUI rc.2 | the GPUI updater |
| 6 | GPUI rc.2, Settings → Stable | stays on rc.2 | no downgrade offered |
| 5 | GPUI rc.2 | Tauri 0.9.4 | installing 0.9.4 by hand |
| 4 | Tauri 0.9.4 on Stable | GPUI stable | Tauri's updater, once `latest.json` points at GPUI |

## Test versions

A line no real release uses, set in `lib.sh`: 0.9.94 for the bridge, 0.10.90-rc.1, 0.10.90-rc.2 and
0.10.90 for GPUI. `source.sh` makes each as a throwaway commit that changes the version and gives it its
own `changelog.json` entry, without which an app shows no release notes. The 0.9.3
build is tag `v0.9.3` with its updater endpoint moved to staging, because a shipped build can't be
redirected; the updater plugin and its swap code are the released ones.

| Variable | Default | Set it when |
| --- | --- | --- |
| `HL_LIVE_BRIDGE_REF` | `origin/main` | building 0.9.4 from the bridge branch |
| `HL_LIVE_BRIDGE_VERSION` | `0.9.94` | the candidate carries its real version |
| `HL_LIVE_BRIDGE_OVERRIDE` | `0` | `1` once the bridge reads `HYPRLAYER_UPDATE_BASE`; `0` moves its compiled endpoint |
| `HL_LIVE_GPUI_REF` | `origin/main` | building the GPUI variants from another ref |
| `HL_LIVE_GPUI_FEATURES` | `packaged,drive-bridge` | `packaged` once the client reads `HYPRLAYER_UPDATE_BASE` without `drive-bridge` |

`HL_LIVE_RC2_SERVER_VERSION` (unset by default) gives rc.2 a newer server, so the rc.1 → rc.2 update swaps
it once no agent is working. Use it to check that a busy terminal agent is kept and then resumed.

Put the ones a run uses in `~/.cache/hl-live-upgrade/env`, so every command reads the same candidates.

## Machines

The driving machine needs Docker (Windows builds), node, sqlite3 and ssh access to both test machines,
named `hl-live-mac` and `hl-live-win` in `~/.config/hyprlayer-dev/live-ssh_config`.

For a Windows VM in a container, reached with `ProxyCommand docker exec -i <container> nc -w 120 <guest> 22` and `ServerAliveInterval 30`,
keep both: `docker exec` leaves `nc` running when ssh goes away, the idle timeout reaps it, and enough of
them make the guest's sshd refuse everyone with `Exceeded MaxStartups`.

- **macOS.** The user's own app and profile are never touched: the test app lives under
  `~/.cache/hl-run/lu-home`, which is its `HOME`. Quit your own Hyprlayer during a run, since both have one
  bundle id. Developer ID signing needs the login keychain and screenshots need Screen Recording, so two
  scripts run in a Terminal on the Mac. Clicks are yours too.
- **Windows.** The run uses the signed-in account and **removes the Hyprlayer desktop app and its data**
  from it (`win.sh clean`). The Hyprlayer CLI is left alone. Keep the desktop session signed in; GUI
  programs are started there with scheduled tasks. Don't RDP into a VM someone is watching.

Authenticode is expected to be missing on Windows for now; the checks note it.

## Build and sign

```sh
cd scripts/live-upgrade
./build-mac.sh v093 v094 rc1 rc2 stable     # on the Mac over ssh, unsigned
# On the Mac, with the login keychain unlocked (a Terminal there, or ssh after `security unlock-keychain`):
#   bash ~/.cache/hl-run/live-upgrade/harness/sign-mac.sh
./stage.sh fetch-mac v093 v094 rc1 rc2 stable
./build-win.sh v093 v094 rc1 rc2 stable     # in containers here; minisigned on the Mac
./stage.sh serve
```

Updater signatures are made on the Mac with the release's key, so the apps' built-in public key checks them.

## Running

State lives in `$HL_LIVE_ROOT` (`~/.cache/hl-live-upgrade`): artifacts, what staging serves, and
`results/<mac|win>/<step>/` with the snapshot, screenshots, new log lines and `check.json`. Take a
screenshot at each visible state (`mac.sh shot` and `win.sh shot` write a png where you say). On the Mac,
leave `bash ~/.cache/hl-run/live-upgrade/harness/capture.sh` running in a Terminal on the Mac itself. An ssh session cannot record the screen, and the script says so.

`<p>` is `mac` or `win`, and `<p>.sh` its driver.

```sh
# 1. 0.9.3 → 0.9.4
<p>.sh clean && <p>.sh install v093 && ./seed.sh <p> profile
./stage.sh publish latest v093 && ./stage.sh publish rc none
<p>.sh launch && ./verify.sh <p> s1.before
./stage.sh publish latest v094
# In the app: check for updates, then "Restart to update".
./verify.sh <p> s1.after

# 2. Dev opt-in. The Lead choices arrived after 0.9.3, so they are added here.
<p>.sh quit && <p>.sh stop-server && ./seed.sh <p> lead && <p>.sh launch
./verify.sh <p> s2.before
./stage.sh publish rc rc1
# In the app: Settings → Dev, update, restart.
./verify.sh <p> s2.after

# 3. rc.1 → rc.2
./stage.sh publish rc rc2
# In the app: Settings → General → Updates → Check now, then update.
./verify.sh <p> s3.after

# 6. Back to Stable: nothing older is offered.
# In the app: switch to Stable and check.
./verify.sh <p> s6.after

# 5. Rollback by hand.
<p>.sh quit && <p>.sh install v094 && <p>.sh launch && ./verify.sh <p> s5.after

# 4. The stable switch, from a clean machine: repeat scenario 1, then
./verify.sh <p> s4.before
./stage.sh publish latest stable
# In the app: check, then update.
./verify.sh <p> s4.after

node report.mjs ~/.cache/hl-live-upgrade/results
```

When done: `./stage.sh stop`.

## An update while an agent is working

An app update must never stop an agent mid-turn. Only the idle auto-update may replace the server, and only when no
agent is working. A plain terminal that is running a command does not count: swapping it is accepted behaviour.

`win.sh agent-build` builds a `claude` stand-in whose turn takes 150 seconds. Seed with
`HL_LIVE_CLAUDE='C:\hl-live\fake-claude.exe' seed.sh win profile`, so only the test profile uses it. Add `HL_LIVE_PTY=1`
to `seed.sh` for the terminal-agent run: it turns on multiplexer mode and points the Claude Code engine at the
stand-in.

An auto-resume needs the conversation's transcript, so the stand-in writes one for the seeded repo, in
`%USERPROFILE%\.claude\projects\C--hl-live-seed-repo`. `win.sh clean` deletes that folder and touches nothing else
under `.claude`. Run the terminal agent a second time with `HL_LIVE_CONFIG_DIR=1 win.sh launch`, which points
`CLAUDE_CONFIG_DIR` at a scratch folder: the resume must work there too. A launch without it removes the variable.

On the Mac, `mac.sh agent-build` puts `mac/fake-claude`, a terminal-agent stand-in with a 180 second turn, in the test
`HOME`. Seed with `HL_LIVE_CLAUDE=<the path it prints> HL_LIVE_PTY=1 seed.sh mac profile`, and watch it with
`mac.sh agents`. Its transcript and log stay under the test `HOME`, which `mac.sh clean` deletes.

Run the two kinds of agent separately, because a busy composer session would keep the server up for a terminal agent
too:

1. Send a message in a composer session, then update from Settings.
2. From a clean machine, start a Claude terminal agent, send it a prompt, then update from Settings.

Run `win.sh agents` before the update, after the relaunch and after the turn. A run passes when the server and
stand-in PIDs stay the same, the relaunched app shows the agent working, and the turn finishes. A terminal agent must
then be resumed on the same conversation once the server is swapped, with nothing typed into it. After the first run,
close the app: the server must keep running.

## What is checked

Each `verify.sh` step ends PASS or FAIL on:

- the installed version, one app process and one server process;
- macOS: `codesign`, `spctl`, the stapled ticket, and that the bundle still satisfies the first install's
  designated requirement, which is what TCC stores a grant against;
- Windows: the uninstall entry, install dir, product key and shortcut;
- the server's version, whether its process is the same one as before, that attaching replaced nothing, and
  after 0.9.3 → 0.9.4 that the new app attached to the old server before the idle swap;
- the seeded project, workstreams, sessions, transcripts, settings, Lead choices, `hosts.json` and
  `account.json`;
- the channel file;
- new log lines free of errors.
