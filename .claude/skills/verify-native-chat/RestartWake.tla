---------------------------- MODULE RestartWake ----------------------------
(* One composer session cut off mid-turn by server restarts: settle_stale_sessions
   queuing its wake, wake_stopped's check and wake_one, the wake turn's echo on its
   way to the log, claude finishing a turn, archiving the workstream
   (WorkstreamService::archive), and a person stopping and resuming the session.
   SKILL.md maps every action to the code. *)
EXTENDS Integers, Sequences

CONSTANTS MaxRestartResumes, MaxRestarts

VARIABLES
  up,            \* the server is running
  restarts,
  alive,         \* a claude harness is live for the session
  rowLive,       \* sessions.state is starting/running/awaiting_*
  lastKind,      \* the newest userMessage/turnDone row: "user", "wake" or "done"
  wakes,         \* restart wakes recorded on the row since the last turnDone (restart_wakes)
  echoing,       \* a wake turn's echo broadcast but not yet stored by the actor
  ended,         \* sessions.ended_at is set
  pendingWake,   \* a pending_wakes row with mid_turn
  waker,         \* the restart task: "idle", "start", "due" (checked, waiting its turn), "done"
  wsArchived,
  received,      \* wake turns claude took in since it last finished a turn
  wokeArchived,  \* a wake launched a harness in an archived workstream
  personStopped, \* sessions.person_stopped_at is set
  exiting,       \* a kill's Exited not yet stored, so the row still reads working
  wokeStopped    \* a wake launched a harness a person stopped

vars == <<up, restarts, alive, rowLive, lastKind, wakes, echoing, ended,
          pendingWake, waker, wsArchived, received, wokeArchived,
          personStopped, exiting, wokeStopped>>

person == <<personStopped, exiting, wokeStopped>>

Init ==
  /\ up = TRUE /\ restarts = 0
  /\ alive = TRUE /\ rowLive = TRUE /\ lastKind = "user" /\ wakes = 0
  /\ echoing = FALSE /\ ended = FALSE /\ pendingWake = FALSE
  /\ waker = "idle" /\ wsArchived = FALSE /\ received = 0 /\ wokeArchived = FALSE
  /\ personStopped = FALSE /\ exiting = FALSE /\ wokeStopped = FALSE

Working == rowLive /\ lastKind \in {"user", "wake"}

\* The server stops (its harnesses die with it, the actor with any echo it had not
\* stored) and starts again: settle_stale_sessions queues a wake for a working row.
Restart ==
  /\ up /\ restarts < MaxRestarts
  /\ restarts' = restarts + 1
  /\ alive' = FALSE /\ echoing' = FALSE
  /\ pendingWake' = (pendingWake \/ Working)
  /\ rowLive' = FALSE /\ exiting' = FALSE
  /\ waker' = "start"
  /\ UNCHANGED <<up, lastKind, wakes, ended, wsArchived, received, wokeArchived,
                 personStopped, wokeStopped>>

\* wake::check, after the overlay wait.
WakerCheck ==
  /\ waker = "start"
  /\ IF pendingWake /\ ~ended /\ ~wsArchived /\ wakes < MaxRestartResumes
       THEN waker' = "due" /\ pendingWake' = pendingWake
       ELSE waker' = "done" /\ pendingWake' = FALSE
  /\ UNCHANGED <<up, restarts, alive, rowLive, lastKind, wakes, echoing, ended,
                 wsArchived, received, wokeArchived>>
  /\ UNCHANGED person

\* wake_one under the op lock: resume_if_exited_held, record_restart_wake, then send_app_turn_held; then forget.
\* launch_driver holds the workstream's lock and refuses an archived one (hold_unarchived);
\* archive takes the same lock, so the two never interleave. It reads the person-stop mark under
\* the op lock, which a person's resume also takes.
WakerWake ==
  /\ waker = "due"
  /\ waker' = "done" /\ pendingWake' = FALSE
  /\ IF ~alive /\ ~wsArchived /\ ~personStopped
       THEN /\ alive' = TRUE /\ rowLive' = TRUE
            /\ wokeArchived' = (wokeArchived \/ wsArchived)
            /\ wokeStopped' = (wokeStopped \/ personStopped)
            \* record_restart_wake, before send_app_turn_held
            /\ wakes' = wakes + 1
            /\ echoing' = TRUE /\ received' = received + 1
       ELSE UNCHANGED <<alive, rowLive, wokeArchived, wokeStopped, wakes, echoing, received>>
  /\ UNCHANGED <<up, restarts, lastKind, ended, wsArchived, personStopped, exiting>>

\* The relay and the actor store the wake's UserMessage.
StoreEcho ==
  /\ echoing
  /\ echoing' = FALSE /\ lastKind' = "wake"
  /\ UNCHANGED <<up, restarts, alive, rowLive, wakes, ended, pendingWake, waker,
                 wsArchived, received, wokeArchived>>
  /\ UNCHANGED person

ClaudeFinishes ==
  /\ alive /\ ~echoing /\ lastKind \in {"user", "wake"}
  /\ lastKind' = "done" /\ wakes' = 0 /\ received' = 0
  /\ UNCHANGED <<up, restarts, alive, rowLive, echoing, ended, pendingWake, waker,
                 wsArchived, wokeArchived>>
  /\ UNCHANGED person

\* archive, under the workstream's lock: stop_for_archive (end_quietly_and_await_exit on each
\* live session: settle idle, ended_at), then the status.
Archive ==
  /\ ~wsArchived
  /\ wsArchived' = TRUE
  /\ IF alive THEN alive' = FALSE /\ ended' = TRUE /\ rowLive' = FALSE /\ echoing' = FALSE
              ELSE UNCHANGED <<alive, ended, rowLive, echoing>>
  /\ UNCHANGED <<up, restarts, lastKind, wakes, pendingWake, waker, received,
                 wokeArchived>>
  /\ UNCHANGED person

\* A person's kill_session: the mark, then the kill. The relay stores its Exited a step later.
PersonStop ==
  /\ alive
  /\ alive' = FALSE /\ personStopped' = TRUE /\ exiting' = TRUE
  /\ UNCHANGED <<up, restarts, rowLive, lastKind, wakes, echoing, ended, pendingWake, waker,
                 wsArchived, received, wokeArchived, wokeStopped>>

StoreExit ==
  /\ exiting
  /\ exiting' = FALSE /\ rowLive' = FALSE
  /\ UNCHANGED <<up, restarts, alive, lastKind, wakes, echoing, ended, pendingWake, waker,
                 wsArchived, received, wokeArchived, personStopped, wokeStopped>>

\* A person's ResumeSession under the op lock: launch_driver, which clears the mark.
PersonResume ==
  /\ ~alive /\ ~exiting /\ ~wsArchived
  /\ alive' = TRUE /\ rowLive' = TRUE /\ personStopped' = FALSE
  /\ UNCHANGED <<up, restarts, lastKind, wakes, echoing, ended, pendingWake, waker,
                 wsArchived, received, wokeArchived, exiting, wokeStopped>>

\* Nothing more happens without another restart: the waker is done and the echo stored.
Done == waker \in {"idle", "done"} /\ ~echoing /\ UNCHANGED vars

Next == Restart \/ WakerCheck \/ WakerWake \/ StoreEcho \/ ClaudeFinishes \/ Archive
        \/ PersonStop \/ StoreExit \/ PersonResume \/ Done

Spec == Init /\ [][Next]_vars

\* A session cut off mid-turn is woken at most MaxRestartResumes times before it finishes a turn.
WakeBounded == received <= MaxRestartResumes

\* No wake starts a harness in an archived workstream.
NoWakeWhenArchived == ~wokeArchived

\* No wake starts a harness a person stopped.
NoWakeWhenPersonStopped == ~wokeStopped

TypeOK ==
  /\ up \in BOOLEAN /\ alive \in BOOLEAN /\ rowLive \in BOOLEAN
  /\ lastKind \in {"user", "wake", "done"} /\ wakes \in Nat
  /\ waker \in {"idle", "start", "due", "done"} /\ received \in Nat
  /\ personStopped \in BOOLEAN /\ exiting \in BOOLEAN /\ wokeStopped \in BOOLEAN
=============================================================================
