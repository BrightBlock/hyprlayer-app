# Server restart on the host OS (GPUI)

"Start servers at login" installs the server as a login service, through the platform's own manager: a systemd user unit on Linux, a LaunchAgent on macOS, and a logon task on Windows (#472). The service restarts only a server that died on a signal. systemd does it with `Restart=on-abnormal`. launchd's `Crashed` misses a `kill -9`, so on macOS the launcher stays the server's parent and exits with the server's signal (anything else exits 0), and the plist's `KeepAlive {SuccessfulExit: false}` restarts it. On Windows `start.cmd` restarts it after any end but a clean stop or a lost profile lock. A clean stop, a `kill -TERM` and a lost lock stay stopped. <!-- src: crates/hyprlayer-client/src/autostart/mod.rs:1 -->

Every capture here gets [the visual checklist](README.md#visual-checklist). This is the one feature that runs a server on the machine itself instead of in a container, because the service under test is the machine's own. Every step below keeps it on a throwaway `--profile-dir` profile with its own service name (#438), never the user's profile or unit.

**Cleanup is mandatory, on every exit, including a failed step.** Run [Cleanup](#cleanup-mandatory) before reporting anything. A unit, plist or task left behind starts a server at the user's next login.

## What installs the service
- **Build.** A debug build never installs one: `Autostart::for_launch` returns `None` under `debug_assertions`, or when `HYPRLAYER_NO_AUTOSTART` is set. Use a release build with the drive bridge, plus the server beside it, because a release client runs `<its own dir>/hyprlayer-server`:
  ```bash
  cargo build --release -p hyprlayer-desktop --features drive-bridge --bin hyprlayer-native
  cargo build --release -p hyprlayer-server --bin hyprlayer-server
  ```
- **Target.** It installs only when the client owns its server: no `--attach`, and no active host in `hosts.json`. Over ssh it installs on the host instead, and `--attach` installs nothing.
- **When.** It installs on every connect, and on each flip of the switch. The switch is on unless `<profile>/config/server-autostart-off` exists.
- **Start.** It runs `enable` and never `start`. The service first runs at the next login, so the drive simulates the login with `systemctl --user start` (or `launchctl bootstrap`).

**What the client does when its server dies.** It retries 1 s after the drop, then at 2, 5 and 15 s, then every 30 s. A client that owns its server spawns a new one when nothing answers. Its first retry, at 1 s, comes before systemd's `RestartSec=5`. systemd's restart then loses the profile lock and exits 1, which `on-abnormal` doesn't retry. Record which server won each time; [Linux](#linux-this-machine) step 5 has a run with no client open, to prove systemd's restart on its own.

## Linux (this machine)

**Setup.** `P` is the profile dir and `ID` the identifier.
```bash
R=$(cd "$(mktemp -d /tmp/hlr-XXXXXX)" && pwd -P); P=$R/client; ID=ai.brightblock.hyprlayer.verify-restart
U=$ID.$(printf %s "$P" | sha256sum | cut -c1-12).server          # the per-profile name (#438)
UF=${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user/$U.service
B=$R/bin; mkdir -p $B $P/config $P/data $R/work $R/engines
cp target/release/hyprlayer-native target/release/hyprlayer-server $B/
cp ~/.config/opencode/opencode.json $R/opencode.json.before 2> /dev/null || true   # restore it in Cleanup
```

The server runs with the real `HOME`: a unit can't move it. Two rules keep it off the user's data:
- Before the first launch, seed its settings so every turn and worktree stays in the run dir.
  - Write `$P/config/settings.json` with `worktreeRoot` and `reposRoot` under `$R/work`, and `binaryOverrides.claude` pointing at `target/e2e/linux/release/goal_claude` (`container.sh build` builds it).
  - Point the `claude-code` engine at the PTY stub: write it to `$R/engines/pty-claude` with the same `awk` as `container.sh stub`.
- Never sign in, never open a real harness, and use a folder project under `$R/work`.

**Drive.** Launch the client on a private sway (`sway.sh`, [README](README.md#captures-at-1x-and-2x)), without `--attach`:
```bash
TMPDIR=$R XDG_CACHE_HOME=$R/cache HYPRLAYER_EFFECTS=record $B/hyprlayer-native --identifier $ID --profile-dir $P 2> $R/client.log & echo $! > $R/client.pid
```

1. **Installed.**
   - Open Settings → Servers (`settings-nav:servers`). `servers-autostart` is on.
   - The unit: `cat $UF` has `ExecStart="$P/data/server-autostart/start"`, `Restart=on-abnormal`, `RestartSec=5` and `WantedBy=default.target`.
   - The launcher: `$P/data/server-autostart/start` execs the binary named in `$P/data/server-autostart/target`, which must be `$P/data/server-kept/<version>/hyprlayer-server` (kept from `$B/hyprlayer-server`) and not a `~/.hyprlayer/server` slot.
   - `systemctl --user is-enabled $U` prints `enabled`. `is-active` prints `inactive`: the client spawned this server itself.
2. **Hand the server to systemd.**
   - Quit the client with `{"op":"quit"}`.
   - Stop its server: `HYPRLAYER_APP_CONFIG_DIR=$P/config HYPRLAYER_APP_DATA_DIR=$P/data HYPRLAYER_APP_LOG_DIR=$P/logs $B/hyprlayer-server stop`. Set all three: the shell exports the release profile's.
   - `systemctl --user start $U`. `systemctl --user show -p MainPID,ActiveState,NRestarts $U` reads `active`.
   - Relaunch the client. It attaches with no spawn: `state.connects` is 1 and no new server pid appears.
   - Seed a folder workstream with an open PTY tab and a native chat that has replied ([terminal.md](terminal.md), [session.md](session.md)).
3. **`kill -9` with the client open.** `kill -9 <MainPID>`, then poll `state` every 0.5 s.
   - The disconnect shows: `connection.state` is `lost`, `recovery` is painted, and the status bar reads `retrying` or `offline`. Capture it at 1x and 2x.
   - It reconnects on its own. Note the seconds until `connected`.
   - Note which server won: compare `systemctl --user show -p MainPID,NRestarts,ActiveState $U` with the pid serving `$P/data`. If the client's spawn won, the unit reads `failed` or `inactive` and NRestarts is 1. Record it as a finding: the client beat systemd.
4. **`systemctl --user restart $U`** (start it first if step 3 left it inactive and the client's own server is stopped). The client reconnects. The PTY tab keeps its key with `exited:null`, and the chat's rows come back (#429).
5. **systemd alone.** Quit the client, check `$U` is active, then `kill -9 <MainPID>`. Within about 6 s, `MainPID` changes, `NRestarts` rises and `ActiveState` is `active`. Relaunch the client: it attaches with no spawn.
6. **`systemctl --user stop $U`** with the client open. A clean stop exits 0 and is not restarted, by design. The client shows `lost`: `recovery-message` reads "The server on this machine stopped. Hyprlayer is starting it again." and the button reads "Start it now". Then it spawns its own server and reconnects, which is not a hang. Record what it showed and for how long.
7. **A hung server.** With `$U` active and the client quit, `kill -STOP <MainPID>`, then launch the client. Within about 10 s (`LOCAL_HELLO`) the hosts dialog shows "The Hyprlayer server on this machine isn't responding." with the remedy `Restart it with systemctl --user restart $U.service.`. A server the client spawned itself, or a run with no service, gets `End it with kill -9 <pid>.` instead. Run the remedy: the client reconnects on its own without showing a transient error. `kill -CONT` anything left stopped before Cleanup.
8. **Switching off.** `remove` runs `systemctl --user disable $U.service`, without `--now`, and deletes the unit file and `server-autostart/`. It never stops the unit's server itself: the client asks the server to stop only if it is idle (`shutdown_when_idle`).
   - **Busy.** With `$U` active, the client open on Settings → Servers and the stub agent mid-turn, click `servers-autostart`. The unit's `MainPID` keeps serving, `test ! -e $UF` holds, `is-enabled` fails, and the client stays connected. Once the turn ends nothing stops it; `kill -TERM <MainPID>` and the unit goes inactive with no restart.
   - **Idle.** Turn it on, hand the server to systemd again (step 2), and with no agent at work click `servers-autostart`. The unit's server stops, the unit goes inactive and is not restarted, and the client reconnects by spawning its own server.

- **Pass.** Every step's condition holds. Each disconnect is visible within 200 ms of the next `state` read, and the card carries `recovery-retry`. Nothing hangs past 30 s.
- **Visual.** The recovery card sits bottom-right, above the toasts, never under the dock or a dialog. The Servers page's detail line names the connected server.
- **Reach.** here (Linux, systemd user session). With no `systemctl --user` (no user bus), it is not checked: name the prerequisite.

## Cleanup (mandatory)
Run it after the last step, and on any failure, before anything else:
1. If the client is up, `click servers-autostart` to turn it off. Then `{"op":"quit"}`. Relaunching to turn it off is fine; never leave it on.
2. Stop this profile's servers by pid or by the profile's own `stop` (step 2's command), and `systemctl --user stop $U`. Never by name.
3. Check the service is gone:
   - `systemctl --user is-enabled $U` fails, `test ! -e $UF` holds, and `default.target.wants/$U.service` is absent.
   - If not, run `systemctl --user disable $U` and `rm -f $UF` yourself.
4. `systemctl --user daemon-reload`, then `systemctl --user reset-failed $U 2> /dev/null`.
5. Check the user's own state:
   - `systemctl --user list-unit-files 'ai.brightblock.hyprlayer*'` lists only units that were there before the run. Snapshot that list in Setup and diff it here.
   - Diff `~/.config/opencode/opencode.json` against `$R/opencode.json.before`, and restore it if it changed.
6. `rm -rf $R`, keeping the evidence.

## macOS (the Mac over ssh)
- **Reach.** Not checked here: launchd isn't on Linux. The sweep runs it on the Mac over ssh (`$MAC` is your ssh alias for the Mac, from your untracked hosts file), in a scratch dir such as `~/.cache/hl-run`. Never use the real checkout, the release keychain or the installed app. If the Mac is unreachable, report it as not checked.
- **Drive.**
  - Setup: the release build and seeding are as on Linux, from a bundle of the branch built in the scratch dir. Launch the client on the Mac's desktop.
  - The plist: `L=$ID.<hash>.server`, and `~/Library/LaunchAgents/$L.plist` has `RunAtLoad` true, `KeepAlive` `{SuccessfulExit: false}`, `LimitLoadToSessionType` `Aqua`, and `ProgramArguments` naming `<profile>/data/server-autostart/start`. The launcher runs the server without `exec` and ends with the exit mapping (`case $code in 129|130|141|143) exit 0`).
  - Load it: the app writes it without loading it. Simulate the login with `launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/$L.plist`, then `launchctl print gui/$(id -u)/$L` (state `running`, a pid).
  - `kill -9 <server pid>` (the launcher's child, not the job's pid). launchd restarts it within its 10 s throttle: `launchctl print`'s `runs` rises and `last exit code` is 137. The client reconnects, with the same note on who wins.
  - `kill -TERM <server pid>` and `hyprlayer-server stop` each end it with exit 0: `last exit code = 0`, `state = not running`, and `runs` stays put.
  - A held lock: with the client's own server up, `launchctl kickstart gui/$(id -u)/$L`. The launcher's server exits 1 with `runtime_in_use`, the launcher exits 0, and launchd doesn't start it again.
  - `launchctl kickstart -k gui/$(id -u)/$L`. launchd stops the job's process group with SIGTERM, so the server stops cleanly and comes back. The client reconnects.
  - Switching off removes the plist and boots out only a job with no pid. With an agent mid-turn the job stays loaded and its server keeps serving; with none, the client's `shutdown_when_idle` stops it, and the next connect boots the job out: `launchctl print gui/$(id -u)/$L` fails after the reconnect.
- **Cleanup (mandatory).** Switch off in the app. Then `launchctl bootout gui/$(id -u)/$L`, which should answer that it isn't loaded. Check `~/Library/LaunchAgents/$L.plist` is gone, and remove it if not. `launchctl print gui/$(id -u)/$L` must fail.

## Windows (the test host over ssh)
- **Reach.** The host is `HL_WINDOWS_HOST` from the hosts file. If it is down, report not checked. Follow the Windows rules in SKILL.md: start through `hlwin.exe`, keep to the idle gate, and stop only pids it printed. The client is a release exe with the bridge, built on the box (`live-build.ps1`), on a throwaway `--profile-dir`.
- **How it restarts (#472).** Enabling registers a per-profile logon task. Its name is the same service name as above, `<identifier>.<hash>.server`. It runs `conhost --headless cmd /d /c "<profile>\data\server-autostart\start.cmd"`. The task registration step is the one that writes it, with `schtasks /Create /TN <name> /XML <data>\server-autostart\task.xml /F`, whenever the definition changes or the task is missing. Task Scheduler itself never restarts on an exit code; `start.cmd` does that:
  - On exit 0 (a clean stop), it stops.
  - On exit 1 with a `runtime_in_use` line in `<log dir>\autostart-stderr.log` (the desktop's own server holds the profile lock), it stops.
  - On anything else, a kill included, it waits 60 s and starts the binary named in `target` again.
- **Drive.** Turn the switch on in the client, then quit the client and stop its own server, so only the task's server runs.
  1. `schtasks /Query /TN <name> /XML` shows a logon trigger for this user, and an action of `conhost.exe` with `--headless cmd /d /c` and this profile's `start.cmd`. Read `start.cmd`: its `set "HYPRLAYER_APP_*_DIR=…"` lines name this profile's dirs.
  2. `schtasks /Run /TN <name>`. The server serves: `listening on` appears in its log, and `schtasks /Query /TN <name> /V /FO LIST` reads `Running`.
  3. `taskkill /F /PID <server pid>`, using the pid of the `hyprlayer-server.exe` under this profile, from `procs.ps1`. A new server pid appears within about 60 s, and the task stays `Running`. Relaunch the client: it attaches with no spawn.
  4. A clean stop (`hyprlayer-server stop` with this profile's three `HYPRLAYER_APP_*_DIR`) doesn't restart it: after 90 s, no server runs and the task isn't `Running`.
- **Cleanup (mandatory).** Turn the switch off in the app. Then check:
  - `schtasks /Query /TN <name>` fails.
  - `reg query HKCU\Software\Microsoft\Windows\CurrentVersion\Run /v <name>` fails.
  - `<profile>\data\server-autostart` is gone.
  - No server under this profile runs. If one does, stop it by its pid, with `stop.ps1`.
  If the app can't turn it off, run `schtasks /Delete /TN <name> /F` and remove the dir yourself.
