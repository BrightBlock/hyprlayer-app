----------------------------- MODULE PtyResume -----------------------------
(* One PTY agent's conversation across server restarts: its pty_agents row, the
   startup pass (resume::resume_after_restart and resume_pty: a row cut off mid-turn or
   waiting on background work resumes with its nudge, an idle one comes back with none,
   as a person's Restart brings it, ResumeCause::Reopen), a spawner's
   message_agent to it while it is exited (resume_pty with a message), a desktop
   launch resuming the same conversation (TerminalService::supersede, then the
   launch), a person's Restart (restart_pty_agent), the tab closing (TerminalService::close), archiving the workstream
   (which kills its agents and drops their rows), and the agent's own turns and exits: since #511 an
   exit while the server runs keeps the row, marked exited, which the startup pass leaves down and a
   spawner's message or a person's Restart resumes in place. Each resume takes the terminal's resume
   lock (pty_resume_locks), checks under it, then launches while still holding
   it. An ended process holds the conversation until it has exited: codex's thread writer
   lock, which a resume's own process must take. SKILL.md maps every action to the code. *)
EXTENDS Integers

CONSTANTS MaxResumes, MaxRestarts, MaxActs, WaitsForExit

VARIABLES
  restarts,
  procs,          \* live processes on the conversation
  dying,          \* an ended process that has not exited yet, and still holds the conversation
  row,            \* "stored" or "none": the pty_agents row
  exited,         \* row.exited: it exited on its own while the server ran (mark_pty_agent_exited)
  working,        \* row.working
  tasks,          \* row.pending_tasks is not empty: background work the agent waits on
  resumes,        \* row.resumes
  nudgeOwed,      \* a resumed process whose nudge or message hasn't started a turn
  archived,
  pass,           \* the startup pass: "idle", "start", "due", "locked", "go", "done"
  passWhy,        \* why the pass brings it back: "restart" (nudged, counted) or "reopen" (idle)
  msg,            \* a spawner's message_agent: "idle", "want", "locked", "go"
  desk,           \* a desktop's resuming launch: "idle", "want", "locked", "launch"
  deskTakes,      \* the superseded agent still owed its nudge
  user,           \* a person's Restart: "idle", "want", "locked", "end", "launch"
  lock,           \* who holds the terminal's resume lock
  acts,           \* messages, desktop launches and closes so far (bounds the model)
  received,       \* restart resumes since the last finished turn or a person's relaunch
  resumedIdle,    \* the startup pass gave an agent that was not mid-turn a nudge (a turn it did not owe)
  resumedArchived, \* a resume launched in an archived workstream
  resumedOverHeld, \* a resume launched while an ended process still held the conversation
  resumedExited   \* the startup pass launched an agent whose row was marked exited

vars == <<restarts, procs, dying, row, exited, working, tasks, resumes, nudgeOwed, archived, pass, passWhy, msg,
          desk, deskTakes, user, lock, acts, received, resumedIdle, resumedArchived,
          resumedOverHeld, resumedExited>>

Init ==
  /\ restarts = 0 /\ procs = 1 /\ dying = FALSE /\ row = "stored" /\ exited = FALSE /\ working = FALSE /\ tasks = FALSE /\ resumes = 0
  /\ nudgeOwed = FALSE /\ archived = FALSE /\ pass = "idle" /\ passWhy = "restart" /\ msg = "idle"
  /\ desk = "idle" /\ deskTakes = "none" /\ user = "idle" /\ lock = "none" /\ acts = 0
  /\ received = 0 /\ resumedIdle = FALSE /\ resumedArchived = FALSE /\ resumedOverHeld = FALSE
  /\ resumedExited = FALSE

Agent == <<working, tasks, resumes, nudgeOwed>>
Actors == <<pass, passWhy, msg, desk, deskTakes, user, lock>>
Flags == <<received, resumedIdle, resumedArchived, resumedOverHeld, resumedExited>>

\* PtyAgents::apply/save: a prompt (or the owed nudge landing) starts a turn. next_saved writes
\* the live entry's pending tasks: while the nudge was owed the row kept the cut-off ones, and
\* the relaunched process holds none (their ids are dead).
StartTurn ==
  /\ procs = 1 /\ (~working \/ nudgeOwed)
  /\ working' = TRUE /\ nudgeOwed' = FALSE
  /\ tasks' = (tasks /\ ~nudgeOwed)
  /\ UNCHANGED <<restarts, procs, dying, row, exited, resumes, archived, acts>> /\ UNCHANGED Actors
  /\ UNCHANGED Flags

\* A Stop: next_saved writes working = false, and turn_done (zeroing resumes) only once no
\* background task is pending either.
FinishTurn ==
  /\ procs = 1 /\ working /\ ~nudgeOwed
  /\ working' = FALSE
  /\ resumes' = (IF tasks THEN resumes ELSE 0) /\ received' = (IF tasks THEN received ELSE 0)
  /\ UNCHANGED <<restarts, procs, dying, row, exited, tasks, nudgeOwed, archived, acts>> /\ UNCHANGED Actors
  /\ UNCHANGED <<resumedIdle, resumedArchived, resumedOverHeld, resumedExited>>

\* A background task the turn starts (task_started, fold): pending until it stops.
TaskStart ==
  /\ procs = 1 /\ working /\ ~nudgeOwed /\ ~tasks
  /\ tasks' = TRUE
  /\ UNCHANGED <<restarts, procs, dying, row, exited, working, resumes, nudgeOwed, archived, acts>>
  /\ UNCHANGED Actors /\ UNCHANGED Flags

\* It stops (task_stopped): on an idle agent that is the end of what it was doing, turn_done.
TaskDone ==
  /\ procs = 1 /\ tasks /\ ~nudgeOwed
  /\ tasks' = FALSE
  /\ resumes' = (IF working THEN resumes ELSE 0) /\ received' = (IF working THEN received ELSE 0)
  /\ UNCHANGED <<restarts, procs, dying, row, exited, working, nudgeOwed, archived, acts>> /\ UNCHANGED Actors
  /\ UNCHANGED <<resumedIdle, resumedArchived, resumedOverHeld, resumedExited>>

\* PtyAgentRow::needs_restart_resume
Owed == working \/ tasks

\* restart_skip's mid-turn and bound checks: a restart resumes it with its nudge.
RestartDue == Owed /\ resumes < MaxResumes

\* PtyAgents::let_go, in launch_agent before a resume starts anything: every ended codex that
\* held the thread has exited. Without it, the launch goes ahead at once.
LetGo == WaitsForExit => ~dying

\* The ended process exits: the app-server after SIGTERM (or STOP_GRACE's SIGKILL), the TUI
\* after its SIGKILL. Its thread writer lock goes with it.
Dies ==
  /\ dying
  /\ dying' = FALSE
  /\ UNCHANGED <<restarts, procs, row, exited, archived, acts>> /\ UNCHANGED Agent /\ UNCHANGED Actors
  /\ UNCHANGED Flags

\* It exits while the server runs (SessionEnd, a crash, a --resume claude can't load):
\* release keeps the row and marks it exited (StoreOp::Exited, since #511), and stops a codex
\* TUI's app-server, which still holds the thread.
ExitsOnItsOwn ==
  /\ procs = 1
  /\ procs' = 0 /\ dying' = TRUE /\ exited' = (row = "stored")
  /\ UNCHANGED <<restarts, row, archived, acts>> /\ UNCHANGED Agent /\ UNCHANGED Actors
  /\ UNCHANGED Flags

\* The server stops: server_stopping keeps the row; every process and caller dies with it.
Restart ==
  /\ restarts < MaxRestarts
  /\ restarts' = restarts + 1
  /\ procs' = 0 /\ pass' = "start" /\ msg' = "idle" /\ desk' = "idle" /\ user' = "idle"
  /\ lock' = "none"
  \* shutdown kills the PTYs; the next server's startup reaps the app-servers this one left
  \* (prune_app_servers) and, waiting, sees them exit before it resumes anything.
  /\ dying' = IF WaitsForExit THEN FALSE ELSE (dying \/ procs > 0)
  /\ UNCHANGED <<row, exited, archived, acts, deskTakes, passWhy>> /\ UNCHANGED Agent /\ UNCHANGED Flags

\* resume_after_restart's read of the rows (an exited one is filtered out and stays down), then
\* restart_skip, before the lock. An archived row is forgotten; an idle one (Skip::Idle) comes
\* back as ResumeCause::Reopen; an exhausted one is reported and settled (not_resumed: working
\* and its tasks cleared).
PassCheck ==
  /\ pass = "start"
  /\ IF row = "stored" /\ exited
       THEN pass' = "done" /\ UNCHANGED <<passWhy, row, exited, working, tasks>>
     ELSE IF row = "stored" /\ ~archived /\ ~Owed
       THEN pass' = "due" /\ passWhy' = "reopen" /\ UNCHANGED <<row, exited, working, tasks>>
     ELSE IF row = "stored" /\ ~archived /\ resumes < MaxResumes
       THEN pass' = "due" /\ passWhy' = "restart" /\ UNCHANGED <<row, exited, working, tasks>>
       ELSE /\ pass' = "done" /\ UNCHANGED <<passWhy, exited>>
            /\ row' = IF row = "stored" /\ archived THEN "none" ELSE row
            /\ working' = IF resumes >= MaxResumes THEN FALSE ELSE working
            /\ tasks' = IF resumes >= MaxResumes THEN FALSE ELSE tasks
  /\ UNCHANGED <<user, restarts, procs, dying, resumes, nudgeOwed, archived, msg, desk, deskTakes,
                 lock, acts>> /\ UNCHANGED Flags

PassLock ==
  /\ pass = "due" /\ lock = "none"
  /\ lock' = "pass" /\ pass' = "locked"
  /\ UNCHANGED <<user, restarts, procs, dying, row, exited, archived, passWhy, msg, desk, deskTakes, acts>>
  /\ UNCHANGED Agent /\ UNCHANGED Flags

\* resume_pty under the lock: live, or a closed tab's row gone, or skip again: restart_skip for a
\* restart, and for a reopen the archive and exited checks (skip's working, zero-resume row). An
\* archived row is forgotten. Since #541 both leave a row marked exited down (Skip::Exited): one
\* a spawner's message or a person's Restart brought back after PassCheck, that exited again.
PassRecheck ==
  /\ pass = "locked"
  /\ IF procs = 0 /\ row = "stored" /\ ~archived /\ ~exited /\ (passWhy = "reopen" \/ RestartDue)
       THEN pass' = "go" /\ UNCHANGED <<lock, row, exited>>
       ELSE /\ pass' = "done" /\ lock' = "none"
            /\ row' = IF procs = 0 /\ row = "stored" /\ archived THEN "none" ELSE row
  /\ UNCHANGED <<user, restarts, procs, dying, exited, archived, passWhy, msg, desk, deskTakes, acts>>
  /\ UNCHANGED Agent /\ UNCHANGED Flags

\* relaunch: for a restart, record_pty_resume, then launch_agent, which holds the workstream
\* against archive (hold_unarchived): an archived workstream refuses the launch; then the nudge.
\* A reopen records no resume and launches as a person's Restart does: the count starting over,
\* neither working nor waiting on tasks, and no first turn.
PassLaunch ==
  /\ pass = "go" /\ LetGo
  /\ pass' = "done" /\ lock' = "none"
  /\ IF archived
       THEN UNCHANGED <<procs, exited, working, tasks, resumes, nudgeOwed, received, resumedIdle,
                        resumedArchived, resumedOverHeld, resumedExited>>
     ELSE IF passWhy = "restart"
       THEN /\ procs' = procs + 1 /\ exited' = FALSE /\ resumes' = resumes + 1 /\ nudgeOwed' = TRUE
            /\ received' = received + 1
            /\ resumedIdle' = (resumedIdle \/ (nudgeOwed' /\ ~Owed))
            /\ resumedArchived' = (resumedArchived \/ archived)
            /\ resumedOverHeld' = (resumedOverHeld \/ dying)
            /\ resumedExited' = (resumedExited \/ exited)
            /\ UNCHANGED <<working, tasks>>
       ELSE /\ procs' = procs + 1 /\ exited' = FALSE /\ working' = FALSE /\ tasks' = FALSE
            /\ resumes' = 0 /\ nudgeOwed' = FALSE /\ received' = 0
            /\ resumedIdle' = (resumedIdle \/ (nudgeOwed' /\ ~Owed))
            /\ resumedArchived' = (resumedArchived \/ archived)
            /\ resumedOverHeld' = (resumedOverHeld \/ dying)
            /\ resumedExited' = (resumedExited \/ exited)
  /\ UNCHANGED <<user, restarts, dying, row, archived, passWhy, msg, desk, deskTakes, acts>>

\* send_pty_message to an exited agent it spawned: stored() finds the row, marked exited or not.
MsgWant ==
  /\ msg = "idle" /\ acts < MaxActs /\ row = "stored" /\ procs = 0
  /\ msg' = "want" /\ acts' = acts + 1
  /\ UNCHANGED <<user, restarts, procs, dying, row, exited, archived, pass, passWhy, desk, deskTakes, lock>>
  /\ UNCHANGED Agent /\ UNCHANGED Flags

MsgLock ==
  /\ msg = "want" /\ lock = "none"
  /\ lock' = "msg" /\ msg' = "locked"
  /\ UNCHANGED <<user, restarts, procs, dying, row, exited, archived, pass, passWhy, desk, deskTakes, acts>>
  /\ UNCHANGED Agent /\ UNCHANGED Flags

\* Live: the message goes in as to any live agent (Resumed::Live). Gone or archived: refused.
MsgRecheck ==
  /\ msg = "locked"
  /\ IF procs = 0 /\ row = "stored" /\ ~archived
       THEN msg' = "go" /\ UNCHANGED lock
       ELSE msg' = "idle" /\ lock' = "none"
  /\ UNCHANGED <<user, restarts, procs, dying, row, exited, archived, pass, passWhy, desk, deskTakes, acts>>
  /\ UNCHANGED Agent /\ UNCHANGED Flags

MsgLaunch ==
  /\ msg = "go" /\ LetGo
  /\ msg' = "idle" /\ lock' = "none"
  /\ IF ~archived
       THEN /\ procs' = procs + 1 /\ exited' = FALSE /\ resumes' = resumes + 1 /\ nudgeOwed' = TRUE
            /\ resumedArchived' = (resumedArchived \/ archived)
            /\ resumedOverHeld' = (resumedOverHeld \/ dying)
       ELSE UNCHANGED <<procs, exited, resumes, nudgeOwed, resumedArchived, resumedOverHeld>>
  /\ UNCHANGED <<user, restarts, dying, row, working, tasks, archived, pass, passWhy, desk, deskTakes, acts,
                 received, resumedIdle, resumedExited>>

\* A desktop's launch with resume and this conversation's id (a reload whose attach failed).
DeskWant ==
  /\ desk = "idle" /\ acts < MaxActs /\ row = "stored"
  /\ desk' = "want" /\ acts' = acts + 1
  /\ UNCHANGED <<user, restarts, procs, dying, row, exited, archived, pass, passWhy, msg, deskTakes, lock>>
  /\ UNCHANGED Agent /\ UNCHANGED Flags

DeskLock ==
  /\ desk = "want" /\ lock = "none"
  /\ lock' = "desk" /\ desk' = "locked"
  /\ UNCHANGED <<user, restarts, procs, dying, row, exited, archived, pass, passWhy, msg, deskTakes, acts>>
  /\ UNCHANGED Agent /\ UNCHANGED Flags

\* supersede: under the lock, end the holder and delete its row; a nudge it still owed moves on,
\* mid-turn or for its background tasks (SupersededNudge).
DeskEnd ==
  /\ desk = "locked"
  /\ deskTakes' = IF row = "stored" /\ Owed /\ (procs = 0 \/ resumes > 0)
                     THEN IF working THEN "mid" ELSE "bg"
                     ELSE "none"
  /\ procs' = 0 /\ dying' = (dying \/ procs > 0) /\ row' = "none" /\ exited' = FALSE /\ lock' = "none"
  /\ desk' = "launch"
  /\ UNCHANGED <<user, restarts, archived, pass, passWhy, msg, acts>> /\ UNCHANGED Agent
  /\ UNCHANGED Flags

\* The launch itself, after the lock: a new terminal and row on the same conversation.
DeskLaunch ==
  /\ desk = "launch" /\ LetGo
  /\ desk' = "idle"
  /\ IF ~archived
       THEN /\ procs' = procs + 1 /\ row' = "stored" /\ exited' = FALSE /\ working' = (deskTakes = "mid")
            /\ tasks' = (deskTakes = "bg")
            /\ resumes' = 0 /\ nudgeOwed' = (deskTakes /= "none") /\ received' = 0
            /\ resumedOverHeld' = (resumedOverHeld \/ dying)
       ELSE UNCHANGED <<procs, row, exited, working, tasks, resumes, nudgeOwed, received, resumedOverHeld>>
  /\ UNCHANGED <<user, restarts, dying, archived, pass, passWhy, msg, deskTakes, lock, acts>>
  /\ UNCHANGED <<resumedIdle, resumedArchived, resumedExited>>

\* close (a closed tab, kill_agent): under the lock, end_agent kills it, releases it (which marks
\* the row exited) and forgets it (deletes the row) on one store queue.
Close ==
  /\ acts < MaxActs /\ lock = "none" /\ (procs > 0 \/ row = "stored")
  /\ procs' = 0 /\ dying' = (dying \/ procs > 0) /\ row' = "none" /\ exited' = FALSE /\ acts' = acts + 1
  /\ UNCHANGED <<user, restarts, archived, pass, passWhy, msg, desk, deskTakes, lock>>
  /\ UNCHANGED Agent /\ UNCHANGED Flags

\* restart_pty_agent: a person's Restart, running or exited.
UserWant ==
  /\ user = "idle" /\ acts < MaxActs /\ (procs > 0 \/ row = "stored")
  /\ user' = "want" /\ acts' = acts + 1
  /\ UNCHANGED <<restarts, procs, dying, row, exited, archived, pass, passWhy, msg, desk, deskTakes, lock>>
  /\ UNCHANGED Agent /\ UNCHANGED Flags

UserLock ==
  /\ user = "want" /\ lock = "none"
  /\ lock' = "user" /\ user' = "locked"
  /\ UNCHANGED <<restarts, procs, dying, row, exited, archived, pass, passWhy, msg, desk, deskTakes, acts>>
  /\ UNCHANGED Agent /\ UNCHANGED Flags

\* Under the lock: refused with no row (a closed tab, an unhooked agent) or in an archived workstream.
UserCheck ==
  /\ user = "locked"
  /\ IF row = "stored" /\ ~archived
       THEN user' = "end" /\ UNCHANGED lock
       ELSE user' = "idle" /\ lock' = "none"
  /\ UNCHANGED <<restarts, procs, dying, row, exited, archived, pass, passWhy, msg, desk, deskTakes, acts>>
  /\ UNCHANGED Agent /\ UNCHANGED Flags

\* end_running: kill, then wait out the exit watcher's release, which keeps the row and marks it
\* exited (#511); a codex's app-server is only stopped there, and may outlive it. An agent that
\* is not running has no terminal, and nothing happens.
UserEnd ==
  /\ user = "end"
  /\ procs' = 0 /\ dying' = (dying \/ procs > 0) /\ user' = "launch"
  /\ exited' = (exited \/ (procs > 0 /\ row = "stored"))
  /\ UNCHANGED <<restarts, row, archived, pass, passWhy, msg, desk, deskTakes, lock, acts>>
  /\ UNCHANGED Agent /\ UNCHANGED Flags

\* relaunch with the row read before the kill: same id, stored again, the count starting over,
\* neither working nor waiting on tasks.
UserLaunch ==
  /\ user = "launch" /\ LetGo
  /\ user' = "idle" /\ lock' = "none"
  /\ IF ~archived
       THEN /\ procs' = procs + 1 /\ row' = "stored" /\ exited' = FALSE /\ working' = FALSE /\ tasks' = FALSE
            /\ resumes' = 0 /\ nudgeOwed' = FALSE /\ received' = 0
            /\ resumedOverHeld' = (resumedOverHeld \/ dying)
       ELSE UNCHANGED <<procs, row, exited, working, tasks, resumes, nudgeOwed, received, resumedOverHeld>>
  /\ UNCHANGED <<restarts, dying, archived, pass, passWhy, msg, desk, deskTakes, acts>>
  /\ UNCHANGED <<resumedIdle, resumedArchived, resumedExited>>

\* archive_inner under the workstream lock that launch_agent's hold_unarchived takes:
\* stop_for_archive kills its terminals, releases its agents, and drop_stored_agents deletes
\* every row of the workstream, exited ones too (#511); the status is written after. A failed
\* delete only warns and the rows stay, the release having marked a killed one exited.
Archive ==
  /\ ~archived
  /\ archived' = TRUE
  /\ procs' = 0 /\ dying' = (dying \/ procs > 0)
  /\ \/ row' = "none" /\ exited' = FALSE
     \/ row' = row /\ exited' = (exited \/ (procs > 0 /\ row = "stored"))
  /\ UNCHANGED <<restarts, acts>> /\ UNCHANGED Agent /\ UNCHANGED Actors
  /\ UNCHANGED Flags

Done ==
  /\ pass \in {"idle", "done"} /\ msg = "idle" /\ desk = "idle" /\ user = "idle"
  /\ UNCHANGED vars

Next ==
  \/ StartTurn \/ FinishTurn \/ TaskStart \/ TaskDone \/ ExitsOnItsOwn \/ Dies \/ Restart
  \/ PassCheck \/ PassLock \/ PassRecheck \/ PassLaunch
  \/ MsgWant \/ MsgLock \/ MsgRecheck \/ MsgLaunch
  \/ DeskWant \/ DeskLock \/ DeskEnd \/ DeskLaunch
  \/ UserWant \/ UserLock \/ UserCheck \/ UserEnd \/ UserLaunch
  \/ Close \/ Archive \/ Done

Spec == Init /\ [][Next]_vars

\* Never two processes on one conversation: no second resume of a live agent, and a
\* desktop's relaunch or a person's Restart ends the running one before it starts its own.
NoDoubleResume == procs <= 1

\* No resume launches while a process that was ended still holds the conversation: codex shows
\* "This conversation is open in another app" and loads nothing until a person retries.
NoResumeOverHeld == ~resumedOverHeld

\* Restart resumes stop at MAX_PTY_RESUMES (3) until the agent finishes a turn or a person relaunches it.
ResumeBounded == received <= MaxResumes

\* No resume starts an agent in an archived workstream.
NoResumeWhenArchived == ~resumedArchived

\* A restart resumes a turn (a nudge, counted) only for an agent that was mid-turn or waiting on
\* background work (or still owed its nudge); an idle one comes back with no first turn.
NoResumeOfIdle == ~resumedIdle

\* A restart leaves down an agent that exited on its own while the server ran, even one a
\* spawner's message or a person's Restart brought back, and that exited again, after the
\* startup pass read the rows.
ExitedStaysDown == ~resumedExited

TypeOK ==
  /\ procs \in 0..2 /\ dying \in BOOLEAN /\ resumedOverHeld \in BOOLEAN /\ resumedExited \in BOOLEAN /\ row \in {"stored", "none"} /\ exited \in BOOLEAN
  /\ working \in BOOLEAN /\ tasks \in BOOLEAN /\ nudgeOwed \in BOOLEAN /\ archived \in BOOLEAN
  /\ resumes \in Nat /\ received \in Nat
  /\ pass \in {"idle", "start", "due", "locked", "go", "done"} /\ passWhy \in {"restart", "reopen"}
  /\ msg \in {"idle", "want", "locked", "go"}
  /\ desk \in {"idle", "want", "locked", "launch"}
  /\ deskTakes \in {"none", "mid", "bg"}
  /\ user \in {"idle", "want", "locked", "end", "launch"}
  /\ lock \in {"none", "pass", "msg", "desk", "user"}
=============================================================================
