----------------------------- MODULE ServerSwap -----------------------------
(***************************************************************************)
(* One host's hyprlayer-server (this machine's own profile, or a remote    *)
(* host over ssh) and the desktops attached to it, each shipping a server  *)
(* version. A desktop whose server is older updates it when it finds no    *)
(* agent in progress (hosts/update.rs), or when the person confirms an     *)
(* update or a restart (hosts/mod.rs swap_server). Stopping a server drops *)
(* every connection; whichever desktop reconnects first starts the next    *)
(* server (supervisor.rs connect_or_spawn, relay.rs run).                  *)
(***************************************************************************)
EXTENDS Naturals

CONSTANTS
    A, B, Clients,
    VerA, VerB,         \* the server version each desktop ships (SERVER_VERSION)
    InitVer,            \* the server running at the start
    MinVer,             \* MIN_SERVER_VERSION
    BadVer,             \* a version whose binary cannot serve; 0 for none
    BadPassesVersion,   \* TRUE: that binary answers --version, then fails to serve
    Remote,             \* TRUE: a host over ssh; FALSE: this machine's own profile
    \* The design. The shipped code is FALSE for the first five, TRUE for the last two;
    \* the fixed design is TRUE for all but IdleCountsShells (the user's call).
    AtomicIdleStop,     \* the server refuses an update's stop while an agent is in progress
    IdleCountsShells,   \* a script or plain shell holds an update too
    SpawnNewest,        \* a desktop that finds no server starts the newest version installed here, not its own
    Rollback,           \* a replacement that cannot start brings back the version it replaced, is not
                        \* tried again, and on this machine is run with --version before the stop
    KeepReplaced,       \* this machine keeps a copy of its server for the rollback (kept_server.rs)
    ToastChecksVersion, \* "Server updated" only when the server that answered is the new one
    SpawnTakesLock,     \* mutation FALSE: a server starts while the old one still holds the profile lock
    ConnClosesOnStop,   \* mutation FALSE: a stopped server leaves its connections open
    \* The service manager (autostart.rs): a systemd user unit, a LaunchAgent or a login start.
    Service,            \* TRUE: the host starts its server at boot, and again after a crash of one it started
    SvcRestartsCleanExit, \* mutation TRUE: it also restarts a server that stopped cleanly, as a swap stops it
    SvcFollowsSwap,     \* TRUE: its launcher is re-pointed with every swap record write, so it starts
                        \* what server_to_start would; FALSE: only when a desktop keeps the server it runs
    SvcOffStops,        \* TRUE: switching "Start servers at login" off stops the server the service
                        \* started (systemctl disable --now, launchctl bootout); FALSE: it keeps running
    OffStopsIfIdle,     \* TRUE: that stop goes through the server's idle check (shutdown_when_idle)
                        \* and is refused while an agent is in progress
    \* A stopped server's runs (process/finish.rs). Shipped: FALSE for both.
    FreesLockFirst,     \* TRUE: a stopped server frees the profile lock (release_profile) while a git it
                        \* started in a worktree still runs; FALSE: that git ends before the lock frees
    OutwaitsStoppedGit  \* TRUE: a git that finds index.lock held while a stopped server still finishes
                        \* (.finishing.lock) waits for it, then runs again (Exec::outwaits_stopped_git)

AppVer(c) == IF c = A THEN VerA ELSE VerB
Max(x, y) == IF x > y THEN x ELSE y

VARIABLES
    srv,         \* "up" or "down": the server that holds the socket
    srvVer,      \* the version it runs
    stopping,    \* servers asked to stop that still hold the profile lock
    newest,      \* the newest version installed here: run, or put in place by an update before its stop
    replaced,    \* the version the last stop replaced; 0 before any
    failed,      \* the swap record's target that failed to start; 0 for none
    kept,        \* the version kept_server holds on this machine; 0 for none
    work,        \* an agent in progress: a turn, a prompt, a starting agent, a running goal
    shell,       \* a script or a plain shell in a PTY
    conn,        \* per desktop: "none", "attached", or "closed" (hung up, Ended not yet read)
    ver,         \* per desktop: the version the server it attached to reported
    phase,       \* per desktop: "idle", or "checked" (found idle, swap not yet run)
    held,        \* per desktop: auto.retry_after has not passed
    announce,    \* per desktop: the "Server updated" toast waits for the reconnect
    updates,     \* stops an auto-update made
    restarts,    \* stops a person confirmed
    killedWork,  \* ghost: a stop nobody confirmed ended an agent in progress
    killedShell, \* ghost: a stop nobody confirmed ended a script or shell
    badToast,    \* ghost: "Server updated" announced over a server older than this desktop's
    deadEnd,     \* ghost: a replacement failed to start and nothing brought a server back
    reverted,    \* ghost: a server started older than the update's target, which had not failed
    unit,        \* with ~SvcFollowsSwap, the version the service's launcher points at
    svcRan,      \* the running server is one the service started
    svcStart,    \* the service is about to start its server: at boot, or after a crash it restarts
    boots,       \* reboots of the host
    crashes,     \* crashes of its server
    svcOff,      \* the person switched the service off: it is removed and starts nothing again
    git,         \* the running server's git that writes a worktree: "none", "running", or "waiting"
                 \* (it found index.lock held and waits for a stopped server's git)
    lingering,   \* stopped servers that freed the profile lock and still run a git in that worktree
    clash        \* ghost: a git failed on an index.lock a stopped server's git still held

srvVars   == <<srv, srvVer, stopping, newest, replaced, failed, kept>>
envVars   == <<work, shell>>
cliVars   == <<conn, ver, phase, held, announce>>
cntVars   == <<updates, restarts>>
ghostVars == <<killedWork, killedShell, badToast, deadEnd, reverted>>
svcVars   == <<unit, svcRan, svcStart, boots, crashes, svcOff>>
gitVars   == <<git, lingering, clash>>
vars      == <<srvVars, envVars, cliVars, cntVars, ghostVars, svcVars, gitVars>>

Versions == {0, InitVer, VerA, VerB}

Init ==
    /\ srv = "up" /\ srvVer = InitVer /\ stopping = 0
    /\ newest = InitVer /\ replaced = 0 /\ failed = 0
    \* The desktop that ran before the update attached to its own server and kept it.
    /\ kept = IF KeepReplaced /\ ~Remote THEN InitVer ELSE 0
    /\ work = FALSE /\ shell = FALSE
    /\ conn = [c \in Clients |-> "none"]
    /\ ver = [c \in Clients |-> 0]
    /\ phase = [c \in Clients |-> "idle"]
    /\ held = [c \in Clients |-> FALSE]
    /\ announce = [c \in Clients |-> FALSE]
    /\ updates = 0 /\ restarts = 0
    /\ killedWork = FALSE /\ killedShell = FALSE
    /\ badToast = FALSE /\ deadEnd = FALSE /\ reverted = FALSE
    /\ unit = InitVer /\ svcRan = FALSE /\ svcStart = FALSE /\ boots = 0 /\ crashes = 0
    /\ svcOff = FALSE
    /\ git = "none" /\ lingering = 0 /\ clash = FALSE

(* is_idle, update.rs:75: no session working, starting or asking, no terminal *)
(* agent at work, no running goal. Scripts and plain shells do not count.    *)
Idle == ~work /\ (~IdleCountsShells \/ ~shell)

(* Agents start and finish on their own: another desktop's message, a goal's *)
(* next turn, a hook.                                                        *)
StartWork == srv = "up" /\ ~work /\ work' = TRUE
             /\ UNCHANGED <<srvVars, shell, cliVars, cntVars, ghostVars, svcVars, gitVars>>
EndWork   == work /\ work' = FALSE
             /\ UNCHANGED <<srvVars, shell, cliVars, cntVars, ghostVars, svcVars, gitVars>>
StartShell == srv = "up" /\ ~shell /\ shell' = TRUE
              /\ UNCHANGED <<srvVars, work, cliVars, cntVars, ghostVars, svcVars, gitVars>>
EndShell   == shell /\ shell' = FALSE
              /\ UNCHANGED <<srvVars, work, cliVars, cntVars, ghostVars, svcVars, gitVars>>

(* A stop's git in a worktree: with FreesLockFirst it runs on in the stopped        *)
(* process after the lock frees; otherwise it ends before the lock does.             *)
StopGit ==
    /\ lingering' = IF FreesLockFirst /\ git # "none" THEN lingering + 1 ELSE lingering
    /\ git' = "none"
    /\ UNCHANGED clash

(* Control::Shutdown (server lib.rs:1026) or stop_script's `stop` (provision.rs:151): *)
(* the accept loop ends and every connection is dropped (SocketServer::run); the    *)
(* runtime shuts down and frees the profile lock (ServerExits). With FreesLockFirst  *)
(* the process goes on until the runs its stop let go on end (LingerEnds).          *)
StopServer(confirmed) ==
    /\ srv' = "down"
    /\ StopGit
    /\ stopping' = stopping + 1
    /\ replaced' = srvVer
    /\ killedWork' = (killedWork \/ (work /\ ~confirmed))
    /\ killedShell' = (killedShell \/ (shell /\ ~confirmed))
    /\ work' = FALSE /\ shell' = FALSE
    /\ conn' = [d \in Clients |->
                  IF conn[d] = "attached" /\ ConnClosesOnStop THEN "closed" ELSE conn[d]]
    \* A clean exit: a service restarts it only if it restarts every exit.
    /\ svcStart' = (svcStart \/ (Service /\ svcRan /\ SvcRestartsCleanExit))
    /\ svcRan' = FALSE
    /\ UNCHANGED <<srvVer, failed, kept, unit, boots, crashes, svcOff, reverted>>

ServerExits == stopping > 0 /\ stopping' = stopping - 1
               /\ UNCHANGED <<srv, srvVer, newest, replaced, failed, kept, envVars, cliVars, cntVars,
                              ghostVars, svcVars, gitVars>>

(* A stopped server's git ends: it finished, or met its own timeout. *)
LingerEnds == lingering > 0 /\ lingering' = lingering - 1
              /\ UNCHANGED <<srvVars, envVars, cliVars, cntVars, ghostVars, svcVars, git, clash>>

(* The running server starts a git that writes the worktree: an update from base, *)
(* a commit, a checkout. While a stopped server's git holds index.lock it fails,   *)
(* or with OutwaitsStoppedGit waits for that git.                                  *)
StartGit ==
    /\ srv = "up" /\ git = "none"
    /\ IF lingering = 0 THEN git' = "running" /\ UNCHANGED clash
       ELSE IF OutwaitsStoppedGit THEN git' = "waiting" /\ UNCHANGED clash
       ELSE clash' = TRUE /\ UNCHANGED git
    /\ UNCHANGED <<srvVars, envVars, cliVars, cntVars, ghostVars, svcVars, lingering>>

(* The stopped server's git let go: the waiting one runs again. *)
GitResumes == git = "waiting" /\ lingering = 0 /\ git' = "running"
              /\ UNCHANGED <<srvVars, envVars, cliVars, cntVars, ghostVars, svcVars, lingering, clash>>

EndGit == git = "running" /\ git' = "none"
          /\ UNCHANGED <<srvVars, envVars, cliVars, cntVars, ghostVars, svcVars, lingering, clash>>

(* The auto-update poll's tick and update_when_idle's probe (update.rs:188, 222, *)
(* connected_idle 106): an outdated release server, read as idle. With Rollback *)
(* it declines a target the swap record marks failed (swap_record::may_update).  *)
Check(c) ==
    /\ conn[c] = "attached" /\ phase[c] = "idle" /\ ~held[c]
    /\ ver[c] < AppVer(c)
    /\ ~(Rollback /\ failed = AppVer(c))
    \* may_update's other half: an update to this version already replaced the one running.
    /\ ~(Rollback /\ newest = AppVer(c) /\ replaced = ver[c])
    /\ Idle
    /\ phase' = [phase EXCEPT ![c] = "checked"]
    /\ UNCHANGED <<srvVars, envVars, conn, ver, held, announce, cntVars, ghostVars, svcVars, gitVars>>

(* On this machine, with Rollback, an update first runs its own server with      *)
(* --version (preflight_local_swap) and stops nothing when it can't, recording   *)
(* it failed. A build that answers --version and then fails to serve passes.     *)
CannotRun(c) == Rollback /\ ~Remote /\ AppVer(c) = BadVer /\ ~BadPassesVersion

(* swap_server (mod.rs:734) with the agents the probe listed, then stop_server   *)
(* (mod.rs:845): request_shutdown over this desktop's connection, or a host's    *)
(* provision::update, whose stop_script stops whatever runs there and calls a    *)
(* host with nothing running a success. retry_after is set first (mod.rs:757).   *)
Swap(c) ==
    /\ phase[c] = "checked"
    /\ phase' = [phase EXCEPT ![c] = "idle"]
    /\ held' = [held EXCEPT ![c] = TRUE]
    /\ IF (Remote \/ conn[c] = "attached") /\ srv = "up" /\ (~AtomicIdleStop \/ Idle)
          /\ ~CannotRun(c)
       THEN /\ StopServer(FALSE)
            /\ newest' = Max(newest, AppVer(c))
            /\ updates' = updates + 1
            /\ announce' = [announce EXCEPT ![c] = TRUE]
            /\ UNCHANGED <<ver, restarts, badToast, deadEnd>>
       ELSE /\ announce' = [announce EXCEPT ![c] = announce[c] \/ (Remote /\ srv = "down")]
            /\ failed' = IF CannotRun(c) THEN AppVer(c) ELSE failed
            /\ UNCHANGED <<srv, srvVer, stopping, newest, replaced, kept, envVars, conn, ver, cntVars,
                           ghostVars, svcVars, gitVars>>

(* The dialog's or the bar's update after its confirm, or Settings' Restart     *)
(* server under its warning (layer.rs:540, storage.rs:375): the person agreed.  *)
Confirmed(c) ==
    /\ conn[c] = "attached" /\ phase[c] = "idle" /\ srv = "up" /\ ~CannotRun(c)
    /\ StopServer(TRUE)
    /\ newest' = Max(newest, AppVer(c))
    /\ restarts' = restarts + 1
    /\ held' = [held EXCEPT ![c] = TRUE]
    /\ announce' = [announce EXCEPT ![c] = TRUE]
    /\ UNCHANGED <<ver, phase, updates, badToast, deadEnd>>

(* Msg::Ended (connection.rs:419): the drop is read and the pacer starts. *)
Ended(c) ==
    /\ conn[c] = "closed"
    /\ conn' = [conn EXCEPT ![c] = "none"]
    /\ UNCHANGED <<srvVars, envVars, ver, phase, held, announce, cntVars, ghostVars, svcVars, gitVars>>

(* update::RETRY passes. *)
RetryElapses(c) ==
    /\ held[c]
    /\ held' = [held EXCEPT ![c] = FALSE]
    /\ UNCHANGED <<srvVars, envVars, conn, ver, phase, announce, cntVars, ghostVars, svcVars, gitVars>>

(* supervisor::connect onto a listening server (connection.rs:259 attempt).   *)
(* reconnected (mod.rs:327) toasts `announce` whatever version answered.       *)
(* On this machine, a server that is this desktop's own build is kept, and     *)
(* the version kept before it removed (connect_own's keep_own_server).         *)
Attach(c) ==
    /\ conn[c] = "none" /\ srv = "up" /\ srvVer >= MinVer
    /\ conn' = [conn EXCEPT ![c] = "attached"]
    /\ ver' = [ver EXCEPT ![c] = srvVer]
    /\ kept' = IF KeepReplaced /\ ~Remote /\ srvVer = AppVer(c) THEN srvVer ELSE kept
    \* Without SvcFollowsSwap the launcher moves only when a desktop keeps its own build.
    /\ unit' = IF Service /\ ~SvcFollowsSwap /\ srvVer = AppVer(c) THEN srvVer ELSE unit
    /\ badToast' = (badToast \/ (announce[c] /\ ~ToastChecksVersion /\ srvVer < AppVer(c)))
    /\ announce' = [announce EXCEPT ![c] = FALSE]
    /\ UNCHANGED <<srv, srvVer, stopping, newest, replaced, failed, envVars, phase, held, cntVars,
                   killedWork, killedShell, deadEnd, reverted, svcRan, svcStart, boots, crashes,
                   svcOff, gitVars>>

(* connect for Target::Own on a server below MIN_SERVER_VERSION (connect_own):     *)
(* replace_own_server stops it with no look at what runs. A host's relay refuses it *)
(* instead (ssh_relay_connect) and the auto-update reads it first. With             *)
(* KeepReplaced it records the swap first and declines once its target failed.      *)
ReplaceTooOld(c) ==
    /\ conn[c] = "none" /\ srv = "up" /\ srvVer < MinVer /\ ~Remote
    /\ ~(Rollback /\ KeepReplaced /\ failed = AppVer(c))
    /\ StopServer(FALSE)
    /\ newest' = IF KeepReplaced THEN Max(newest, AppVer(c)) ELSE newest
    /\ UNCHANGED <<ver, phase, held, announce, cntVars, badToast, deadEnd>>

(* A failed target's rollback starts the version it replaced: on a host, its      *)
(* version slot (ssh_relay_connect, swap_record::start); on this machine, a desktop *)
(* whose own build it is, or with KeepReplaced its kept copy (server_to_start).     *)
CanRollBack(c) ==
    /\ Rollback /\ replaced # 0 /\ replaced # BadVer
    /\ (Remote \/ replaced = AppVer(c) \/ (KeepReplaced /\ kept = replaced))

(* Starting v goes back past the update's target, which has not failed. *)
Reverts(v) == v < newest /\ ~(Rollback /\ failed = newest)

(* No server listening: connect_or_spawn's spawn_and_connect (supervisor.rs:1306) *)
(* or the relay's spawn_detached (relay.rs:43) starts this desktop's own build, or *)
(* with SpawnNewest the swap record's newer target. A target that fails is marked  *)
(* failed in the record, and with Rollback the version it replaced starts instead. *)
(* While a stopped server still holds the profile lock the new one exits with      *)
(* runtime_in_use and the spawn is retried.                                        *)
Spawn(c) ==
    /\ conn[c] = "none" /\ srv = "down"
    /\ stopping = 0 \/ ~SpawnTakesLock
    /\ LET v == IF SpawnNewest /\ ~(Rollback /\ failed = newest)
                THEN Max(AppVer(c), newest) ELSE AppVer(c)
       IN IF v # BadVer
          THEN /\ srv' = "up" /\ srvVer' = v /\ newest' = Max(newest, v)
               /\ reverted' = (reverted \/ Reverts(v))
               /\ UNCHANGED <<failed, deadEnd>>
          ELSE IF CanRollBack(c)
          THEN /\ srv' = "up" /\ srvVer' = replaced /\ failed' = v
               /\ reverted' = (reverted \/ (replaced < newest /\ v # newest))
               /\ UNCHANGED <<newest, deadEnd>>
          ELSE /\ failed' = IF Rollback THEN v ELSE failed
               \* A dead end only once no desktop here can bring the replaced version back.
               /\ deadEnd' = (deadEnd \/ (replaced # 0 /\ ~\E d \in Clients : CanRollBack(d)))
               /\ UNCHANGED <<srv, srvVer, newest, reverted>>
    /\ UNCHANGED <<stopping, replaced, kept, envVars, cliVars, cntVars, killedWork, killedShell, badToast,
                   svcVars, gitVars>>

(* What the service starts: its launcher's target. With SvcFollowsSwap the       *)
(* desktop re-points it with each swap record write, rollback and keep            *)
(* (autostart::point from record_swap, restore_local_swap, start_own and          *)
(* keep_own_server; on a host, stop_script and mark_failed_script): the target,   *)
(* or the version it replaced once that target failed.                            *)
UnitVer == IF ~SvcFollowsSwap THEN unit
           ELSE IF Rollback /\ failed = newest /\ replaced # 0 THEN replaced ELSE newest

(* The host restarts: every process ends (nobody's swap: no ghost), and the      *)
(* service is due to start its server (WantedBy=default.target, RunAtLoad, the   *)
(* Run key). Modeled only where a service is installed.                           *)
Reboot ==
    /\ Service
    /\ srv' = "down" /\ stopping' = 0
    /\ git' = "none" /\ lingering' = 0 /\ UNCHANGED clash
    /\ work' = FALSE /\ shell' = FALSE
    /\ conn' = [d \in Clients |-> IF conn[d] = "attached" THEN "closed" ELSE conn[d]]
    /\ svcRan' = FALSE /\ svcStart' = ~svcOff
    /\ boots' = boots + 1
    /\ UNCHANGED <<srvVer, newest, replaced, failed, kept, ver, phase, held, announce, cntVars,
                   ghostVars, unit, crashes, svcOff>>

(* The server dies on a signal. The service restarts it only if it started it    *)
(* (Restart=on-abnormal, KeepAlive Crashed).                                     *)
Crash ==
    /\ Service /\ srv = "up"
    /\ srv' = "down"
    /\ work' = FALSE /\ shell' = FALSE
    /\ conn' = [d \in Clients |-> IF conn[d] = "attached" THEN "closed" ELSE conn[d]]
    /\ svcStart' = (svcStart \/ svcRan) /\ svcRan' = FALSE
    /\ crashes' = crashes + 1
    /\ StopGit
    /\ UNCHANGED <<srvVer, stopping, newest, replaced, failed, kept, ver, phase, held, announce,
                   cntVars, ghostVars, unit, boots, svcOff>>

(* The service starts its launcher's target. While another server holds the      *)
(* profile lock the start exits with runtime_in_use, which no service restarts,  *)
(* and so does a binary that cannot serve: the desktop's rollback handles that    *)
(* one when it next finds no server.                                              *)
ServiceStart ==
    /\ svcStart
    /\ svcStart' = FALSE
    /\ IF srv = "down" /\ (stopping = 0 \/ ~SpawnTakesLock) /\ UnitVer \notin {0, BadVer}
       THEN /\ srv' = "up" /\ srvVer' = UnitVer /\ newest' = Max(newest, UnitVer)
            /\ svcRan' = TRUE
            /\ reverted' = (reverted \/ Reverts(UnitVer))
       ELSE UNCHANGED <<srv, srvVer, newest, svcRan, reverted>>
    /\ UNCHANGED <<stopping, replaced, failed, kept, envVars, cliVars, cntVars,
                   killedWork, killedShell, badToast, deadEnd, unit, boots, crashes, svcOff, gitVars>>

(* Settings' "Start servers at login" switched off (Hosts::set_autostart, then   *)
(* apply_autostart on every connect after): Autostart::remove on this machine,   *)
(* autostart::remote::script's off branch on a host. The service is removed, and *)
(* with SvcOffStops its running server is stopped with it: with OffStopsIfIdle   *)
(* only through shutdown_when_idle (stop_if_idle in hosts mod.rs), which refuses *)
(* while an agent is in progress and leaves the server running with nothing to  *)
(* start it again; without it outright (systemctl --user disable --now,          *)
(* launchctl bootout). The desktop then finds no server and spawns one. No swap  *)
(* record is written. Task Scheduler's /Delete leaves a running server alone.    *)
ServiceOff ==
    /\ Service /\ ~svcOff
    /\ svcOff' = TRUE /\ svcStart' = FALSE
    /\ IF SvcOffStops /\ svcRan /\ srv = "up" /\ (~OffStopsIfIdle \/ Idle)
       THEN /\ srv' = "down"
            /\ stopping' = stopping + 1
            /\ killedWork' = (killedWork \/ work)
            /\ killedShell' = (killedShell \/ shell)
            /\ work' = FALSE /\ shell' = FALSE
            /\ conn' = [d \in Clients |->
                          IF conn[d] = "attached" /\ ConnClosesOnStop THEN "closed" ELSE conn[d]]
            /\ svcRan' = FALSE
            /\ StopGit
       ELSE UNCHANGED <<srv, stopping, killedWork, killedShell, envVars, conn, svcRan, gitVars>>
    /\ UNCHANGED <<srvVer, newest, replaced, failed, kept, ver, phase, held, announce, cntVars,
                   badToast, deadEnd, reverted, unit, boots, crashes>>

Next ==
    \/ StartWork \/ EndWork \/ StartShell \/ EndShell \/ ServerExits
    \/ Reboot \/ Crash \/ ServiceStart \/ ServiceOff
    \/ LingerEnds \/ StartGit \/ GitResumes \/ EndGit
    \/ \E c \in Clients :
        \/ Check(c) \/ Swap(c) \/ Confirmed(c) \/ Ended(c) \/ RetryElapses(c)
        \/ Attach(c) \/ ReplaceTooOld(c) \/ Spawn(c)

Spec == Init /\ [][Next]_vars

(* Bounds the counters; every rule is a state invariant inside it. *)
Bound == updates <= 2 /\ restarts <= 1 /\ stopping <= 2 /\ boots <= 1 /\ crashes <= 1
         /\ lingering <= 2

------------------------------------------------------------------------------
TypeOK ==
    /\ srv \in {"up", "down"} /\ srvVer \in Versions /\ newest \in Versions
    /\ replaced \in Versions /\ failed \in Versions /\ kept \in Versions /\ stopping \in 0..3
    /\ work \in BOOLEAN /\ shell \in BOOLEAN
    /\ conn \in [Clients -> {"none", "attached", "closed"}]
    /\ ver \in [Clients -> Versions]
    /\ phase \in [Clients -> {"idle", "checked"}]
    /\ held \in [Clients -> BOOLEAN] /\ announce \in [Clients -> BOOLEAN]
    /\ unit \in Versions /\ svcRan \in BOOLEAN /\ svcStart \in BOOLEAN
    /\ boots \in 0..2 /\ crashes \in 0..2 /\ svcOff \in BOOLEAN
    /\ git \in {"none", "running", "waiting"} /\ lingering \in 0..3 /\ clash \in BOOLEAN

(* A server is never stopped under an agent in progress unless the person confirmed. *)
NoSwapUnderWork == ~killedWork

(* The same, counting scripts and plain shells: everything in a PTY ends with the server. *)
NoSwapUnderPtys == ~killedShell

(* Each auto-update moves the host forward, so with two versions there is at most one. *)
NoEvictLoop == updates <= 1

(* The profile lock: never two servers for one profile, whatever crashed where. *)
OneServer == (IF srv = "up" THEN 1 ELSE 0) + stopping <= 1

(* A swap whose replacement cannot start leaves a server running, not none. *)
NoDeadSwap == ~deadEnd

(* A desktop that thinks it is attached is attached to the server that runs, at the *)
(* version it reports; a stopped server's connections are at least hung up.          *)
AttachedIsLive ==
    \A c \in Clients : conn[c] = "attached" => srv = "up" /\ ver[c] = srvVer

(* "Server updated" is said only over a server at least as new as this desktop's. *)
HonestToast == ~badToast

(* A git the running server starts in a worktree never fails on an index.lock a  *)
(* stopped server's git still holds.                                             *)
NoGitClash == ~clash

(* No start, by a desktop or a service, brings back a version older than the    *)
(* update's target unless that target failed: an update stays done.              *)
NoRevert == ~reverted
==============================================================================
