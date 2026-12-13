---------------------------- MODULE StartCrashes ----------------------------
(* One composer session whose harness binary exits before it comes up: the
   desktop's queue resending on every exit (handBack, flushQueuedMessage, resume),
   ResumeSession's launch_driver with wait_out_start_crashes, spawn_relay counting
   a crash before Init, a person fixing the binary, and a person's Retry or send
   (RestartSession's retry_start). SKILL.md maps every action to the code. *)
EXTENDS Integers

CONSTANTS Limit,       \* START_CRASH_LIMIT
          Guarded,     \* FALSE is the code before the guard: every resume launches
          MaxLaunches,
          MaxRetries

VARIABLES
  binaryOk,     \* the harness binary runs
  alive,        \* a harness process is up
  cameUp,       \* it emitted Init
  crashes,      \* SessionRegistry.start_crashes: crashes before Init in a row
  card,         \* the failed-start card is in the log
  link,         \* the desktop's stream: "detached" or "attached"
  msg,          \* the desktop's queued message: "queued", "inflight" or "delivered"
  deliveries,   \* times the harness took it in
  launches,     \* every launch, to bound the state space
  autoLaunches, \* launches the queue's resends caused since a person last asked
  retries

vars == <<binaryOk, alive, cameUp, crashes, card, link, msg, deliveries, launches,
          autoLaunches, retries>>

Init ==
  /\ binaryOk = FALSE /\ alive = FALSE /\ cameUp = FALSE /\ crashes = 1 /\ card = TRUE
  /\ link = "detached" /\ msg = "queued" /\ deliveries = 0
  /\ launches = 1 /\ autoLaunches = 0 /\ retries = 0

Refused == Guarded /\ crashes >= Limit

Launch ==
  /\ alive' = TRUE /\ cameUp' = FALSE /\ link' = "attached"
  /\ launches' = launches + 1

\* The queue flushes once the view is idle: deliver_message resumes a detached session.
\* A refused resume fails the attach, which puts the message back at the head of the queue.
ClientResume ==
  /\ link = "detached" /\ msg = "queued" /\ launches < MaxLaunches
  /\ IF Refused
       THEN UNCHANGED <<alive, cameUp, link, launches, autoLaunches>>
       ELSE Launch /\ autoLaunches' = autoLaunches + 1
  /\ UNCHANGED <<binaryOk, crashes, card, msg, deliveries, retries>>

\* Attached and idle, the flush sends it to the harness.
ClientSend ==
  /\ link = "attached" /\ alive /\ msg = "queued"
  /\ msg' = "inflight"
  /\ UNCHANGED <<binaryOk, alive, cameUp, crashes, card, link, deliveries, launches,
                 autoLaunches, retries>>

\* A bad binary exits before Init. The relay counts it, and the crash that reaches the limit
\* writes the card; the exit hands the message back to the queue.
HarnessCrash ==
  /\ alive /\ ~cameUp /\ ~binaryOk
  /\ alive' = FALSE /\ link' = "detached"
  /\ crashes' = crashes + 1
  /\ card' = (card \/ (Guarded /\ crashes + 1 = Limit))
  /\ msg' = IF msg = "inflight" THEN "queued" ELSE msg
  /\ UNCHANGED <<binaryOk, cameUp, deliveries, launches, autoLaunches, retries>>

\* A working binary comes up: Init clears the count.
HarnessUp ==
  /\ alive /\ ~cameUp /\ binaryOk
  /\ cameUp' = TRUE /\ crashes' = 0
  /\ UNCHANGED <<binaryOk, alive, card, link, msg, deliveries, launches, autoLaunches, retries>>

HarnessTakes ==
  /\ alive /\ cameUp /\ msg = "inflight"
  /\ msg' = "delivered" /\ deliveries' = deliveries + 1
  /\ UNCHANGED <<binaryOk, alive, cameUp, crashes, card, link, launches, autoLaunches, retries>>

FixBinary ==
  /\ ~binaryOk
  /\ binaryOk' = TRUE
  /\ UNCHANGED <<alive, cameUp, crashes, card, link, msg, deliveries, launches, autoLaunches,
                 retries>>

\* Retry on the card, or a person's send: RestartSession forgets the crashes, then launches.
PersonRetry ==
  /\ link = "detached" /\ retries < MaxRetries /\ launches < MaxLaunches
  /\ retries' = retries + 1
  /\ crashes' = 0 /\ card' = FALSE /\ autoLaunches' = 0
  /\ Launch
  /\ UNCHANGED <<binaryOk, msg, deliveries>>

\* Delivered, or every bound reached: nothing more happens.
Done == UNCHANGED vars

Next == ClientResume \/ ClientSend \/ HarnessCrash \/ HarnessUp \/ HarnessTakes
        \/ FixBinary \/ PersonRetry \/ Done

Spec == Init /\ [][Next]_vars

\* The queue's resends relaunch a harness that keeps exiting before it comes up at most Limit
\* times before a person asks again.
StormBounded == autoLaunches <= Limit

\* Once launches stop, the failed-start card says so.
StopShown == Refused => card

\* Without a harness that took it, the message waits in the queue.
MessageKept == deliveries = 0 => msg \in {"queued", "inflight"}

NoDoubleSend == deliveries <= 1

TypeOK ==
  /\ binaryOk \in BOOLEAN /\ alive \in BOOLEAN /\ cameUp \in BOOLEAN /\ card \in BOOLEAN
  /\ crashes \in Nat /\ link \in {"detached", "attached"}
  /\ msg \in {"queued", "inflight", "delivered"} /\ deliveries \in Nat
  /\ launches \in Nat /\ autoLaunches \in Nat /\ retries \in Nat
=============================================================================
