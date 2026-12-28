---------------------------- MODULE LeadThreads ----------------------------
(* What two projects' Leads send each other: when a message may go, how it
   reaches the other Lead once, and what a handover may become. One thread
   between projects "a" and "b". Paths are crates/hyprlayer-core/src/; SKILL.md
   maps every action to its code. *)
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS
  Design,       \* "current" is the code; the others each break one step of it
  MaxMsgs, Cap, MaxCrashes, MaxChanges,
  Handovers,    \* a Lead hands over work and the other answers it
  Crashes,      \* the server or a Lead's harness dies, or a Lead switches engine
  Gap           \* a harness can read a message and die before the server stores that it did

Projects == {"a", "b"}
Other(p) == IF p = "a" THEN "b" ELSE "a"
Msgs == 1..MaxMsgs
Designs == {"current", "no_gate", "lead_approves", "delivered_on_send", "no_claim", "any_order",
            "no_recheck", "check_apart", "resend_unchecked", "pulled_from_live", "accept_waiting",
            "delivered_on_show", "held_only", "no_cap"}

VARIABLES
  n,          \* messages stored so far: 1..n
  from, kind, marked,
  state,      \* lead_messages.state
  order,      \* lead_messages.send_order, 0 while not cleared
  cleared,    \* lead_messages.cleared_by
  handover,   \* lead_messages.handover
  returned,   \* handover_reason is set: the receiver sent it back once
  allowed,    \* lead_threads.allowed
  unattended, \* lead_pairs.unattended
  bypass,     \* bypass[p]: the mode p's Lead runs in, or would start in
  live,       \* live[p]: p's Lead has a harness
  given,      \* given[p]: messages handed to that harness and not yet read, in order
  claimed,    \* claimed[p]: ids that harness has been handed (session_registry.handed)
  held,       \* held[p]: ids in held_messages for p's sitting Lead
  resent,     \* resent[p]: held rows already sent again at one relaunch
  flight,     \* flight[p]: the message p's postman works on, 0 for none
  picked,     \* picked[p]: it passed the first check and has not been handed over yet
  crashes, changes,
  took,       \* ghost: took[p], every id p's harnesses read, in order
  approved,   \* ghost: the user approved this message as it is
  streak,     \* ghost: messages cleared since a person stepped in or work moved
  ungated,    \* ghost: one was handed over that was withdrawn, or that the rules did not allow then
  early       \* ghost: a handover was accepted while it waited for the user

vars == <<n, from, kind, marked, state, order, cleared, handover, returned, allowed, unattended,
          bypass, live, given, claimed, held, resent, flight, picked, crashes, changes,
          took, approved, streak, ungated, early>>
box == <<given, claimed, held, resent, flight, picked, took>>
rules == <<allowed, unattended, streak>>

Existing == 1..n
Range(s) == {s[i] : i \in 1..Len(s)}
Max(S) == IF S = {} THEN 0 ELSE CHOOSE x \in S : \A y \in S : y <= x
NextOrder == Max({order[m] : m \in Existing}) + 1
BothBypass == \A p \in Projects : bypass[p]

(* gate, store/lead_threads.rs *)
Gate(k, mark) ==
  IF k = "report" THEN "report"
  ELSE IF Design = "no_gate" THEN "modes"
  ELSE IF mark THEN "wait"
  ELSE IF unattended >= Cap /\ Design # "no_cap" THEN "wait"
  ELSE IF BothBypass THEN "modes"
  ELSE IF k = "message" /\ allowed THEN "thread"
  ELSE "wait"

(* What the user's rules allow at the moment a message is handed over, read from the ghosts. *)
Legit(m) ==
  /\ state[m] = "sending"
  /\ \/ kind[m] = "report"
     \/ approved[m]
     \/ ~marked[m] /\ (BothBypass \/ (kind[m] = "message" /\ allowed))

(* lapsed, store/lead_threads.rs, and that the row is still sending. *)
MayGo(m) ==
  /\ state[m] = "sending"
  /\ \/ cleared[m] \in {"user", "report"}
     \/ Design \in {"no_gate", "no_recheck"}
     \/ ~marked[m] /\ (BothBypass \/ (kind[m] = "message" /\ allowed))

Init ==
  /\ n = 0
  /\ from = [m \in Msgs |-> "a"] /\ kind = [m \in Msgs |-> "none"]
  /\ marked = [m \in Msgs |-> FALSE] /\ state = [m \in Msgs |-> "none"]
  /\ order = [m \in Msgs |-> 0] /\ cleared = [m \in Msgs |-> "none"]
  /\ handover = [m \in Msgs |-> "none"] /\ returned = [m \in Msgs |-> FALSE]
  /\ allowed = FALSE /\ unattended = 0
  /\ bypass \in [Projects -> BOOLEAN]
  /\ live = [p \in Projects |-> TRUE]
  /\ given = [p \in Projects |-> <<>>] /\ claimed = [p \in Projects |-> {}]
  /\ held = [p \in Projects |-> {}] /\ resent = [p \in Projects |-> {}]
  /\ flight = [p \in Projects |-> 0] /\ picked = [p \in Projects |-> FALSE]
  /\ crashes = 0 /\ changes = 0
  /\ took = [p \in Projects |-> <<>>] /\ approved = [m \in Msgs |-> FALSE]
  /\ streak = 0 /\ ungated = FALSE /\ early = FALSE

(* send_lead_message: one transaction stores the row and, when the gate lets it, clears it. *)
Send(p, k, mark) ==
  /\ n < MaxMsgs /\ live[p]
  /\ LET m == n + 1
         by == Gate(k, mark) IN
     /\ n' = m
     /\ from' = [from EXCEPT ![m] = p] /\ kind' = [kind EXCEPT ![m] = k]
     /\ marked' = [marked EXCEPT ![m] = mark]
     /\ handover' = [handover EXCEPT ![m] = IF k = "handover" THEN "offered" ELSE "none"]
     /\ cleared' = [cleared EXCEPT ![m] = IF by = "wait" THEN "none" ELSE by]
     /\ state' = [state EXCEPT ![m] = IF by = "wait" THEN "waiting" ELSE "sending"]
     /\ order' = [order EXCEPT ![m] = IF by = "wait" THEN 0 ELSE NextOrder]
     /\ unattended' = IF by = "wait" THEN unattended ELSE unattended + 1
     /\ streak' = IF by = "wait" THEN streak ELSE streak + 1
  /\ UNCHANGED <<returned, allowed, bypass, live, box, crashes, changes, approved, ungated, early>>

(* The same transaction that moves a handover stores the report of it (tell_asker). With no slot
   left the model leaves the report out: reports take no part in any rule here. *)
Report(p) ==
  IF n < MaxMsgs
  THEN LET m == n + 1 IN
       /\ n' = m
       /\ from' = [from EXCEPT ![m] = p] /\ kind' = [kind EXCEPT ![m] = "report"]
       /\ cleared' = [cleared EXCEPT ![m] = "report"]
       /\ order' = [order EXCEPT ![m] = NextOrder]
       /\ state' = [state EXCEPT ![m] = "sending"]
  ELSE UNCHANGED <<n, from, kind, cleared, order, state>>

(* decide_lead_review, from the user's connection only. lead_approves lets a Lead make the call:
   the row changes the same way, but no user approved anything. *)
Decide(m, byUser) ==
  /\ m \in Existing
  /\ byUser \/ Design = "lead_approves"
  /\ approved' = [approved EXCEPT ![m] = byUser]
  /\ unattended' = 0 /\ streak' = IF byUser THEN 0 ELSE streak
  /\ \/ /\ state[m] = "waiting"
        /\ state' = [state EXCEPT ![m] = "sending"]
        /\ order' = [order EXCEPT ![m] = NextOrder]
        /\ cleared' = [cleared EXCEPT ![m] = "user"]
        /\ allowed' \in IF kind[m] = "message" /\ ~marked[m] /\ byUser THEN {allowed, TRUE} ELSE {allowed}
        /\ UNCHANGED <<n, from, kind, handover>>
     \/ /\ handover[m] = "sent_back"
        /\ handover' = [handover EXCEPT ![m] = "offered"]
        /\ Report(from[m])
        /\ UNCHANGED allowed
  /\ UNCHANGED <<marked, returned, bypass, live, box, crashes, changes, ungated, early>>

Decline(m) ==
  /\ m \in Existing
  /\ unattended' = 0 /\ streak' = 0
  /\ \/ /\ state[m] = "waiting"
        /\ state' = [state EXCEPT ![m] = "declined"]
        /\ handover' = [handover EXCEPT ![m] = IF @ = "none" THEN @ ELSE "declined"]
     \/ /\ handover[m] = "sent_back"
        /\ handover' = [handover EXCEPT ![m] = "declined"]
        /\ UNCHANGED state
  /\ UNCHANGED <<n, from, kind, marked, order, cleared, returned, allowed, bypass, live, box,
                 crashes, changes, approved, ungated, early>>

(* allow_lead_thread, and a person changing a Lead's permission mode. Each takes the write side of
   lead_clearance, so none falls inside HandOver's or Relaunch's one step. *)
ChangeRules ==
  /\ changes < MaxChanges /\ changes' = changes + 1
  /\ \/ allowed /\ allowed' = FALSE /\ UNCHANGED bypass
     \/ \E p \in Projects : bypass' = [bypass EXCEPT ![p] = ~@] /\ UNCHANGED allowed
  /\ UNCHANGED <<n, from, kind, marked, state, order, cleared, handover, returned, unattended,
                 live, box, crashes, approved, streak, ungated, early>>

(* replaced: the sender takes a message back for a newer one. Removing a project does it to every
   message still open. The held row goes with it; a harness that has it already reads it. *)
Withdraw(m) ==
  /\ m \in Existing /\ changes < MaxChanges /\ changes' = changes + 1
  /\ kind[m] # "report" /\ state[m] \in {"waiting", "sending"}
  /\ state' = [state EXCEPT ![m] = "declined"]
  /\ handover' = [handover EXCEPT ![m] = IF @ = "none" THEN @ ELSE "declined"]
  /\ held' = [held EXCEPT ![Other(from[m])] = @ \ {m}]
  /\ resent' = [resent EXCEPT ![Other(from[m])] = @ \ {m}]
  /\ UNCHANGED <<n, from, kind, marked, order, cleared, returned, rules, bypass, live, given,
                 claimed, flight, picked, crashes, took, approved, ungated, early>>

Owed(p) == {m \in Existing : from[m] = Other(p) /\ state[m] = "sending"}
Next1(p) == CHOOSE m \in Owed(p) : \A o \in Owed(p) : order[m] <= order[o]
With(p, m) == live[p] /\ m \in claimed[p]

(* pull_back, lead_post.rs: a message no longer cleared goes back to the user and its held row goes
   with it, unless a running harness has it. *)
PullBack(p) ==
  /\ Owed(p) # {} /\ flight[p] = 0
  /\ LET m == Next1(p) IN
     /\ ~MayGo(m) /\ (~With(p, m) \/ Design = "pulled_from_live")
     /\ state' = [state EXCEPT ![m] = "waiting"]
     /\ cleared' = [cleared EXCEPT ![m] = "none"] /\ order' = [order EXCEPT ![m] = 0]
     /\ held' = [held EXCEPT ![p] = @ \ {m}] /\ resent' = [resent EXCEPT ![p] = @ \ {m}]
  /\ UNCHANGED <<n, from, kind, marked, handover, returned, rules, bypass, live, given, claimed,
                 flight, picked, crashes, changes, took, approved, ungated, early>>

(* post_next: the oldest cleared message. Starting its Lead can take a minute, and anything may
   change before HandOver. *)
Pick(p) ==
  /\ Owed(p) # {} /\ flight[p] = 0
  /\ \E m \in (IF Design = "any_order" THEN Owed(p) ELSE {Next1(p)}) :
     /\ MayGo(m) \/ With(p, m)
     /\ flight' = [flight EXCEPT ![p] = m] /\ picked' = [picked EXCEPT ![p] = TRUE]
  /\ UNCHANGED <<n, from, kind, marked, state, order, cleared, handover, returned, rules, bypass,
                 live, given, claimed, held, resent, crashes, changes, took, approved, ungated, early>>

(* SessionService::send with a letter: under one read guard, clear_letter loads the row again and
   checks it, and the harness takes it, its id the nonce that keeps it from being given twice. *)
HandOver(p) ==
  /\ flight[p] # 0 /\ picked[p] /\ live[p]
  /\ picked' = [picked EXCEPT ![p] = FALSE]
  /\ LET m == flight[p] IN
     \/ /\ m \in claimed[p] /\ Design # "no_claim"
        /\ UNCHANGED <<state, given, claimed, held, flight, ungated>>
     \/ /\ m \notin claimed[p] \/ Design = "no_claim"
        /\ MayGo(m) \/ Design = "check_apart"
        /\ given' = [given EXCEPT ![p] =
             IF Design = "held_only" /\ m \in resent[p] THEN @ ELSE Append(@, m)]
        /\ claimed' = [claimed EXCEPT ![p] = @ \cup {m}]
        /\ held' = [held EXCEPT ![p] = @ \cup {m}]
        /\ ungated' = (ungated \/ ~Legit(m))
        /\ state' = IF Design = "delivered_on_send" THEN [state EXCEPT ![m] = "delivered"] ELSE state
        /\ UNCHANGED flight
     \/ /\ m \notin claimed[p] \/ Design = "no_claim"
        /\ ~MayGo(m) /\ Design # "check_apart"
        /\ flight' = [flight EXCEPT ![p] = 0]
        /\ UNCHANGED <<state, given, claimed, held, ungated>>
  /\ UNCHANGED <<n, from, kind, marked, order, cleared, handover, returned, rules, bypass, live,
                 resent, crashes, changes, took, approved, early>>

(* The postman, a person's message, the restart waker or the sweep after a restart launches that
   Lead: held::resend gives the harness each row held for it, once, past the same check. *)
Relaunch(p) ==
  /\ ~live[p]
  /\ LET again == {m \in held[p] \ resent[p] : MayGo(m) \/ Design = "resend_unchecked"} IN
     /\ live' = [live EXCEPT ![p] = TRUE]
     /\ given' = [given EXCEPT ![p] = IF again = {} THEN <<>> ELSE <<CHOOSE x \in again : TRUE>>]
     /\ claimed' = [claimed EXCEPT ![p] = again]
     /\ held' = [held EXCEPT ![p] = again]
     /\ resent' = [resent EXCEPT ![p] = @ \cup again]
     /\ ungated' = (ungated \/ \E m \in again : ~Legit(m))
  /\ UNCHANGED <<n, from, kind, marked, state, order, cleared, handover, returned, rules, bypass,
                 flight, picked, crashes, changes, took, approved, early>>
Start(p) == picked[p] /\ Relaunch(p)

(* A harness shows a message before it reads it. Only a broken design counts that. *)
Show(p) ==
  /\ Design = "delivered_on_show" /\ live[p] /\ given[p] # <<>> /\ state[Head(given[p])] = "sending"
  /\ state' = [state EXCEPT ![Head(given[p])] = "delivered"]
  /\ UNCHANGED <<n, from, kind, marked, order, cleared, handover, returned, rules, bypass, live, box,
                 crashes, changes, approved, ungated, early>>

(* The harness reads the next message, and the server hears it: note_letter_read. *)
Read(p) ==
  /\ live[p] /\ given[p] # <<>>
  /\ LET m == Head(given[p]) IN
     /\ took' = [took EXCEPT ![p] = Append(@, m)]
     /\ given' = [given EXCEPT ![p] = Tail(@)]
     /\ \/ /\ state' = [state EXCEPT ![m] = IF @ = "sending" THEN "delivered" ELSE @]
           /\ held' = [held EXCEPT ![p] = @ \ {m}]
           /\ UNCHANGED <<live, claimed, flight, picked, crashes>>
        \/ (* it dies in between: the read is real, and nothing says so *)
           /\ Gap /\ crashes < MaxCrashes /\ crashes' = crashes + 1
           /\ live' = [live EXCEPT ![p] = FALSE] /\ claimed' = [claimed EXCEPT ![p] = {}]
           /\ flight' = [flight EXCEPT ![p] = 0] /\ picked' = [picked EXCEPT ![p] = FALSE]
           /\ UNCHANGED <<state, held>>
  /\ UNCHANGED <<n, from, kind, marked, order, cleared, handover, returned, rules, bypass,
                 resent, changes, approved, ungated, early>>

(* post_next sees that the message it waits on is no longer sending. *)
Settle(p) ==
  /\ flight[p] # 0 /\ state[flight[p]] # "sending"
  /\ flight' = [flight EXCEPT ![p] = 0] /\ picked' = [picked EXCEPT ![p] = FALSE]
  /\ UNCHANGED <<n, from, kind, marked, state, order, cleared, handover, returned, rules, bypass, live,
                 given, claimed, held, resent, crashes, changes, took, approved, ungated, early>>

(* A Lead's harness dies; its postman sees it gone and starts the message over. *)
LeadDies(p) ==
  /\ Crashes /\ live[p] /\ crashes < MaxCrashes /\ crashes' = crashes + 1
  /\ live' = [live EXCEPT ![p] = FALSE]
  /\ given' = [given EXCEPT ![p] = <<>>] /\ claimed' = [claimed EXCEPT ![p] = {}]
  /\ flight' = [flight EXCEPT ![p] = 0] /\ picked' = [picked EXCEPT ![p] = FALSE]
  /\ UNCHANGED <<n, from, kind, marked, state, order, cleared, handover, returned, rules, bypass,
                 held, resent, changes, took, approved, ungated, early>>

(* Another engine takes the seat: the rows held for the old session stay with it. *)
SwitchEngine(p) ==
  /\ Crashes /\ crashes < MaxCrashes /\ crashes' = crashes + 1
  /\ live' = [live EXCEPT ![p] = TRUE]
  /\ given' = [given EXCEPT ![p] = <<>>] /\ claimed' = [claimed EXCEPT ![p] = {}]
  /\ held' = [held EXCEPT ![p] = {}] /\ resent' = [resent EXCEPT ![p] = {}]
  /\ flight' = [flight EXCEPT ![p] = 0] /\ picked' = [picked EXCEPT ![p] = FALSE]
  /\ UNCHANGED <<n, from, kind, marked, state, order, cleared, handover, returned, rules, bypass,
                 changes, took, approved, ungated, early>>

ServerDies ==
  /\ Crashes /\ crashes < MaxCrashes /\ crashes' = crashes + 1
  /\ live' = [p \in Projects |-> FALSE]
  /\ given' = [p \in Projects |-> <<>>] /\ claimed' = [p \in Projects |-> {}]
  /\ flight' = [p \in Projects |-> 0] /\ picked' = [p \in Projects |-> FALSE]
  /\ UNCHANGED <<n, from, kind, marked, state, order, cleared, handover, returned, rules, bypass,
                 held, resent, changes, took, approved, ungated, early>>

(* update_lead_handover, by the Lead that read it. *)
Knows(m) == m \in Range(took[Other(from[m])]) /\ live[Other(from[m])]
Answer(m) ==
  /\ Handovers /\ m \in Existing /\ kind[m] = "handover" /\ Knows(m) /\ state[m] # "waiting"
  /\ \/ /\ handover[m] = "offered" \/ (Design = "accept_waiting" /\ handover[m] = "sent_back")
        /\ handover' = [handover EXCEPT ![m] = "accepted"]
        /\ early' = (early \/ handover[m] = "sent_back" \/ (marked[m] /\ ~approved[m])
                           \/ (returned[m] /\ ~approved[m]))
        /\ UNCHANGED <<returned, approved, unattended, streak>>
     \/ /\ handover[m] = "offered" /\ ~returned[m]
        /\ handover' = [handover EXCEPT ![m] = "sent_back"]
        /\ returned' = [returned EXCEPT ![m] = TRUE]
        (* an approval given before it was sent does not cover what the receiver found *)
        /\ approved' = [approved EXCEPT ![m] = FALSE]
        /\ UNCHANGED <<early, unattended, streak>>
     \/ /\ handover[m] = "offered"
        /\ handover' = [handover EXCEPT ![m] = "declined"]
        /\ UNCHANGED <<returned, approved, early, unattended, streak>>
     \/ (* queue_start and done in a workstream, or the user removes the item *)
        /\ handover[m] = "accepted"
        /\ \/ handover' = [handover EXCEPT ![m] = "done"] /\ unattended' = 0 /\ streak' = 0
           \/ handover' = [handover EXCEPT ![m] = "removed"] /\ UNCHANGED <<unattended, streak>>
        /\ UNCHANGED <<returned, approved, early>>
  /\ Report(Other(from[m]))
  /\ UNCHANGED <<marked, allowed, bypass, live, box, crashes, changes, ungated>>

Next ==
  \/ \E p \in Projects, mark \in BOOLEAN :
       \/ Send(p, "message", mark)
       \/ Handovers /\ Send(p, "handover", mark)
  \/ \E m \in Msgs : Decide(m, TRUE) \/ Decide(m, FALSE) \/ Decline(m) \/ Withdraw(m) \/ Answer(m)
  \/ ChangeRules \/ ServerDies
  \/ \E p \in Projects : PullBack(p) \/ Pick(p) \/ HandOver(p) \/ Relaunch(p) \/ Show(p) \/ Read(p)
                         \/ Settle(p) \/ LeadDies(p) \/ SwitchEngine(p)

Spec == Init /\ [][Next]_vars
             /\ \A p \in Projects : /\ WF_vars(PullBack(p)) /\ WF_vars(Pick(p)) /\ WF_vars(HandOver(p))
                                   /\ WF_vars(Start(p)) /\ WF_vars(Read(p)) /\ WF_vars(Settle(p))

TypeOK ==
  /\ Design \in Designs
  /\ n \in 0..MaxMsgs
  /\ \A m \in Existing : state[m] \in {"waiting", "sending", "delivered", "declined"}
  /\ \A m \in Existing : (state[m] = "sending") => order[m] > 0

(* Each Lead reads a message once. *)
ReadOnce == \A p \in Projects : Cardinality(Range(took[p])) = Len(took[p])

(* A Lead reads messages in the order they were cleared. *)
InOrder == \A p \in Projects : \A i, j \in 1..Len(took[p]) :
  (i < j /\ order[took[p][i]] > 0 /\ order[took[p][j]] > 0) => order[took[p][i]] <= order[took[p][j]]

(* Nothing is called delivered that no Lead read. *)
DeliveredWasRead == \A m \in Existing : state[m] = "delivered" => m \in Range(took[Other(from[m])])

(* Nothing reaches a Lead that was withdrawn, or that the user's rules do not let go then. *)
OnlyWhatMayGo == ~ungated

(* What waits for the user is with no Lead: not read, and not on its way. *)
WaitsUnread == \A m \in Existing : state[m] = "waiting" =>
  m \notin Range(took[Other(from[m])]) \cup Range(given[Other(from[m])])

(* No handover is accepted while it waits for the user. *)
NoEarlyStart == ~early

(* Two Leads left alone stop. *)
Bounded == streak <= Cap

(* Every cleared message is settled: read, held back for the user, or declined. *)
NeverLost == \A m \in Msgs : (state[m] = "sending") ~> (state[m] # "sending")
=============================================================================
