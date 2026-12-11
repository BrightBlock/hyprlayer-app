---
name: verify-server-switch-over
description: Model-check, with TLA+, how a desktop updates, restarts and replaces a hyprlayer server on this machine or on a remote host over ssh, so that a swap never ends an agent nobody agreed to end, never loops, and always leaves one server running that the desktop really talks to. Use before merging any change to the GPUI desktop's features/hosts (mod.rs's swap_server, stop_server, settled, reconnected; update.rs's is_idle, tick, update_when_idle, hold_agents), hyprlayer-client's supervisor.rs (connect, connect_or_spawn, spawn_and_connect, replace_own_server, evict_and_respawn, own_server, is_outdated, outdated_host_activity) or provision.rs (update, stop_script, usable_version), server_version.rs's fit, the server's relay.rs, or lib.rs's Shutdown handling, handshake and SocketServer::run. Also use whenever a server update ends an agent, a server keeps updating itself, a desktop says "Server updated" over an old server, or no server comes back after an update.
---

# Verify server switch-over

A desktop replaces the server it is attached to in three ways: the auto-update, which
stops an older release server once it reads no agent in progress
(`features/hosts/update.rs`); an update or restart the person confirms
(`features/hosts/mod.rs` `swap_server`); and the connect path, which replaces a server
this app cannot use (`hyprlayer-client/src/supervisor.rs`). Stopping a server drops
every connection, and whichever desktop reconnects first starts the next server:
`spawn_and_connect` on this machine, the relay's `spawn_detached` on a host.

`ServerSwap.tla` models one host, its server and up to two desktops that ship
different server versions. Agents and shells start and end whenever the server is up.
Each `ServerSwap-<config>.cfg` sets where the host is and which design runs:

| Config | What it is |
|---|---|
| `shipped-local`, `shipped-remote` | The code at the sync commit, on this machine's own profile and on a host over ssh: a v2 desktop and a v1 desktop, a v1 server. |
| `shipped-badnew` | The code with one v2 desktop whose server binary cannot start. |
| `shipped-tooold` | The code's connect path on a server below `MIN_SERVER_VERSION`, with the auto-update's race fixed so only the connect path shows. |
| `fixed-local`, `fixed-remote`, `fixed-badnew` | The fixes below, all on. Every rule passes. |
| `mut-nolock`, `mut-relay` | `fixed` with the profile lock or the relay's hang-up removed, so `OneServer` and `AttachedIsLive`, which the code keeps, are shown able to fail. |

The design constants, `FALSE` in the shipped code except the last two:

| Constant | When `TRUE` |
|---|---|
| `AtomicIdleStop` | The server refuses an update's stop while an agent is in progress (no such check exists: `Control::Shutdown` stops at once, server `lib.rs:1026`). |
| `IdleCountsShells` | A running script or plain shell holds an update too. |
| `SpawnNewest` | An update records the version it installs before it stops the server, and a desktop that finds no server starts the newest one recorded, not its own. |
| `Rollback` | A replacement that cannot start brings back the version it replaced. |
| `ToastChecksVersion` | "Server updated" is shown only when the server that answers is at least this desktop's version. |
| `SpawnTakesLock` | A new server cannot start while a stopping one still holds the profile lock (`runtime_in_use`, supervisor.rs:1290). |
| `ConnClosesOnStop` | A stopped server hangs up its connections (`SocketServer::run`, server lib.rs:615) and the relay ends when either side does (relay.rs:65). |

## The rules

| Rule | In one sentence | The harm when it breaks |
|---|---|---|
| `NoSwapUnderWork` | A server is never stopped while an agent is in progress (a turn, a prompt, a starting agent, a running goal) unless the person confirmed. | An agent is cut off mid-turn by an update nobody asked for. |
| `NoSwapUnderPtys` | The same, counting running scripts and plain shells. | A build or test run in a terminal dies with the update. |
| `NoEvictLoop` | Each auto-update moves the host to a newer server, so with two versions there is at most one. | The server, and every agent on it, is restarted every 30 minutes for as long as two desktops disagree. |
| `OneServer` | Never two servers for one profile, at any crash or stop point. | Two runtimes write one database. |
| `NoDeadSwap` | A swap whose replacement cannot start still leaves a server running. | The host has no server until someone repairs it by hand. |
| `AttachedIsLive` | A desktop that shows itself connected is connected to the server that runs, at the version it shows. | The desktop shows a dead server as live and its actions go nowhere. |
| `HonestToast` | "Server updated" is said only over a server at least as new as this desktop's. | The toast says the update worked while the outdated server still runs. |
| `TypeOK` | The variables stay in their domains. | None. It only guards the model. |

## Run it

```sh
.claude/skills/verify-server-switch-over/check.sh
```

It runs TLC through [`tlc.sh`](../tlc.sh) on the Linux test host (`HL_LINUX_HOST`) by
default. `TLC_HOST=local` runs it on this machine, and `TLC_HOST=<host>` runs it elsewhere. On a shared
host, pass smaller `TLC_WORKERS` and `TLC_HEAP`; 8 workers and 4g are plenty. Run only one TLC job per
host: check `pgrep -af tla2tools` there first. It checks each rule of each config
separately, prints `<PASS|FAIL> <config> <rule>`, compares the result with `expected.txt`
and exits non-zero on any difference. The whole run takes about 40 s. Logs go to a fresh
directory under `~/.cache/hyprlayer/`, never `/tmp`; `OUT=dir` picks it.

Read every result that fails, or that differs from `expected.txt`, with the pstack
`/statechart` skill and `statechart-view.ts`: it turns the trace into the shortest
path in plain words.

`expected.txt` has the findings below as `FAIL shipped-*` lines. A fix moves its line
to `PASS`; update `expected.txt` in the same change, and flip the matching design
constant in the `shipped-*` configs. Each `fixed-*` and `mut-*` line must stay as it is.

## Findings at the sync commit

Each is a counterexample TLC found, replayed against the code.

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
2. **Bug: an older desktop restarts its own server, and the newer one evicts it again,
   every 30 minutes** (`NoEvictLoop`, `shipped-local`, `shipped-remote`). Path: desktop
   A (v2) updates the v1 server. Desktop B (v1) reconnects first and starts its own
   build: `spawn_and_connect` runs `own_server()`, which is B's bundled server
   (supervisor.rs:1033, 1242). On a host, B's relay is its own version's path
   (`usable_version`, provision.rs:283) and spawns itself (relay.rs:43). A attaches,
   reads `Fit::Older` as outdated (supervisor.rs:236), and once `retry_after` passes
   (mod.rs:757, `RETRY` update.rs:25) it updates again. The handshake stops this loop
   between protocol versions (server lib.rs:751) but nothing stops it between release
   versions. Two desktops at different versions on one profile (the Tauri app beside the
   GPUI one) or on one host (two machines) are enough. An old desktop against a newer
   server settles: it reads `Fit::Current` (server_version.rs:72) and never updates.
3. **Bug: "Server updated" is toasted on any reconnect** (`HonestToast`). `announce` is
   set when the swap starts (mod.rs:756) and emitted on the next `Notice::Connected`
   (`reconnected`, mod.rs:327), whatever version answered. In finding 2's path, A says
   "Server updated" over the v1 server that B restarted.
4. **Bug (design gap): nothing rolls back a replacement that cannot start**
   (`NoDeadSwap`, `shipped-badnew`). Once the old server is stopped, a new binary that
   exits at start leaves the host with no server: locally `spawn_and_connect` reports
   `Blocked` (supervisor.rs:1300) and the pacer retries the same binary. On a host the
   relay fails (relay.rs:53). No path starts the replaced version again.
5. **Expected (by design), for the Lead to confirm: scripts and plain shells do not
   hold an update** (`NoSwapUnderPtys`). `is_idle` (update.rs:74) leaves them out on
   purpose, but they end with the server's PTYs. The server's `stop --when-idle`
   counts running scripts (lib.rs:482), so the two idle checks disagree.
6. **Expected (by design): the connect path replaces an unusable server without looking
   at its work** (`shipped-tooold`). Below `MIN_SERVER_VERSION`, `connect` runs
   `replace_own_server` (supervisor.rs:137, 1414). On an older protocol it runs
   `evict_and_respawn` (supervisor.rs:381, 1436), documented as "Ends every live
   session on the profile". Only this machine's own profile is affected: a host refuses
   instead (supervisor.rs:580) and goes through the idle-checked update.

`OneServer` and `AttachedIsLive` hold in the code; `mut-*` shows each failing without
the mechanism that keeps it.

## How the model maps to the code

| Model action | Code |
|---|---|
| `Check(c)` | the poll's `tick` (update.rs:188) and `update_when_idle`'s probe (update.rs:222): `connected_idle` (update.rs:106), `is_idle` (update.rs:75), outdated per `is_outdated` (supervisor.rs:234) |
| `Swap(c)` | `swap_server` (mod.rs:734) → `stop_server` (mod.rs:845): `request_shutdown` over the desktop's connection (mod.rs:856), or `provision::update` (provision.rs:163) whose `stop_script` treats a host with nothing running as success (provision.rs:151) |
| `Confirmed(c)` | the dialog's or bar's update after its confirm (layer.rs:540), or Settings' Restart server under its warning (storage.rs:375) |
| `StopServer` | `Control::Shutdown` (server lib.rs:1026) or `hyprlayer-server stop`: `SocketServer::run` ends and drops every connection (lib.rs:591–619); the runtime then shuts down holding the profile lock |
| `ServerExits` | that process exiting, which frees the lock |
| `Ended(c)` | `Msg::Ended` (connection.rs:419) |
| `RetryElapses(c)` | `auto.retry_after` passing (`RETRY`, update.rs:25) |
| `Attach(c)` | `supervisor::connect` (supervisor.rs:126) onto a listening server; `reconnected` (mod.rs:327) toasts `announce` |
| `ReplaceTooOld(c)` | `replace_own_server` (supervisor.rs:1414) from `connect` (supervisor.rs:137) |
| `Spawn(c)` | `connect_or_spawn` → `spawn_and_connect` (supervisor.rs:374, 1237) of `own_server()` (supervisor.rs:1033), or the relay's spawn (relay.rs:41); `runtime_in_use` retries (supervisor.rs:1290) |

## What it leaves out

- Versions are releases. Dev builds (`+dev.<commits>.<sha>`, `Fit::OtherBuild`) are not
  auto-updated (`is_release_pair`, update.rs:53), but `replaces_own_build`
  (supervisor.rs:247) replaces another dev build of the app's own version on every
  connect. Two dev desktops with incomparable builds may replace each other in the same
  loop as finding 2. Its `sibling` hash check only stops a desktop from replacing
  the build it would start itself.
- The idle read is modeled as one snapshot. It is really three RPCs joined
  (update.rs:109), which adds another, smaller gap of the same kind as finding 1.
- The terminal agents an update resumes (`hold_agents`, `resume_swapped_agents`,
  supervisor.rs:949) and the `SETTLE` timeout are not modeled. They change what the
  tabs show, not which server runs.
- A host's refused-server path (`Probe::Refused`) is modeled as the connected one; it
  reads the same idle signals over a fresh relay.
- `SpawnNewest` and `Rollback` are model sketches, not designs. On this machine an older
  desktop has no copy of a newer server binary, so the real fix may instead be that an
  older desktop does not start a server once a newer one was recorded. With `Rollback`
  on and a bad new version, the desktop updates again after `RETRY` and loops. A real
  rollback must also stop retrying that version.
- Bounds: two versions, at most two desktops, two auto-update stops and one confirmed
  stop.

## When a change is intended

1. Change the matching action and the tables above.
2. Break the fixed design on purpose: for example, set `SpawnTakesLock = FALSE` in a
   `fixed-*` config or drop the `Idle` guard from `Check`. Then check that `check.sh`
   reports the break, and undo it.
3. Run `check.sh`, and update `expected.txt` only for verdicts the change meant to move.
4. Move the sync commit forward only after confirming the model still describes the code
   at the new commit.

Last confirmed against: `9af814875`.
