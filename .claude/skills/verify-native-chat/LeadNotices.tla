---------------------------- MODULE LeadNotices ----------------------------
(* What hyprlayer holds for a Lead that could not take it (`held_messages` rows   *)
(* with the hyprlayer author and no sender): recorded by `keep_for_relaunch`,     *)
(* sent to the live harness (`recover_late_hold`), resent by a relaunch           *)
(* (`resend`), tried again after a refusal (`retry_notices`), moved to a          *)
(* successor on a Lead switch (`hand_over_lead`) and back if it fails to launch,  *)
(* across harness deaths and server restarts. A harness that takes a notice in    *)
(* echoes it, and the relay releases the row; that is one step here, since        *)
(* `SessionTurns` covers the echo's way to the log.                               *)
EXTENDS Integers, FiniteSets

CONSTANTS Notices, MaxDeaths, MaxRestarts, MaxRefusals, Tries, MaxReloads

Leads == {"old", "new"}
None == "none"

VARIABLES
  cur,       \* the project's Lead
  arrived,   \* notices a child has sent
  row,       \* the Lead each notice is held for, or None
  resent,    \* held rows marked resent
  recover,   \* notices recorded whose `recover_late_hold` has not run
  alive,     \* Leads with a harness registered
  due,       \* Leads whose relaunch has registered the harness and not yet resent
  handed,    \* the registry's claims: rows each live harness has been given
  pipe,      \* given to a harness and not yet taken in
  tries,     \* sends left to the delivery task for each Lead (in memory)
  switch,    \* "idle", "launching" (rows moved, successor not up) or "done"
  taken,     \* how often a harness took each notice in
  given,     \* how many harnesses were given each notice
  gaveUp,    \* notices dropped after their one resend
  stale,     \* notices whose child is no longer asking (or session prompt closed)
  dropped,   \* notices released unsent by is_stale_notice (send_notices / send_again)
  reloading, \* the Lead a reload has killed and not yet relaunched, or None
  deaths, restarts, refusals, reloads

vars == <<cur, arrived, row, resent, recover, alive, due, handed, pipe, tries, switch,
          taken, given, gaveUp, deaths, restarts, refusals, stale, dropped, reloading, reloads>>

Init ==
  /\ cur = "old" /\ arrived = {} /\ row = [n \in Notices |-> None]
  /\ resent = {} /\ recover = {} /\ alive \in {{}, {"old"}} /\ due = {}
  /\ handed = [l \in Leads |-> {}] /\ pipe = [l \in Leads |-> {}]
  /\ tries = [l \in Leads |-> 0] /\ switch = "idle"
  /\ taken = [n \in Notices |-> 0] /\ given = [n \in Notices |-> 0]
  /\ gaveUp = {} /\ deaths = 0 /\ restarts = 0 /\ refusals = 0
  /\ stale = {} /\ dropped = {}
  /\ reloading = None /\ reloads = 0

\* keep_notice -> keep_for_relaunch: the row is written, then recover_late_hold runs.
Keep(n) ==
  /\ n \notin arrived /\ switch /= "launching"   \* a waiter waits out the switch
  /\ arrived' = arrived \cup {n}
  /\ row' = [row EXCEPT ![n] = cur]
  /\ recover' = recover \cup {n}
  /\ UNCHANGED <<cur, resent, alive, due, handed, pipe, tries, switch, taken, given, gaveUp,
                 deaths, restarts, refusals>>

\* A claimed send to l's harness: it takes the text, or refuses it and a retry is scheduled.
Give(n, l) ==
  \/ /\ handed' = [handed EXCEPT ![l] = @ \cup {n}]
     /\ pipe' = [pipe EXCEPT ![l] = @ \cup {n}]
     /\ given' = [given EXCEPT ![n] = @ + 1]
     /\ UNCHANGED <<tries, refusals, resent>>
  \/ /\ refusals < MaxRefusals
     /\ refusals' = refusals + 1
     /\ resent' = resent \ {n}
     /\ tries' = [tries EXCEPT ![l] = Tries]
     /\ UNCHANGED <<handed, pipe, given>>

RecoverLate(n) ==
  /\ n \in recover
  /\ recover' = recover \ {n}
  /\ LET l == row[n] IN
     IF l /= None /\ n \notin resent /\ l \in alive /\ n \notin handed[l]
     THEN Give(n, l)
     ELSE UNCHANGED <<handed, pipe, given, tries, refusals, resent>>
  /\ UNCHANGED <<cur, arrived, row, alive, due, switch, taken, gaveUp, deaths, restarts>>

\* launch_driver with resume: the harness is registered, then held::resend runs.
Relaunch(l) ==
  /\ l = cur /\ l \notin alive /\ switch /= "launching"
  /\ alive' = alive \cup {l} /\ due' = due \cup {l}
  /\ UNCHANGED <<cur, arrived, row, resent, recover, handed, pipe, tries, switch, taken, given,
                 gaveUp, deaths, restarts, refusals>>

\* relaunch_held marks every row resent and drops those already marked; each of the rest is
\* claimed and sent, and one this harness already has is unmarked.
Resend(l) ==
  /\ l \in due
  /\ due' = due \ {l}
  /\ LET mine == {n \in Notices : row[n] = l}
         lost == mine \cap resent
         again == mine \ lost
         new == again \ handed[l]
     IN \E refused \in SUBSET new :
          /\ refusals + Cardinality(refused) <= MaxRefusals
          /\ refusals' = refusals + Cardinality(refused)
          /\ gaveUp' = gaveUp \cup lost
          /\ row' = [n \in Notices |-> IF n \in lost THEN None ELSE row[n]]
          /\ resent' = (resent \ mine) \cup (new \ refused)
          /\ handed' = [handed EXCEPT ![l] = @ \cup (new \ refused)]
          /\ pipe' = [pipe EXCEPT ![l] = @ \cup (new \ refused)]
          /\ given' = [n \in Notices |-> IF n \in new \ refused THEN given[n] + 1 ELSE given[n]]
          /\ tries' = IF refused = {} THEN tries ELSE [tries EXCEPT ![l] = Tries]
  /\ UNCHANGED <<cur, arrived, recover, alive, switch, taken, deaths, restarts>>

\* deliver_notices: one try, on a live idle harness, for one notice it has not been given;
\* a try that finds its Lead replaced ends the task.
Deliver(l) ==
  /\ tries[l] > 0 /\ switch /= "launching"
  /\ IF l /= cur
     THEN /\ tries' = [tries EXCEPT ![l] = 0]
          /\ UNCHANGED <<alive, due, handed, pipe, given, refusals, resent>>
     ELSE IF l \notin alive
     THEN \* revive_spawner relaunches it
          /\ alive' = alive \cup {l} /\ due' = due \cup {l}
          /\ UNCHANGED <<tries, handed, pipe, given, refusals, resent>>
     ELSE LET open == {n \in Notices : row[n] = l /\ n \notin handed[l]} IN
          /\ UNCHANGED <<alive, due>>
          /\ IF open = {}
             THEN /\ tries' = [tries EXCEPT ![l] = 0]
                  /\ UNCHANGED <<handed, pipe, given, refusals, resent>>
             ELSE \E n \in open :
                    \/ /\ handed' = [handed EXCEPT ![l] = @ \cup {n}]
                       /\ pipe' = [pipe EXCEPT ![l] = @ \cup {n}]
                       /\ given' = [given EXCEPT ![n] = @ + 1]
                       /\ UNCHANGED <<tries, refusals, resent>>
                    \/ /\ refusals < MaxRefusals
                       /\ refusals' = refusals + 1
                       /\ tries' = [tries EXCEPT ![l] = @ - 1]
                       /\ UNCHANGED <<handed, pipe, given, resent>>
  /\ UNCHANGED <<cur, arrived, row, recover, switch, taken, gaveUp, deaths, restarts>>

\* The harness takes a notice in and echoes it; the relay releases the row.
TakeIn(l, n) ==
  /\ n \in pipe[l]
  /\ pipe' = [pipe EXCEPT ![l] = @ \ {n}]
  /\ taken' = [taken EXCEPT ![n] = @ + 1]
  /\ row' = [row EXCEPT ![n] = None]   \* released by nonce, wherever it moved meanwhile
  /\ resent' = resent \ {n}
  /\ UNCHANGED <<cur, arrived, recover, alive, due, handed, tries, switch, given, gaveUp,
                 deaths, restarts, refusals>>

Gone(S) ==
  /\ alive' = alive \ S /\ due' = due \ S
  /\ handed' = [l \in Leads |-> IF l \in S THEN {} ELSE handed[l]]
  /\ pipe' = [l \in Leads |-> IF l \in S THEN {} ELSE pipe[l]]

Die(l) ==
  /\ l \in alive /\ deaths < MaxDeaths
  /\ deaths' = deaths + 1 /\ Gone({l})
  /\ UNCHANGED <<cur, arrived, row, resent, recover, tries, switch, taken, given, gaveUp,
                 restarts, refusals>>

\* Everything in memory goes; sweep_after_restart keeps a Lead's rows.
Restart ==
  /\ restarts < MaxRestarts
  /\ restarts' = restarts + 1 /\ Gone(Leads)
  /\ recover' = {} /\ tries' = [l \in Leads |-> 0]
  /\ switch' = IF switch = "launching" THEN "done" ELSE switch
  /\ UNCHANGED <<cur, arrived, row, resent, taken, given, gaveUp, deaths, refusals>>

Move(from, to) ==
  /\ row' = [n \in Notices |-> IF row[n] = from THEN to ELSE row[n]]
  /\ resent' = resent \ {n \in Notices : row[n] = from}

\* hand_over_lead, before the successor launches.
SwitchStart ==
  /\ switch = "idle"
  /\ switch' = "launching" /\ cur' = "new" /\ Move("old", "new")
  /\ UNCHANGED <<arrived, recover, alive, due, handed, pipe, tries, taken, given, gaveUp,
                 deaths, restarts, refusals>>

\* The successor is up (a fresh launch resends nothing), the old Lead is stopped, and
\* deliver_passed_notices starts its task.
SwitchUp ==
  /\ switch = "launching"
  /\ switch' = "done"
  /\ alive' = (alive \ {"old"}) \cup {"new"} /\ due' = due \ {"old"}
  /\ handed' = [handed EXCEPT !["old"] = {}] /\ pipe' = [pipe EXCEPT !["old"] = {}]
  /\ tries' = [tries EXCEPT !["new"] = IF \E n \in Notices : row[n] = "new" THEN Tries ELSE @]
  /\ UNCHANGED <<cur, arrived, row, resent, recover, taken, given, gaveUp, deaths, restarts,
                 refusals>>

\* It failed to launch: retire takes the handoff back, rows included, and starts the old Lead's task.
SwitchFail ==
  /\ switch = "launching"
  /\ switch' = "done" /\ cur' = "old" /\ Move("new", "old")
  /\ tries' = [tries EXCEPT !["old"] =
                 IF \E n \in Notices : row[n] \in Leads THEN Tries ELSE @]
  /\ UNCHANGED <<arrived, recover, alive, due, handed, pipe, taken, given, gaveUp,
                 deaths, restarts, refusals>>

\* live_on_current_settings, inside a send under the Lead lock and the op lock: a Lead whose
\* rules changed, or a person asked to restart, is killed once idle (nothing given is still
\* untaken, its resend done) and relaunched with resume (kill_for_relaunch, relaunch_in_place).
ReloadKill(l) ==
  /\ reloading = None /\ reloads < MaxReloads
  /\ l = cur /\ l \in alive /\ l \notin due /\ pipe[l] = {} /\ switch /= "launching"
  /\ reloading' = l /\ reloads' = reloads + 1
  /\ Gone({l})
  /\ UNCHANGED <<cur, arrived, row, resent, recover, tries, switch, taken, given, gaveUp,
                 deaths, restarts, refusals, stale, dropped>>

\* launch_if_exited_held: the harness is registered and held::resend is due, or the launch fails.
ReloadUp ==
  /\ reloading /= None
  /\ \/ alive' = alive \cup {reloading} /\ due' = due \cup {reloading}
     \/ UNCHANGED <<alive, due>>
  /\ reloading' = None
  /\ UNCHANGED <<cur, arrived, row, resent, recover, handed, pipe, tries, switch, taken, given,
                 gaveUp, deaths, restarts, refusals, stale, dropped, reloads>>

\* What runs while a reload holds the Lead lock: nothing that takes it or the op lock.
Unlocked ==
  \/ \E n \in Notices : RecoverLate(n) \/ Keep(n)
  \/ \E l \in Leads : Resend(l) \/ Die(l)
  \/ \E l \in Leads, n \in Notices : TakeIn(l, n)

Progress ==
  \/ \E n \in Notices : RecoverLate(n)
  \/ \E l \in Leads : Resend(l) \/ Deliver(l)
  \/ \E l \in Leads, n \in Notices : TakeIn(l, n)
  \/ SwitchUp \/ SwitchFail

Quiet ==
  /\ recover = {} /\ due = {} /\ switch /= "launching" /\ reloading = None
  /\ \A l \in Leads : pipe[l] = {} /\ tries[l] = 0

Done == Quiet /\ UNCHANGED vars

\* The child is no longer asking (or its session prompt closed); a prompt_id change while still
\* asking does not fire Resolve, so the notice stays live until the child leaves asking.
Resolve(n) ==
  /\ n \in arrived /\ n \notin stale
  /\ stale' = stale \cup {n}
  /\ UNCHANGED <<cur, arrived, row, resent, recover, alive, due, handed, pipe, tries, switch,
                 taken, given, gaveUp, deaths, restarts, refusals, dropped>>

\* send_notices / send_again: a held notice whose child is no longer asking is released before any
\* claim, whether or not a harness already holds it. Enabled at any time (a superset of the code).
DropStale(n) ==
  /\ row[n] /= None /\ n \in stale
  /\ row' = [row EXCEPT ![n] = None]
  /\ resent' = resent \ {n}
  /\ dropped' = dropped \cup {n}
  /\ UNCHANGED <<cur, arrived, recover, alive, due, handed, pipe, tries, switch,
                 taken, given, gaveUp, deaths, restarts, refusals, stale>>

Old ==
  \/ Progress
  \/ \E n \in Notices : Keep(n)
  \/ \E l \in Leads : Relaunch(l) \/ Die(l)
  \/ Restart \/ SwitchStart

Next ==
  \/ reloading = None /\ Old /\ UNCHANGED <<stale, dropped, reloading, reloads>>
  \/ reloading /= None /\ Unlocked /\ UNCHANGED <<stale, dropped, reloading, reloads>>
  \/ reloading /= None /\ Restart /\ reloading' = None /\ UNCHANGED <<stale, dropped, reloads>>
  \/ \E l \in Leads : ReloadKill(l)
  \/ ReloadUp
  \/ (\E n \in Notices : Resolve(n) \/ DropStale(n)) /\ UNCHANGED <<reloading, reloads>>
  \/ Done

Spec == Init /\ [][Next]_vars

TypeOK ==
  /\ cur \in Leads /\ arrived \subseteq Notices /\ row \in [Notices -> Leads \cup {None}]
  /\ resent \subseteq Notices /\ recover \subseteq Notices /\ alive \subseteq Leads
  /\ due \subseteq alive /\ \A l \in Leads : pipe[l] \subseteq handed[l]
  /\ switch \in {"idle", "launching", "done"} /\ gaveUp \subseteq Notices
  /\ stale \subseteq Notices /\ dropped \subseteq Notices
  /\ reloading \in Leads \cup {None} /\ reloads \in 0..MaxReloads

\* A notice is taken in, still held for whoever is Lead now, dropped after its resend, or dropped stale.
NoLostNotice ==
  \A n \in arrived : taken[n] > 0 \/ row[n] = cur \/ n \in gaveUp \/ n \in dropped

\* Only a notice whose child is no longer asking (or session prompt closed) is released unsent.
DroppedOnlyWhenStale == dropped \subseteq stale

\* A notice while the child is still asking (or session prompt still open) is never dropped unread.
LiveNeverDropped == \A n \in arrived \ stale : taken[n] > 0 \/ row[n] = cur \/ n \in gaveUp

\* Only one a harness was given and went without reading is dropped.
DroppedOnlyAfterSend == \A n \in gaveUp : given[n] >= 1

NoDoubleDelivery == \A n \in Notices : taken[n] <= 1

\* A live Lead is left holding nothing it was not given, unless every try was refused.
NothingStranded ==
  (Quiet /\ cur \in alive /\ refusals < Tries)
    => \A n \in Notices : row[n] = cur => n \in handed[cur]

=============================================================================
