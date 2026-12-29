----------------------------- MODULE OldHarness -----------------------------
(* One session's harness ended to start another, when the old one is slow to die or ignores the first
   signal: kill_and_await_exit, launch_driver, spawn_relay's registry removal and the op lock that
   serializes them. SKILL.md maps every action to the code. *)
EXTENDS Integers, FiniteSets

CONSTANTS MaxLaunches,
          Old   \* rules left out: "gone" launches after the wait, "own" removes by session id, "lock",
                \* "who" kills by pid alone

VARIABLES
  alive,     \* the harness processes that run
  leaving,   \* those told to end
  exits,     \* those that ended and whose relay has not said so
  live,      \* the one the registry holds; 0 is none
  next,
  restarts,  \* what each of two people's Restart does: "idle", "waits" or "launches"
  refused,   \* a Restart was told the old one still runs
  reused,    \* those whose pid is by now another program's
  struck     \* one of those programs was killed

pids == <<reused, struck>>
vars == <<alive, leaving, exits, live, next, restarts, refused, pids>>
People == {1, 2}

Init ==
  /\ alive = {1} /\ leaving = {} /\ exits = {} /\ live = 1 /\ next = 2
  /\ restarts = [p \in People |-> "idle"] /\ refused = FALSE
  /\ reused = {} /\ struck = FALSE

Restart(p) ==
  /\ restarts[p] = "idle" /\ next + Cardinality({q \in People : restarts[q] /= "idle"}) <= MaxLaunches
  /\ "lock" \in Old \/ \A q \in People : restarts[q] = "idle"
  /\ leaving' = leaving \cup ({live} \ {0})
  /\ restarts' = [restarts EXCEPT ![p] = "waits"]
  /\ UNCHANGED <<alive, exits, live, next, refused, pids>>

Dies(h) ==
  /\ h \in alive \cap leaving /\ alive' = alive \ {h} /\ exits' = exits \cup {h}
  /\ UNCHANGED <<leaving, live, next, restarts, refused, pids>>

PidReused(h) ==
  /\ h < next /\ h \notin alive /\ h \notin reused /\ reused' = reused \cup {h}
  /\ UNCHANGED <<alive, leaving, exits, live, next, restarts, refused, struck>>

\* The first wait ran out: end_harness and reap_orphans kill what they told to end, if it is still that one.
Force(p) ==
  /\ restarts[p] = "waits" /\ live /= 0
  /\ alive' = alive \ {live} /\ exits' = exits \cup (alive \cap {live})
  /\ struck' = (struck \/ ("who" \in Old /\ live \in reused))
  /\ UNCHANGED <<leaving, live, next, restarts, refused, reused>>

RelayEnds(h) ==
  /\ h \in exits /\ exits' = exits \ {h}
  /\ live' = IF live = h \/ "own" \in Old THEN 0 ELSE live
  /\ UNCHANGED <<alive, leaving, next, restarts, refused, pids>>

Gone(p) ==
  /\ restarts[p] = "waits" /\ live = 0
  /\ restarts' = [restarts EXCEPT ![p] = "launches"]
  /\ UNCHANGED <<alive, leaving, exits, live, next, refused, pids>>

\* Both waits ended with the harness still there.
GivesUp(p) ==
  /\ restarts[p] = "waits" /\ live /= 0
  /\ restarts' = [restarts EXCEPT ![p] = IF "gone" \in Old THEN "launches" ELSE "idle"]
  /\ refused' = TRUE
  /\ UNCHANGED <<alive, leaving, exits, live, next, pids>>

Launch(p) ==
  /\ restarts[p] = "launches"
  /\ alive' = alive \cup {next} /\ live' = next /\ next' = next + 1
  /\ restarts' = [restarts EXCEPT ![p] = "idle"]
  /\ UNCHANGED <<leaving, exits, refused, pids>>

Done == UNCHANGED vars

Next ==
  \/ \E p \in People : Restart(p) \/ Force(p) \/ Gone(p) \/ GivesUp(p) \/ Launch(p)
  \/ \E h \in 1..MaxLaunches : Dies(h) \/ RelayEnds(h) \/ PidReused(h)
  \/ Done

Spec == Init /\ [][Next]_vars

OneHarness == Cardinality(alive) <= 1

\* A harness that runs takes messages: the registry holds it.
Reachable == \A h \in alive : h \in leaving \/ live = h

StrangersLive == ~struck

TypeOK ==
  /\ alive \subseteq 1..MaxLaunches /\ live \in 0..MaxLaunches /\ next \in 1..(MaxLaunches + 1)
  /\ restarts \in [People -> {"idle", "waits", "launches"}] /\ refused \in BOOLEAN
  /\ reused \subseteq 1..MaxLaunches /\ struck \in BOOLEAN
=============================================================================
