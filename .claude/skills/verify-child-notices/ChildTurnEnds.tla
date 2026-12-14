---------------------------- MODULE ChildTurnEnds ----------------------------
(* How a session child's "finished its turn" notice comes into existence for its   *)
(* spawner (notices.rs): the child's actor ending turns and broadcasting           *)
(* SessionRevised with the turn it closed, the notice worker's on_event and        *)
(* take_halt, the halt mark the actor sets as it cuts the spawner's kill or        *)
(* interrupt (forwarder.rs ActorState::cut, through AgentControlService::cut), the *)
(* spawner's waits (awaiting / awaited), a broadcast lag and its resync, and a     *)
(* server restart. Delivery stops at the guard check (`SessionIdle`);              *)
(* LeadNotices.tla in verify-native-chat covers what happens to a held row after *)
(* that.                                                                           *)
(* One child, one spawner, and an ancestor of the spawner (the Lead) that may      *)
(* also halt the child.                                                            *)
EXTENDS Integers, Sequences, FiniteSets

CONSTANTS
  MaxTurns,     \* turns the child runs
  MaxHalts,     \* halting calls (kill_session, interrupt_session, message_session with interrupt)
  Halters,      \* who may call halting: "spawner", and "ancestor" (a Lead over the spawner)
  MaxWaits,     \* wait_session calls by the spawner
  MaxIdle,      \* revisions committed while the child is idle (a kill's exit, a relaunch)
  MaxLags,      \* broadcast lags (RecvError::Lagged)
  MaxRestarts,  \* server restarts
  Old,          \* TRUE: the code before the fixes, a broken variant (halting stamped now_ms()
                \* after is_idle, for any caller; take_halt matched by time)
  OldGrace,     \* TRUE: the code before finding 4's fix, a broken variant (a wait's grace
                \* covered any turn end, not just the ones it handed)
  OldExpiry     \* TRUE: the code before finding 14's fix, a broken variant (what a wait handed
                \* was forgotten after WAIT_GRACE, before a queued notice was delivered)

Turns == 1..MaxTurns
Max(a, b) == IF a >= b THEN a ELSE b
Kinds == {"interrupt", "message", "kill"}
None == 0

VARIABLES
  clock,       \* now_ms, as a counter: each stamp takes the next value
  working,     \* the actor's in_turn (forwarder.rs open_turn / close_turn)
  live,        \* the child's process runs
  turn,        \* turns started so far; the running or last ended one
  interrupt,   \* who interrupted or killed the running turn: "none", "spawner", "ancestor"
  q,           \* broadcast events the worker has not read yet
  halted,      \* ChildNotices.halted for the child: None, or the mark
  wch,         \* the worker's `children` entry: "none", "idle" or "working"
  hpc,         \* the halting call: "none", "stamp", "act", "settle", "send"
  hkind, hwho,
  wlive,       \* a wait is running (awaited's live count)
  grace,       \* the newest turn that reached the spawner, by a wait that returned the child
               \* idle or by its notice, or 0 (`Told::newest`; OldExpiry: a wait's, for
               \* WAIT_GRACE only)
  pending,     \* turns whose notice was handed to notify_spawner_guarded, not yet delivered
  heard,       \* notices the spawner read, per turn
  late,        \* turns whose notice the spawner read after a wait had handed them over
  ended,       \* turns that ended
  cut,         \* turns the spawner's own interrupt or kill ended
  claimed,     \* turns a spawner's halting saw running (it meant to cut them)
  handed,      \* turns ended before a wait returned the child idle (it handed the spawner its state)
  lagged,      \* turns with an event the worker lost to a lag
  byRestart,   \* turns a restart ended, or whose event or notice a restart lost
  halts, waits, idles, lags, restarts

vars == <<clock, working, live, turn, interrupt, q, halted, wch, hpc, hkind, hwho,
          wlive, grace, pending, heard, late, ended, cut, claimed, handed, lagged,
          byRestart, halts, waits, idles, lags, restarts>>

ghosts == <<heard, late, ended, cut, claimed, handed, lagged, byRestart>>

\* SessionRevised: `c` is closed_turn, the turn this revision closed (handle_event_inner reads
\* turn_started_at before close_turn), or None.
Rev(w, t, c) == [k |-> "rev", w |-> w, at |-> clock + 1, t |-> t, c |-> c]
Exit(t) == [k |-> "exit", w |-> FALSE, at |-> clock + 1, t |-> t, c |-> None]

\* ChildNotices::awaited, asked about the end of turn t: a live wait, or one that returned idle.
\* It covers only the turns that opened before the wait's last look (ChildTurn: a session's
\* opening time, a terminal's count). OldGrace: any turn end.
Awaited(t) == wlive \/ (grace /= 0 /\ (OldGrace \/ t <= grace))

Init ==
  /\ clock = 0 /\ working = FALSE /\ live = TRUE /\ turn = 0 /\ interrupt = "none"
  /\ q = <<>> /\ halted = None /\ wch = "none"
  /\ hpc = "none" /\ hkind = "interrupt" /\ hwho = "spawner"
  /\ wlive = FALSE /\ grace = 0 /\ pending = {}
  /\ heard = [t \in Turns |-> 0] /\ late = {} /\ ended = {} /\ cut = {} /\ claimed = {}
  /\ handed = {} /\ lagged = {} /\ byRestart = {}
  /\ halts = 0 /\ waits = 0 /\ idles = 0 /\ lags = 0 /\ restarts = 0

\* The actor opens a turn for a message (the person's, the spawner's, a queued one) and
\* announce_revision broadcasts SessionRevised { working: true, at: now_ms() }.
Open ==
  /\ live /\ ~working /\ turn < MaxTurns
  /\ working' = TRUE /\ turn' = turn + 1
  /\ q' = Append(q, Rev(TRUE, turn + 1, None)) /\ clock' = clock + 1

StartTurn ==
  /\ hpc /= "send"
  /\ Open
  /\ UNCHANGED <<live, interrupt, halted, wch, hpc, hkind, hwho, wlive, grace,
                 pending, ghosts, halts, waits, idles, lags, restarts>>

\* TurnDone: handle_event_inner's close_turn, the persist, then announce_revision stamps `at`.
\* The actor answers rev_state only between events, so this is one step to is_idle.
EndTurn ==
  /\ live /\ working
  /\ working' = FALSE /\ interrupt' = "none"
  /\ q' = Append(q, Rev(FALSE, turn, turn)) /\ clock' = clock + 1
  /\ ended' = ended \cup {turn}
  /\ cut' = IF interrupt = "spawner" THEN cut \cup {turn} ELSE cut
  /\ UNCHANGED <<live, turn, halted, wch, hpc, hkind, hwho, wlive, grace, pending,
                 heard, late, claimed, handed, lagged, byRestart, halts, waits, idles, lags, restarts>>

\* A commit while idle still announces a revision, with working: false.
IdleCommit ==
  /\ live /\ ~working /\ idles < MaxIdle
  /\ idles' = idles + 1
  /\ q' = Append(q, Rev(FALSE, turn, None)) /\ clock' = clock + 1
  /\ UNCHANGED <<working, live, turn, interrupt, halted, wch, hpc, hkind, hwho, wlive,
                  grace, pending, ghosts, halts, waits, lags, restarts>>

\* AgentControlService::cut, from kill_session / interrupt_session (dispatch.rs) or
\* message_session with interrupt (spawn.rs, which reads is_idle first and only `halting`s an
\* idle child): `halting` checks the caller is the spawner and forgets its relays. Old:
\* halting read is_idle and stamped the mark after it, for any caller.
\* A spawner blocked on its own question makes no tool call, so it never halts mid-ask here.
HaltBegin(who, kind) ==
  /\ hpc = "none" /\ halts < MaxHalts /\ live
  /\ halts' = halts + 1 /\ hkind' = kind /\ hwho' = who
  /\ hpc' = IF working /\ Old THEN "stamp" ELSE "act"
  /\ claimed' = IF working /\ who = "spawner" THEN claimed \cup {turn} ELSE claimed
  /\ UNCHANGED <<clock, working, live, turn, interrupt, q, halted, wch, wlive, grace,
                 pending, heard, late, ended, cut, handed, lagged, byRestart, waits, idles, lags,
                 restarts>>

\* Old: ChildNotices::halt stamped now_ms() after is_idle returned.
HaltStamp ==
  /\ hpc = "stamp"
  /\ hpc' = "act" /\ halted' = clock + 1 /\ clock' = clock + 1
  /\ UNCHANGED <<working, live, turn, interrupt, q, wch, hkind, hwho, wlive,
                 grace, pending, ghosts, halts, waits, idles, lags, restarts>>

\* The cut: SessionActors::cut sends Control::Cut, and the actor, between events, reads
\* turn_started_at, runs on_cut (ChildNotices::halt with that turn, only for the spawner),
\* then driver.interrupt() or driver.kill(); one step. Between turns there is no turn to
\* mark and the interrupt is a no-op. The message path settles, then sends.
HaltAct ==
  /\ hpc = "act"
  /\ LET marks == ~Old /\ working /\ hwho = "spawner" IN
     /\ halted' = IF marks THEN turn ELSE halted
     /\ claimed' = IF marks THEN claimed \cup {turn} ELSE claimed
  /\ CASE hkind = "interrupt" ->
            /\ interrupt' = IF working THEN hwho ELSE interrupt
            /\ hpc' = "none"
            /\ UNCHANGED <<clock, working, live, q, ended, cut>>
       [] hkind = "message" ->
            /\ interrupt' = IF working THEN hwho ELSE interrupt
            /\ hpc' = IF working THEN "settle" ELSE "send"
            /\ UNCHANGED <<clock, working, live, q, ended, cut>>
       [] OTHER ->
            \* The process dies: the Exited event closes any turn, commits (announce_revision,
            \* working: false), then SessionLifecycle Killed follows.
            /\ live' = FALSE /\ working' = FALSE /\ interrupt' = "none" /\ hpc' = "none"
            /\ q' = q \o <<Rev(FALSE, turn, IF working THEN turn ELSE None), Exit(turn)>>
            /\ clock' = clock + 1
            /\ ended' = IF working THEN ended \cup {turn} ELSE ended
            /\ cut' = IF working /\ hwho = "spawner" THEN cut \cup {turn} ELSE cut
  /\ UNCHANGED <<turn, wch, hkind, hwho, wlive, grace, pending, heard, late,
                 handed, lagged, byRestart, halts, waits, idles, lags, restarts>>

\* message_session polls is_idle until the interrupted turn settles.
HaltSettle ==
  /\ hpc = "settle" /\ ~working
  /\ hpc' = "send"
  /\ UNCHANGED <<clock, working, live, turn, interrupt, q, halted, wch, hkind, hwho,
                 wlive, grace, pending, ghosts, halts, waits, idles, lags, restarts>>

\* Then sends its message, which opens the next turn.
HaltSend ==
  /\ hpc = "send"
  /\ hpc' = "none"
  /\ IF live /\ ~working /\ turn < MaxTurns
     THEN Open
     ELSE UNCHANGED <<working, turn, q, clock>>
  /\ UNCHANGED <<live, interrupt, halted, wch, hkind, hwho, wlive, grace,
                 pending, ghosts, halts, waits, idles, lags, restarts>>

\* wait_session: awaiting() registers the wait; returned(idle) on the way out.
WaitStart ==
  /\ ~wlive /\ waits < MaxWaits
  /\ wlive' = TRUE /\ waits' = waits + 1
  /\ UNCHANGED <<clock, working, live, turn, interrupt, q, halted, wch, hpc, hkind, hwho,
                 grace, pending, ghosts, halts, idles, lags, restarts>>

\* Only a wait that saw the child idle hands its caller the turn's end (Awaiting::returned);
\* it returns the latest reply, so it stands for every turn end before it.
WaitReturn ==
  /\ wlive /\ ~working
  /\ wlive' = FALSE /\ grace' = Max(grace, turn)
  /\ handed' = handed \cup ended
  /\ UNCHANGED <<clock, working, live, turn, interrupt, q, halted, wch, hpc, hkind, hwho,
                  pending, heard, late, ended, cut, claimed, lagged, byRestart, halts, waits,
                 idles, lags, restarts>>

\* OldExpiry: WAIT_GRACE passes and awaited() prunes the entry. The code keeps it.
GraceEnds ==
  /\ OldExpiry /\ grace /= 0 /\ grace' = 0
  /\ UNCHANGED <<clock, working, live, turn, interrupt, q, halted, wch, hpc, hkind, hwho,
                 wlive, pending, ghosts, halts, waits, idles, lags, restarts>>

\* take_halt(child, closed_turn): the mark names a turn; the end of that turn is cut, and the
\* end of a later one lets an earlier mark go unspent. A revision that closed no turn leaves
\* it. Old: take_halt(child, at) spent the mark on any turn end at or after it.
Cuts(e) == IF Old THEN halted /= None /\ e.at >= halted ELSE e.c /= None /\ halted = e.c
TakeHalt(e) ==
  IF Old
  THEN IF Cuts(e) THEN None ELSE halted
  ELSE IF e.c /= None /\ halted /= None /\ halted <= e.c THEN None ELSE halted

\* spawn_worker's loop: one event through on_event. A turn end it does not cut goes to
\* notice_turn_end, which skips it while the spawner awaits the child. A turn end is a
\* working: false revision of a child it saw working that closed a turn (Old: any).
WorkerStep ==
  /\ q /= <<>>
  /\ LET e == Head(q) IN
     /\ q' = Tail(q)
     /\ CASE e.k = "exit" ->
               \* SessionLifecycle Killed: drop_halt, children.remove
               /\ halted' = None /\ wch' = "none" /\ UNCHANGED pending
          [] e.w ->
               /\ wch' = "working" /\ UNCHANGED <<halted, pending>>
          [] OTHER ->
               LET was == wch = "working" IN
               /\ wch' = IF wch = "none" THEN "none" ELSE "idle"
               /\ halted' = TakeHalt(e)
               /\ pending' = IF was /\ (Old \/ e.c /= None) /\ ~Cuts(e) /\ ~Awaited(e.t) /\ e.t > 0
                             THEN pending \cup {e.t} ELSE pending
  /\ UNCHANGED <<clock, working, live, turn, interrupt, hpc, hkind, hwho, wlive,
                 grace, ghosts, halts, waits, idles, lags, restarts>>

\* RecvError::Lagged: the oldest events are gone, then resync. resync keeps the entries of
\* live sessions as they were and lets the missed turn ends go; halt marks stay.
Lag ==
  /\ lags < MaxLags /\ q /= <<>>
  /\ \E n \in 1..Len(q) :
       /\ q' = SubSeq(q, n + 1, Len(q))
       /\ lagged' = lagged \cup {q[i].t : i \in 1..n}
  /\ lags' = lags + 1
  /\ wch' = IF live THEN wch ELSE "none"
  /\ UNCHANGED <<clock, working, live, turn, interrupt, halted, hpc, hkind, hwho, wlive,
                 grace, pending, heard, late, ended, cut, claimed, handed, byRestart, halts, waits,
                 idles, restarts>>

\* The waiter delivers the notice once the spawner is idle, often at the end of the very turn
\* whose wait returned the child: NoticeGuard::SessionIdle drops it when a wait or an earlier
\* notice covers its turn, and NoticeGuard::claim marks its turn as told. The child's line
\* (Place) sends its notices oldest first, which is what lets one newest turn stand for all.
Deliver(t) ==
  /\ t \in pending /\ \A u \in pending : t <= u
  /\ pending' = pending \ {t}
  /\ heard' = IF Awaited(t) THEN heard ELSE [heard EXCEPT ![t] = @ + 1]
  /\ late' = IF ~Awaited(t) /\ t \in handed THEN late \cup {t} ELSE late
  /\ grace' = IF Awaited(t) \/ OldExpiry THEN grace ELSE Max(grace, t)
  /\ UNCHANGED <<clock, working, live, turn, interrupt, q, halted, wch, hpc, hkind, hwho,
                 wlive, ended, cut, claimed, handed, lagged, byRestart, halts,
                 waits, idles, lags, restarts>>

\* ChildNotices::lock's prune: once the worker read the child's end (child_gone, or a lag's
\* keep_children) and its line is empty, with no wait running, its entry goes.
Prune ==
  /\ ~OldExpiry /\ grace /= 0 /\ ~live /\ ~wlive /\ pending = {}
  /\ \A i \in DOMAIN q : q[i].k /= "exit"
  /\ grace' = 0
  /\ UNCHANGED <<clock, working, live, turn, interrupt, q, halted, wch, hpc, hkind, hwho,
                 wlive, pending, ghosts, halts, waits, idles, lags, restarts>>

\* Shutdown stops the worker, then kills every session; ChildNotices is memory. The restart
\* wake (RestartWake.tla) owns the turns it cut, and LeadNotices.tla the held rows.
Restart ==
  /\ restarts < MaxRestarts
  /\ restarts' = restarts + 1
  /\ byRestart' = byRestart \cup {q[i].t : i \in DOMAIN q} \cup pending
                  \cup (IF working THEN {turn} ELSE {})
                  \cup (IF wlive THEN ended ELSE {})   \* the wait it killed would have handed them
  /\ ended' = IF working THEN ended \cup {turn} ELSE ended
  /\ working' = FALSE /\ interrupt' = "none" /\ q' = <<>> /\ halted' = None /\ wch' = "none"
  /\ hpc' = "none" /\ wlive' = FALSE /\ grace' = 0 /\ pending' = {}
  /\ UNCHANGED <<clock, live, turn, hkind, hwho, heard, late, cut, claimed, handed, lagged,
                 halts, waits, idles, lags>>

Quiet == q = <<>> /\ pending = {} /\ hpc = "none" /\ ~wlive

Done == Quiet /\ UNCHANGED vars

Next ==
  \/ StartTurn \/ EndTurn \/ IdleCommit
  \/ \E who \in Halters, kind \in Kinds : HaltBegin(who, kind)
  \/ HaltStamp \/ HaltAct \/ HaltSettle \/ HaltSend
  \/ WaitStart \/ WaitReturn \/ GraceEnds \/ Prune
  \/ WorkerStep \/ Lag \/ Restart
  \/ \E t \in Turns : Deliver(t)
  \/ Done

Spec == Init /\ [][Next]_vars

TypeOK ==
  /\ working \in BOOLEAN /\ live \in BOOLEAN /\ turn \in 0..MaxTurns
  /\ interrupt \in {"none", "spawner", "ancestor"}
  /\ wch \in {"none", "idle", "working"} /\ grace \in 0..MaxTurns
  /\ hpc \in {"none", "stamp", "act", "settle", "send"}
  /\ pending \subseteq Turns /\ ended \subseteq Turns /\ cut \subseteq ended
  /\ heard \in [Turns -> Nat]

\* The spawner reads each turn end of its child at most once.
NoticeOnce == \A t \in Turns : heard[t] <= 1

\* It never reads the end of a turn its own interrupt or kill cut short.
NoCutNotice == \A t \in cut : heard[t] = 0

\* Once everything settles, every turn end the spawner did not set out to cut has reached it
\* exactly once, unless a wait returned it, a lag lost it (resync lets those go), or a
\* restart cut it.
NoStaleHalt ==
  Quiet =>
    \A t \in ended \ (claimed \cup handed \cup lagged \cup byRestart) : heard[t] = 1

\* A turn end a wait handed the spawner is never noticed to it afterwards, however late its
\* queued notice comes due. (A notice read before a later wait returns the same turn is fine:
\* the spawner learns nothing twice from hyprlayer.)
NoWaitedNotice == late = {}

=============================================================================
