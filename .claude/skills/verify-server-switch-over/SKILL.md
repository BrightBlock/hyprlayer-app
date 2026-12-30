---
name: verify-server-switch-over
description: Model-check, with klaw, how a desktop updates, restarts and replaces a hyprlayer server on this machine or on a remote host over ssh, so that a swap never ends an agent nobody agreed to end, never loops, and always leaves one server running that the desktop really talks to. Use before merging any change to the GPUI desktop's features/hosts (mod.rs's swap_server, set_autostart, apply_autostart, stop_if_idle, stop_server, stop_local, shut_down, Swap::landed, settled, reconnected; update.rs's tick, update_when_idle, hold_agents), hyprlayer-models' swap.rs (idle_for_swap), hyprlayer-client's swap_record.rs (start, may_update), kept_server.rs (keep, find, versions), autostart/ (mod.rs's point, installed, apply, remove, the rendered unit, plist, scheduled task and launchers, Restart/KeepAlive; remote.rs's script and its off branch, point_before_stop, RESTORE_LAUNCHER, POINT_AT_REPLACED), supervisor.rs (point_autostart, point_local_autostart, autostart_target, connect, connect_own, keep_own_server, own_update_failed, connect_or_spawn, spawn_and_connect, start_own, spawn_server, server_to_start, record_local_swap, record_swap, preflight_local_swap, ssh_relay_connect, replace_own_server, evict_and_respawn, own_server, is_outdated, outdated_host_activity) or provision.rs (update, stop_script, mark_failed, mark_failed_script, inspect, usable_version), server_version.rs's fit, the server's relay.rs, admission.rs, dispatch.rs's shutdown_when_idle, or lib.rs's Shutdown and StopIfIdle handling, handshake and SocketServer::run, and hyprlayer-core's process/finish.rs (begin_stop, finish_runs), process/holds.rs (hold, outwait_older, repo_turn), Exec::in_repo or writing_while, worktree/manager.rs's git_in, runtime/scripts.rs's run_lifecycle, projects.rs's sync_thoughts, thoughts_sync.rs (SyncGuard, writing), or Runtime::release_profile. Also use whenever a server update ends an agent, a server keeps updating itself, a desktop says "Server updated" over an old server, no server comes back after an update, or a reboot brings back an older server.
---

# Verify server switch-over

A desktop replaces the server it is attached to in three ways: the auto-update, which
stops an older release server once it reads no agent in progress
(`features/hosts/update.rs`); an update or restart the person confirms
(`features/hosts/mod.rs` `swap_server`); and the connect path, which replaces a server
this app cannot use (`hyprlayer-client/src/supervisor.rs`). Stopping a server drops
every connection, and whichever desktop reconnects first starts the next server:
`spawn_and_connect` on this machine, the relay's `spawn_detached` on a host.

[`server_switch_over.rs`](../../../crates/hyprlayer-verify/src/models/server_switch_over.rs) models one host, its server and up to two desktops that ship
different server versions. Agents and shells start and end whenever the server is up.
The host can reboot and its server can crash. Where a service starts the server at login (`autostart/`),
the person can also switch that service off.
klaw checks every order of these steps, up to the bounds in `within_bounds`. Each config in `checks()` sets where the
host is and which design runs, as what differs from `FIXED`, `FIXED_WITH_SERVICE` or `SHIPPED`:

| Config | What it is |
|---|---|
| `shipped-local`, `shipped-remote` | The code before the fixes (`70f3bc0e`), on this machine's own profile and on a host over ssh: a v2 desktop and a v1 desktop, a v1 server. They stay as the proof that each rule can fail. |
| `shipped-badnew` | The same code with one v2 desktop whose server binary cannot start. |
| `shipped-tooold`, `shipped-toooldbad` | The connect path on a server below `MIN_SERVER_VERSION`, with the auto-update's race fixed so only the connect path shows; and the same when this app's server cannot serve, which leaves none (`NoDeadSwap`). |
| `fixed-tooold`, `fixed-toooldbad` | The same two on the code at the sync commit. A replacement that cannot serve — or a start with no record after a reboot or crash — brings the kept too-old server back, and the app says it can't use it (`own_update_failed_outcome`). `NoSwapUnderWork` and `NoSwapUnderPtys` fail by design (finding 6). |
| `fixed-remotetoooldbad` | A remote host running a server below `MIN_SERVER_VERSION` with one v2 desktop whose server cannot serve. Unlike this machine's `fixed-toooldbad`, a remote start with no record never falls back below `MIN_SERVER_VERSION` (`newest_older_usable`), so `AlwaysComesBack` fails after a reboot or crash. |
| `fixed-local`, `fixed-remote` | The code at the sync commit. Every rule passes but `NoSwapUnderPtys`, which the user chose to leave failing (finding 5). The other `fixed-*` configs also fail the rules finding 6 names (and `fixed-remotetoooldbad` fails `AlwaysComesBack` because remote never falls back below `MIN_SERVER_VERSION`). |
| `fixed-badnew`, `fixed-badremote` | The code at the sync commit with one v2 desktop whose server cannot start, on this machine and on a host. Both pass every rule. |
| `fixed-badserve` | The code at the sync commit on this machine, with one v2 desktop whose server answers `--version` and then fails to serve, so the preflight passes it. |
| `mut-nolock`, `mut-relay` | `fixed` with the profile lock or the relay's hang-up removed, so `OneServer` and `AttachedIsLive`, which the code keeps, are shown able to fail. Without the hang-up the desktops also never notice that the server went, so `AlwaysComesBack` fails. |
| `mut-nokeep` | `fixed-badserve` with no kept copy of the replaced server (`keeps_replaced: false`), the code before it: `NoDeadSwap` fails (finding 7). |
| `fixed-svclocal`, `fixed-svcremote`, `fixed-svcbadserve`, `fixed-svcbadremote` | The matching `fixed-*` config with the autostart service installed: one reboot, one crash and one switch-off, anywhere, including mid-swap. The switch-off stops the service's server only through its idle check, as on Linux and macOS (`service_off_stops`, `service_off_only_when_idle`). |
| `fixed-slowlocal`, `fixed-slowremote` | `fixed-svc*` with one slow or lock-held (`runtime_in_use`) server start (`slow_start: true`). Remotely, and locally with no swap record naming the target, a timeout leaves the starting server alive with no failed record and no launcher change; `NoFalseFailure`, `OneServer`, and `AlwaysComesBack` all pass. |
| `mut-slowlocal`, `mut-slowremote` | The same with `slow_triggers_fallback: true` (the pre-fix bug where a slow or lock-held start fell back): `NoFalseFailure` fails in both, and `OneServer` also fails in `mut-slowremote` because the fallback runs beside the live starting server. |
| `mut-svcrace` | `fixed-svclocal` with a service that restarts every exit (`Restart=always`, `KeepAlive` true) and points at the server it last saw kept: `NoRevert` fails (finding 8). |
| `mut-svcpinned` | The same with the shipped restart policy, so only a reboot or a crash during a swap brings the old server back: `NoRevert` fails (finding 8). |
| `mut-svcoffnow` | `fixed-svclocal` with `service_off_only_when_idle: false`: the switch-off stops the service's server outright, as #480 and #493 did. `NoSwapUnderWork` fails (finding 9). |
| `mut-nowait` | `fixed-local` with `waits_for_older_runs: false`: a new server's run starts in a repo where a stopped server's git or Setup still runs. `NoGitClash` fails. |

`mut-svcrace` and `mut-svcpinned` set `service_off_stops: false`, so their `NoSwapUnderWork` line shows only their own mutation.

The design constants. `shipped-*` sets the first six `false`; `fixed-*` sets all but
`idle_counts_shells` `true`, as the code now is; both set the last two `true`. Two more
describe the host rather than the design: `first_release`, the server that runs at the start, and `newer_binary`,
whether desktop A's server works, cannot run at all, or answers `--version` and then cannot serve. A `Release` is
too old for these apps, older (desktop B's) or newer (desktop A's); "none" is always an `Option`, so no release
stands for it:

| Constant | When `true` | Where the code does it |
|---|---|---|
| `stops_only_when_idle` | The server refuses an update's stop while an agent is in progress. | `shutdown_when_idle` (dispatch.rs:2760) closes the request gate (`Admission::close`, admission.rs:55), reads `idle_for_swap` (models swap.rs:24) and stops only if idle; the auto-update calls it (`shut_down`, hosts mod.rs:1136; a host's `stop --if-idle`, provision.rs:167). A server without `idle_shutdown` is stopped as before. |
| `idle_counts_shells` | A running script or plain shell holds an update too. | Not done: the user's call (finding 5). |
| `spawns_newest` | An update records the version it installs before it stops the server, and a desktop that finds no server starts the recorded target when it is newer than its own. | `record_local_swap` (supervisor.rs:1289) or `stop_script`'s record (provision.rs:158); `swap_record::start` (swap_record.rs:91) from `server_to_start` (supervisor.rs:1231) and `ssh_relay_connect` (supervisor.rs:669). |
| `rolls_back` | A target that cannot start brings back the version it replaced and is not tried again. On this machine the update also runs its own server with `--version` first and stops nothing when that fails. | `mark_failed` in `start_own` (supervisor.rs:1648) and `provision::mark_failed` (supervisor.rs:807); `swap_record::may_update` (swap_record.rs:106) in `update_when_idle` (update.rs:223); `preflight_local_swap` (supervisor.rs:1401). |
| `keeps_replaced` | This machine keeps a copy of its server, so a target that fails to serve, even one that passed `--version`, rolls back to it; the connect path records its swap and does not replace a server again for a target that failed. | `keep_own_server` (supervisor.rs:1319) from `connect_own` (supervisor.rs:259) copies the binary into `kept_server::keep` (kept_server.rs:53) when the attached server's build is this app's, dropping any other kept version; `server_to_start` (supervisor.rs:1231) reaches it through `kept_server::find`; `start_own` (supervisor.rs:1631) starts it once its target fails; `replace_own_server` and `evict_and_respawn` write the record (`record_swap`, supervisor.rs:1295) and `replacement` (from `connect_own`) refuses a second replacement of a too-old server once `own_update_failed`; an older server that still fits is used, flagged outdated. |
| `toast_checks_version` | "Server updated" is shown only when the server that answers is the version the update installed. | `Swap::landed` (hosts mod.rs:89) from `reconnected` (mod.rs:397). |
| `spawn_takes_lock` | A new server cannot start while a stopping one still holds the profile lock (`runtime_in_use`). The desktop's `spawn_server` retries it (supervisor.rs:1741) and so does the relay's `start_server`, which starts the server again until one listens. |
| `stop_hangs_up` | A stopped server hangs up its connections (`SocketServer::run`, server lib.rs:640) and the relay ends when either side does (relay.rs:65). |

Four more describe the service manager. Configs without a service set `service: false`.
The host reboots and its server crashes there too, but only a desktop starts the next one:

| Constant | When `true` | Where the code does it |
|---|---|---|
| `service` | The host starts its server at login, and restarts one it started that died on a signal. | `Hosts::apply_autostart` on each connect. This machine: `Autostart::apply` (autostart/mod.rs), a systemd user unit (`WantedBy=default.target`, `Restart=on-abnormal`), a LaunchAgent (`RunAtLoad`, `KeepAlive` `SuccessfulExit` false, its launcher exiting non-zero only when the server died on a signal) or a Task Scheduler logon task whose `start.cmd` restarts the server itself (Task Scheduler restarts only a failed launch), each running `<app data>/server-autostart/start`. A host: `autostart::remote::apply` over ssh, the same unit with lingering or a LaunchAgent, running `~/.hyprlayer/server/autostart/start`. |
| `service_restarts_clean_exit` | Mutation only: the service also restarts a server that exited 0, as a swap's stop does. | Not done: `on-abnormal` and the macOS launcher's exit mapping leave a clean exit, and a start that exits 1 on `runtime_in_use`, alone. |
| `service_off_stops` | Switching "Start servers at login" off stops the server the service started; with `service_off_only_when_idle` only when it is idle. The desktop then finds no server and spawns its own. | `Hosts::set_autostart` → `apply_autostart` → `Autostart::apply(false)` → `remove` (autostart/mod.rs), then `stop_if_idle` (hosts mod.rs:1147). A host: `autostart::remote::script`'s off branch, then the same `stop_if_idle` over the relay. Before the fix `remove` ran `systemctl --user disable --now` (#493) or `launchctl bootout` (#480), here and on a host. Task Scheduler's `/Delete` leaves a running server alone (`false`). |
| `service_off_only_when_idle` | The switch-off's stop goes through the server's idle check, so a server with an agent in progress keeps running, and nothing starts it again once it exits. | `Autostart::remove` (autostart/mod.rs) runs `systemctl --user disable` without `--now`, and `launchctl bootout` only for a job with no pid; a host's off branch (`remote::script`) does the same and prints `@autostart off left` while the service's server runs. Both give `Status::Off { server_left }`, and `Hosts::set_autostart` then calls `stop_if_idle` (hosts mod.rs:1147), which sends `shutdown_when_idle` over the connection; a server without `idle_shutdown` is left running. A later connect's `remove` unloads a launchd job whose server has exited. Connected to a host, this machine's service is no longer touched. |
| `service_follows_swap` | The launcher starts whatever `server_to_start` would: the target from the moment the record is written, the kept server once that target failed. | `point_autostart` (supervisor.rs) from `record_swap`, `restore_local_swap`, `preflight_local_swap`, `start_own` after `mark_failed`, and `keep_own_server`; `autostart_target` takes the kept copy of the chosen version over the app's own path. On a host, `stop_script` (`point_before_stop`, `RESTORE_LAUNCHER`) and `mark_failed_script` (`POINT_AT_REPLACED`). |

Two more describe the runs a stopped server lets go on. `shipped-*` sets both `false`, where a stop's git ends before
the profile lock frees; every other config sets both `true`:

| Constant | When `true` | Where the code does it |
|---|---|---|
| `frees_lock_first` | A stopped server frees the profile lock while a git it started in a worktree still runs, so the next server can serve before that git ends. | `Runtime::release_profile`, then `process::finish_runs` (server lib.rs `serve`); `git_in` keeps local writes to their own timeout. |
| `waits_for_older_runs` | A run in a repo (a local git write or fetch, a Setup or Archive script, a thoughts sync) waits before it starts while an older server holds a run there, up to 30 min per older holder, longer than any run's timeout. | `Exec::in_repo` (`git_in`, `run_lifecycle`, the sync), which holds `<app data>/.runs/<repo>/<server start seq>-<pid>.lock` for the run's life (`process/holds.rs`; the seq comes from `.runs/starts`, not the clock); a waiting run is dropped with its request at a stop. A thoughts sync also holds `<thoughts git dir>/hyprlayer-sync.lock` from its state check to its CLI's end, which orders installs with their own app data; the model leaves that lock out. |

## The rules

| Rule | In one sentence | The harm when it breaks |
|---|---|---|
| `NoSwapUnderWork` | A server is never stopped while an agent is in progress (a turn, a prompt, a starting agent, a running goal) unless the person confirmed. | An agent is cut off mid-turn by an update nobody asked for. |
| `NoSwapUnderPtys` | The same, counting running scripts and plain shells. | A build or test run in a terminal dies with the update. |
| `NoEvictLoop` | Each auto-update moves the host to a newer server, so with two versions there is at most one. | The server, and every agent on it, is restarted every 30 minutes for as long as two desktops disagree. |
| `OneServer` | Never two servers for one profile, at any crash or stop point. | Two runtimes write one database. |
| `NoDeadSwap` | An update whose replacement cannot start still leaves a server running. | The host has no server until someone repairs it by hand. |
| `NoDeadRestart` | A restart the person asked for still leaves a server running when this app's own cannot start. | You restart the server for a setting and it never comes back. |
| `AlwaysComesBack` | Again and again a server runs with every desktop connected to it, or one too old for this app. | The app waits for a server nobody starts. |
| `AttachedIsLive` | A desktop that shows itself connected is connected to the server that runs, at the version it shows. | The desktop shows a dead server as live and its actions go nowhere. |
| `HonestToast` | "Server updated" is said only over the server this desktop ships. | The toast says the update worked while the outdated server still runs. |
| `NoRevert` | No start, by a desktop or a service, brings back a version older than the update's target unless that target failed. | A reboot undoes an update, and `may_update` then never replaces the old server again. |
| `NoFalseFailure` | A healthy server that is only slow to start or waiting on the profile lock is never marked failed. | A cold start or busy lock permanently marks a healthy build failed, moves autostart back, or starts a second server beside it. |
| `NoGitClash` | The running server's run in a repo never overlaps a stopped server's run there. | An update from base or a sync fails with "index.lock: File exists" after a restart, or the new server's git ends the stopped server's Setup. |
| `TypeOK` | Agents, shells and repo runs exist only in a server that runs, and only one that runs is the service's. | None. It only guards the model. |

`AlwaysComesBack` is a liveness rule. It assumes only that a stopped server exits, that the service and each desktop
get their turn to start a server, and that a desktop reads its hang-up and connects. States beyond the bounds count
as back, since nothing is explored there. `HonestToast` cannot fail once `toast_checks_version` is `true`: the check in
`Swap::landed` is the rule itself, so `shipped-*` is what shows it can.

## Run it

```sh
.claude/skills/verify-server-switch-over/check.sh
```

It builds `hyprlayer-verify` and checks the model on this machine, on half of its threads
(`HYPRLAYER_VERIFY_THREADS` sets another number). It prints `<PASS|FAIL> <config> <rule>`, compares the result with
`expected.txt` and exits non-zero on any difference. All 23 configs take a few seconds on 4 threads.
`check.sh --only fixed-` checks only the configs whose name contains that text and
compares nothing. `check.sh --configs` prints each config's constants.

The path to each broken rule goes to `target/verify/server-switch-over/<config>.<rule>.txt` (`--out DIR` moves it):
the shortest one, step by step in plain words, with the whole state after each step. A path `expected.txt` doesn't
expect is printed too.

`expected.txt` has findings 1–4 as `FAIL shipped-*` lines, and the code as `fixed-*` lines. Those that fail are
`NoSwapUnderPtys` (finding 5), the too-old replacement (finding 6), and `fixed-remotetoooldbad AlwaysComesBack` (remote never falls back below `MIN_SERVER_VERSION`). A change that moves a `fixed-*`
or `mut-*` line is a regression unless it meant to change the design; then update the
`fixed-*` constants, the tables here and `expected.txt` together.

## Findings at `70f3bc0e`, and their fixes

Each is a counterexample the model found, replayed against the code before the fixes. Line
numbers in findings 1–4 are at `70f3bc0e`.

1. **Bug: the auto-update's idle read and its stop are two steps** (`NoSwapUnderWork`,
   `shipped-local`, `shipped-remote`). Path: the poll reads the server idle
   (`connected_idle`, update.rs:106, or `outdated_host_activity`, supervisor.rs:896),
   then hands the agents it read to `swap_server` (update.rs:255), which does not list
   them again (mod.rs:764). Meanwhile an agent starts: another desktop's message, a
   goal's next turn, a terminal agent's hook. `stop_server` then sends `request_shutdown`
   (mod.rs:856), or on a host `provision::update` runs another `readiness` round trip
   (provision.rs:169) before `stop_script` (provision.rs:177), and the server stops at
   once (server lib.rs:1026). The agent is cut off. On a host the gap is at least two
   ssh round trips (update.rs:237, provision.rs:169). The server's own
   `stop --when-idle` (lib.rs:469) polls and then stops as well, so it has the same gap.
   **Fixed:** the server checks idle and stops in one step (`stops_only_when_idle`). Agent
   requests that arrive while it checks wait at the gate, and any that knocked keep it
   running.
2. **Bug: an older desktop restarts its own server, and the newer one evicts it again,
   every 30 minutes** (`NoEvictLoop`, `shipped-local`, `shipped-remote`). Path: desktop
   A (v2) updates the v1 server. Desktop B (v1) reconnects first and starts its own
   build: `spawn_and_connect` runs `own_server()`, which is B's bundled server
   (supervisor.rs:1033, 1242). On a host, B's relay is its own version's path
   (`usable_version`, provision.rs:283) and spawns itself (relay.rs:43). A attaches,
   reads `Fit::Older` as outdated (supervisor.rs:236), and once `retry_after` passes
   (mod.rs:757, `RETRY` update.rs:25) it updates again. The handshake stops this loop
   between protocol versions (server lib.rs:751) but nothing stops it between release
   versions. Two desktops at different versions on one profile (e.g. a dev build beside a
   release build) or on one host (two machines) are enough. An old desktop against a newer
   server settles: it reads `Fit::Current` (server_version.rs:72) and never updates.
   **Fixed:** the swap record (`spawns_newest`), and `may_update` declines to replace a
   version the record says was already replaced.
3. **Bug: "Server updated" is toasted on any reconnect** (`HonestToast`). `announce` is
   set when the swap starts (mod.rs:756) and emitted on the next `Notice::Connected`
   (`reconnected`, mod.rs:327), whatever version answered. In finding 2's path, A says
   "Server updated" over the v1 server that B restarted. **Fixed:** `toast_checks_version`;
   any other version gets "Server update didn't take".
4. **Bug (design gap): nothing rolls back a replacement that cannot start**
   (`NoDeadSwap`, `shipped-badnew`). Once the old server is stopped, a new binary that
   exits at start leaves the host with no server: locally `spawn_and_connect` reports
   `Blocked` (supervisor.rs:1300) and the pacer retries the same binary. On a host the
   relay fails (relay.rs:53). No path starts the replaced version again. **Fixed:**
   `rolls_back`.
5. **Expected, by the user's decision: scripts and plain shells do not hold an
   update** (`NoSwapUnderPtys`, which still fails in `fixed-*`). `idle_for_swap` leaves
   them out on purpose, though they end with the server's PTYs. The user chose to keep
   it so; don't "fix" it without asking. The server's `stop --when-idle` counts running
   scripts (lib.rs:482), so the two idle checks still disagree.
6. **Expected (by design): the connect path replaces an unusable server without looking
   at its work** (`shipped-tooold`). Below `MIN_SERVER_VERSION`, `connect` runs
   `replace_own_server` (supervisor.rs:137, 1414). On an older protocol it runs
   `evict_and_respawn` (supervisor.rs:381, 1436), documented as "Ends every live
   session on the profile". Only this machine's own profile is affected: a host refuses
   instead (supervisor.rs:580) and goes through the idle-checked update.

7. **Bug: on this machine a target that passes `--version` and then fails to serve leaves
   no server** (`NoDeadSwap`, `mut-nokeep`, at `099368029`). The preflight was the only
   local guard, and the model took it as perfect. Path: the update's preflight runs the
   v2 server with `--version`, which answers, so `stop_local` stops v1. v2 exits during
   start (`spawn_and_connect` marks it failed), and `server_to_start` can reach only the
   desktop's own build and the target: the app update had already replaced the v1 binary,
   so no desktop here can start it. The connect path (`replace_own_server`,
   `evict_and_respawn`) wrote no swap record at all, so its failed target was not even
   marked. **Fixed:** `keeps_replaced`.

8. **Guarded against: a service that brings back the server a swap replaced** (`NoRevert`,
   `mut-svcrace`, `mut-svcpinned`). Path (`mut-svcrace`): the service started v1 at boot.
   Desktop A's auto-update records v2 and stops v1, which exits 0. A service that restarts
   every exit (the old plist's `KeepAlive`, or `Restart=always`) starts v1 again before A's
   `spawn_and_connect` does; A's v2 then exits on `runtime_in_use`, A attaches to v1, and
   `may_update` declines to replace it, since the record says v2 already replaced v1. The
   update is undone for good. `mut-svcpinned` gets the same result from a reboot or a crash
   between the stop and the keep of v2, with a launcher that moves only when a desktop
   keeps its server. **Guarded by:** `service_follows_swap`, so the launcher is the record's
   choice before the stop and the kept server once a target fails, and a restart policy
   that leaves a clean exit alone.
   `NoEvictLoop` holds in both: the record still says v2 replaced v1, so `may_update` declines, which leaves the host
   stuck on v1.

9. **Bug: switching autostart off ends the agents on the server the service
   started** (`NoSwapUnderWork`, `fixed-svclocal`, `fixed-svcremote`, at `b1e24dfde`).
   Path: the service starts the server at login (`ServiceStart`); an agent starts a turn;
   the person turns off "Start servers at login" in Settings → Servers (servers.rs:280).
   `set_autostart` runs `apply_autostart`, and `Autostart::remove` runs
   `systemctl --user disable --now` (#493) or `launchctl bootout` (#480), which stops the
   running server. Its agents end mid-turn; nothing checks `idle_for_swap` and the switch
   names no such effect ("Your servers start when Hyprlayer opens."). On a host the remote
   off script does the same. The stop was added on purpose, so that no loaded unit or job
   outlives its deleted launcher (`Autostart::apply`'s doc comment), but no evidence says
   ending agents was meant: #418 (84e4e2731), which added the service, said switching it
   off leaves the running server alone. Brought in by a7f2de1c4 (#480, `launchctl bootout`
   here and on a host) and 8cbeec89d (#493, `systemctl --user disable --now` here and on a
   host). The path (`fixed-svclocal`): `Reboot`, `ServiceStart` (the service's server is
   up), `StartWork` (an agent mid-turn), `ServiceOff` (the server is down, `killed_work`).
   With `service_off_stops: false` the rule passes again, and guarding the stop with `!work`
   puts every verdict back where `expected.txt` had it before. **Fixed:** `service_off_only_when_idle`.
   Removing the service never stops its server; the person's switch then asks it to stop
   through `shutdown_when_idle`, which refuses while an agent is in progress. Connected to a
   host, this machine's service is no longer touched. `mut-svcoffnow` keeps the old stop.

10. **Bug: Restart server can leave no server** (`NoDeadRestart`, `fixed-badnew`, `fixed-badremote`,
    `fixed-badserve`, `fixed-svcbadserve`, `fixed-svcbadremote`). Path: desktop A is connected to the older server, no update has written a swap record yet, and the
    person restarts it from Settings. `StopFor::Restart` ran no preflight and wrote no record.
    **Fixed (#727):** restarting an outdated server (except a same-version dev rebuild where `release == SERVER_VERSION`) runs preflight (locally) and writes the same swap record an update writes (`Hosts::swap_server`).
11. **Bug: the same after a reboot or a crash** (`AlwaysComesBack`, the same configs and `fixed-toooldbad`). The older server went with
    no record written, A started only its own build, and every retry did the same.
    **Fixed (#727):** when `own` fails to serve with no record naming it (and no failed record already on disk), `start_own` writes a failed swap record naming the kept older server (including a kept `TooOld` server locally, before starting it so `connect_own` refuses it without looping) and points autostart at it; `ssh_relay_connect` writes the same remotely for `newest_older_usable` (`>= MIN_SERVER_VERSION` only, so `fixed-remotetoooldbad` does not fall back to `TooOld`), points remote autostart at it, and retries once. If the fallback also fails to serve, the synthesized record is removed (if still ours) and autostart points back.
12. **Bug: a host update recorded without the version it replaces** (`NoDeadSwap` and `AlwaysComesBack`, `fixed-badremote`, `fixed-svcbadremote`). Path:
    the auto-update finds the host idle (update.rs:223); the host reboots or the server dies and comes back; A sees the
    connection end before the check returns. `swap_server` goes on without a live connection, and `link.release` is
    then empty (hosts mod.rs:334, 1061), so `provision::update` stops the server with a record whose `replaced` is
    empty (provision.rs:264–273). The target does not serve and `swap_record::start` has nothing to go back to.
    **Fixed (#732):** `hyprlayer-server status` prints the running server's `version` from `Control::Hello`, and `provision::stop_script` reads that live version on the host before writing `$r/swap` (falling back to the caller's version or `newest_older_usable` when `status` reports none, and never setting `replaced == target`). `ssh_relay_connect` also falls back to `newest_older_usable` if an existing record names `target == own` with no usable `replaced`.

Findings 10–12 are all fixed.

`OneServer` and `AttachedIsLive` hold in the code; `mut-nolock` and `mut-relay` show each
failing without the mechanism that keeps it.

## How the model maps to the code

The names are the variants of `Action` and `DesktopStep`; `(c)` marks a step of one desktop. A stop is `stop_for`.
`record` is the swap record (`SwapRecord`), and `launcher` the version the service starts.

| Model action | Code |
|---|---|
| `Check(c)` | the poll's `tick` (update.rs:187) and `update_when_idle`'s probe (update.rs:223): `connected_idle` (update.rs:87), `idle_for_swap` (models swap.rs:24), outdated per `is_outdated`; `may_update` declines (update.rs:239, 251) |
| `Swap(c)` | `swap_server` (mod.rs:873) → `stop_server` (mod.rs:1003): `stop_local` (mod.rs:1116) runs the preflight, writes the record and calls `shutdown_when_idle`; or `provision::update` (provision.rs:248), whose `stop_script` (provision.rs:158) reads the running server's version from `status` (falling back to caller/installed `newest_older_usable`), writes the record and runs `stop --if-idle`. A refused stop restores the record and retries after `BUSY_RETRY` |
| `ConfirmedUpdate(c)` | the dialog's or bar's update after its confirm (layer.rs:595), offered only over an outdated server (menu.rs:30). It runs the preflight and writes the record like `Swap`, and stops whatever runs |
| `Restart(c)` | Settings' Restart server under its warning (storage.rs:415): on an outdated server (except a same-version dev rebuild where `release == SERVER_VERSION`), runs preflight (locally) and writes the same swap record as an update (`StopFor::Update { when_idle: false, running }`); otherwise plain `StopFor::Restart` with no record |
| `stop_for` | `Control::Shutdown` (server lib.rs:1095) or `hyprlayer-server stop`: `SocketServer::run` ends and drops every connection (lib.rs:640–668); the runtime then shuts down holding the profile lock |
| `ServerExits` | that process freeing the profile lock: `Runtime::release_profile` after `HyprlayerRuntime::shutdown`, whose teardown is held to `TEARDOWN_BUDGET` (runtime/shutdown.rs), before it finishes the runs its stop let go on |
| `LingerEnds` | a stopped server's run in a repo ending: it finished, or met its own timeout. A thoughts sync that is only waiting on its remote ends at the stop's window, one mid-write runs to its timeout (`Exec::writing_while`) |
| `StartGit`, `GitResumes`, `EndGit` | the running server's run in one repo: `Exec::in_repo`, which waits first while an older server holds a run there. That wait outlasts any of their timeouts, so it ends only once they have. A run still waiting belongs to a request the stop ends, so it never starts |
| `StartWork`, `EndWork`, `StartShell`, `EndShell` | agents start and finish on their own: another desktop's message, a goal's next turn, a hook. Scripts and plain shells run in a PTY |
| `Ended(c)` | `Msg::Ended` (connection.rs:452) |
| `RetryElapses(c)` | `auto.retry_after` passing (`RETRY`, update.rs:27) |
| `Attach(c)` | `supervisor::connect` onto a listening server; `reconnected` (mod.rs:397) toasts per `Swap::landed` (mod.rs:89); on this machine `keep_own_server` (supervisor.rs:1319) keeps a server of the desktop's own build |
| `ReplaceTooOld(c)` | `replace_own_server` from `connect_own` (supervisor.rs:287), declined by `replacement` once `own_update_failed` |
| `Reboot` | the host restarting: every process ends, and the service is due to start its server |
| `Crash` | the server dying on a signal; the service restarts it if it started it |
| `ServiceOff` | the person switching "Start servers at login" off: `Autostart::remove`, or a host's `autostart::remote::script(false)`, run from `apply_autostart`. Bounded to once; switching it back on is not modeled |
| `ServiceStart` | systemd, launchd or the scheduled task running the launcher: the binary in `server-autostart/target`. One that loses the profile lock exits 1 and is not restarted |
| `Spawn(c)` | `connect_or_spawn` → `spawn_and_connect` → `start_own` of `server_to_start`, or a relay at the version `ssh_relay_connect` picks; a target that exited or could not be run is marked failed (or, when `own` fails with no record naming it, recorded failed against the kept older server locally or `newest_older_usable` remotely, with autostart pointed at the fallback) and the fallback starts in its place; `runtime_in_use` retries: the desktop's spawn, and the relay's `start_server` (relay.rs) |
| `SlowSpawn(c)` | a start whose listen wait expires while the server is still booting or waiting on the profile lock (`runtime_in_use`): remotely (`remote_did_not_start` false) and locally without a record naming the target (`Spawned::TimedOut`), it leaves the server alive with no failed record, no fallback and no launcher change |
| `ServerListens` | a slow-starting server finishes booting and binds its socket |

## What it leaves out

- Versions are releases. Dev builds (`+dev.<commits>.<sha>`, `Fit::OtherBuild`) are not
  auto-updated (`is_release_pair`, update.rs:58), but `replaces_own_build`
  (supervisor.rs:358) replaces another dev build of the app's own version on every
  connect. Two dev desktops with incomparable builds may replace each other in the same
  loop as finding 2. Its `sibling` hash check only stops a desktop from replacing
  the build it would start itself.
- A server that takes the connection and never answers (`unresponsive`, supervisor.rs) is not
  modeled: the desktop is `Blocked` and names a restart or a kill, and no spawn gets past the
  profile lock it holds. A server dropping a connection before its hello is retried
  (`connect_local`), which the model's one-step `Attach` already assumes.
- `ServiceOff` runs once and the service never comes back on. On Windows the deleted task's
  `start.cmd` keeps running, so it can still restart a crashed server; the model keeps
  `Crash`'s restart for that case (`service_off_stops: false`).
- The idle read is modeled as one snapshot. It is really three RPCs joined
  (update.rs:90), which adds another, smaller gap of the same kind as finding 1.
- The terminal agents an update resumes (`hold_agents`, `resume_swapped_agents`,
  supervisor.rs:1119) and the `SETTLE` timeout are not modeled. They change what the
  tabs show, not which server runs.
- A host's refused-server path (`Probe::Refused`) is modeled as the connected one; it
  reads the same idle signals over a fresh relay.
- The model takes every recorded target as reachable. In the code an older desktop
  starts its own build when the target's binary is gone (`server_to_start` checks the
  path, a host its version slots); `may_update` then keeps the newer desktop from
  replacing it again, but that path is not modeled.
- The kept copy is one version, taken at `Init` as the server running there: the desktop
  that ran before the app update attached to its own server and kept it. A server started
  by a desktop from before `kept_server` has no copy, so the first update to this code
  rolls back only as far as the preflight reaches.
- A target that migrated the database before failing leaves a schema the replaced build
  may refuse; the model takes every rollback as able to serve. In the code, when a no-record
  fallback also fails to serve (e.g. a full disk or corrupt database), the synthesized swap
  record is removed (if still ours) and autostart is pointed back so the profile is not pinned
  to the older server once the environment recovers.
- The request gate is modeled as atomic. In the code, a request already inside the
  server when the gate closes gets `DRAIN` (1 s) to finish; if it doesn't, the stop is
  refused as busy.
- The launcher is re-pointed just after each record write, not atomically with it. A crash
  between the two is not modeled; the launcher then still names the server that was running.
- A refused stop puts the launcher back on the kept copy of the server that keeps running;
  with no kept copy it takes `server_to_start`'s choice, which can be the desktop's own,
  newer build. The model keeps it on the running version.
- A service that starts a target that cannot serve does not mark it failed; the desktop does
  when it next finds no server. The model has the desktop roll back the same way.
- A host's launcher names a version slot, which never moves. `stop_script` points it at the
  target with the record and puts it back with the record when the stop is refused;
  `mark_failed_script` points it at the replaced version. A host without lingering starts
  its service at the person's login, not at boot; the model's `Reboot` is that start.
- Time. A spawn that finds the profile in use is retried for a while, not forever: a released desktop
  spawns 5 times 1 s apart once the socket goes, the relay for 30 s, and a relay from before
  `start_server` not at all. The model takes every stop as freeing the lock within those. The code keeps
  that by holding a stopping server's teardown to about 3.5 s (`TEARDOWN_BUDGET` for its tasks and goal
  runners and, beside them, up to `STOP_LANDS` for a chat's stop to be stored and then the child notices;
  then at least `APP_SERVER_FLOOR` for codex app-servers and `DECLINE_FLOOR` for unread messages), and the
  server logs the time
  from unbinding to the release, with a warning past 4 s. A relay older than this server can still lose
  a restart; `relay_restart_while_lock_held` shows the current relay does not.
- Bounds: two versions the apps ship and one too old, at most two desktops, two auto-update stops, one confirmed
  update or restart, one reboot and one crash.

## Staying in sync

A change to any of these files since the sync commit may move the model:

```sh
cargo xtask verify diff server-switch-over 49f66af266b42c1e08985eb88a2994e3e8208c75
```

## When a change is intended

1. Change the matching action and the tables above.
2. Break the fixed design on purpose: for example, set `spawn_takes_lock: false` in a
   `fixed-*` config or drop the `is_idle` guard from `check`. Then check that `check.sh`
   reports the break, and undo it.
3. Run `check.sh`, and update `expected.txt` only for verdicts the change meant to move.
4. Move the sync commit forward only after confirming the model still describes the code
   at the new commit.

Last confirmed against: `49f66af266b42c1e08985eb88a2994e3e8208c75`.
