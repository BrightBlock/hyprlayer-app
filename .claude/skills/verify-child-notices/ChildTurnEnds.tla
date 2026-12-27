---------------------------- MODULE ChildTurnEnds ----------------------------
(* How a session child's "finished its turn" notice comes into existence for its   *)
(* spawner (notices.rs): the child's actor ending turns and broadcasting           *)
(* SessionRevised with the turn it closed, the notice worker's on_event and        *)
(* take_halt, the halt mark the actor sets as it cuts the spawner's kill or        *)
(* interrupt (forwarder.rs ActorState::cut, through AgentControlService::cut), the *)
(* spawner's waits (awaiting / awaited), a broadcast lag and its resync, and a     *)
(* server restart, and the follow-up the server sends after a stage's first turn  *)
(* (ship's /describe_pr: service.rs continue_first_turn, ChildNotices.continued).  *)
(* A notice's send to the spawner may fail, and a Lead's is then kept for its next  *)
(* launch (wake.rs deliver, keep_or_drop). LeadNotices.tla in verify-native-chat    *)
(* covers what happens to a held row after that.                                   *)
(* The harness may also start a turn no message opened, as claude does when its own  *)
(* background task lands (forwarder.rs Unopened, open_unprompted_turn).            *)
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
  OldExpiry,    \* TRUE: the code before finding 14's fix, a broken variant (what a wait handed
                \* was forgotten after WAIT_GRACE, before a queued notice was delivered)
  Followup,     \* TRUE: the child's stage owes a follow-up after its first turn (ship)
  MaxSelf,      \* turns the harness starts itself
  OldSelf,      \* TRUE: the code before finding 16's fix, a broken variant (only a message opened a
                \* turn, so the actor never saw one the harness started)
  MaxFails,     \* sends of a notice to the spawner that fail
  OldClaim,     \* TRUE: the code before finding 17's fix, a broken variant (a notice marked its turn
                \* told before its send, so a failed one read as already heard and was dropped)
  MaxNows,      \* messages the person sends now into a running turn
  OldNow,       \* TRUE: the code before finding 18's fix, a broken variant (the turn a send now cut
                \* closed like any other)
  OldFollowup   \* TRUE: the code before finding 15's fix, a broken variant (the first turn's
                \* end was told, and a wait returned, before the follow-up ran)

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
  cont,        \* ChildNotices.continued for the child: k "none" or "owed"; sent; first,
               \* "unseen", "seen" (the worker read the first close since the debt) or "passed" (and a
               \* later one before the send); held
  fpc,         \* the follow-up task: "wait", "send", "settle", "fail", "done"
  continued,   \* turns the follow-up continued: their report is the follow-up turn's
  fturn,       \* the follow-up's turn, or 0
  fq,          \* the follow-up is handed to the harness, its turn not yet open (no echo yet)
  earlyWait,   \* a wait returned the child idle with its first turn's reply as its latest
  superseded,  \* held first turn ends a newer one covers: told after a newer turn end reached
               \* the spawner (its guard drops them), or dropped as a newer end is told
  blind,       \* a lag's resync gave up holding a first close it may have lost
  own,         \* the harness runs a turn it started itself, with no row of it read yet
               \* (ActorState.unopened; OldSelf: until its end)
  early,       \* the spawner's cut landed while own held (Unopened.on_cut)
  selfs,       \* turns the harness started itself
  gap,         \* a send now cut the turn, and its message has not opened the next (ActorState.cut_short)
  gapCut,      \* the spawner's cut landed in that gap (CutShort.on_cut)
  nows,
  joined,      \* turns a send now cut whose work the next turn carries on
  sending,     \* the turn whose notice is being sent to the spawner, or 0
  known,       \* a wait had handed that turn over before its send began
  kept,        \* turns whose notice is held for the spawner's next launch
  fails,
  halts, waits, idles, lags, restarts

nowVars == <<gap, gapCut, nows, joined>>
selfVars == <<own, early, selfs, nowVars>>
sendVars == <<sending, known, kept, fails>>
vars == <<clock, working, live, turn, interrupt, q, halted, wch, hpc, hkind, hwho,
          wlive, grace, pending, heard, late, ended, cut, claimed, handed, lagged,
          byRestart, cont, fpc, continued, fturn, earlyWait, fq, superseded, blind, selfVars,
          sendVars, halts, waits, idles, lags, restarts>>

ghosts == <<heard, late, ended, cut, claimed, handed, lagged, byRestart, cont, fpc, continued,
            fturn, earlyWait, fq, superseded, blind>>

NoCont == [k |-> "none", sent |-> FALSE, first |-> "unseen", held |-> 0]

\* SessionRevised: `c` is closed_turn, the turn this revision closed (handle_event_inner reads
\* turn_started_at before close_turn), or None.
Rev(w, t, c) == [k |-> "rev", w |-> w, at |-> clock + 1, t |-> t, c |-> c]
Exit(t) == [k |-> "exit", w |-> FALSE, at |-> clock + 1, t |-> t, c |-> None]

\* ChildNotices::awaited, asked about the end of turn t: a live wait, or one that returned idle.
\* It covers only the turns that opened before the wait's last look (ChildTurn: a session's
\* opening time, a terminal's count). OldGrace: any turn end.
Awaited(t) == wlive \/ (grace /= 0 /\ (OldGrace \/ t <= grace))

\* No turn runs: the last one closed, or a send now cut it and its message is on its way.
Between == ~working \/ gap

\* The first turn that ended (one a send now cut goes on in the next).
First == IF ended = {} THEN None ELSE CHOOSE t \in ended : \A u \in ended : t <= u

Init ==
  /\ gap = FALSE /\ gapCut = FALSE /\ nows = 0 /\ joined = {}
  /\ clock = 0 /\ working = FALSE /\ live = TRUE /\ turn = 0 /\ interrupt = "none"
  /\ q = <<>> /\ halted = None /\ wch = "none"
  /\ hpc = "none" /\ hkind = "interrupt" /\ hwho = "spawner"
  /\ wlive = FALSE /\ grace = 0 /\ pending = {}
  /\ heard = [t \in Turns |-> 0] /\ late = {} /\ ended = {} /\ cut = {} /\ claimed = {}
  /\ handed = {} /\ lagged = {} /\ byRestart = {}
  \* send_first_turn's owe_followup runs before the first turn is sent.
  /\ cont = IF Followup THEN [NoCont EXCEPT !.k = "owed"] ELSE NoCont
  /\ fpc = IF Followup THEN "wait" ELSE "done"
  /\ continued = {} /\ fturn = 0 /\ earlyWait = FALSE /\ superseded = {} /\ fq = FALSE
  /\ blind = FALSE /\ own = FALSE /\ early = FALSE /\ selfs = 0
  /\ sending = 0 /\ known = FALSE /\ kept = {} /\ fails = 0
  /\ halts = 0 /\ waits = 0 /\ idles = 0 /\ lags = 0 /\ restarts = 0

\* The actor opens a turn for a message (the person's, the spawner's, a queued one) and
\* announce_revision broadcasts SessionRevised { working: true, at: now_ms() }.
\* await_followup reads the first turn's TurnDone before another turn opens (FollowupSees).
\* A cut that landed after a send now's marks the turn that opens (open_turn runs CutShort.on_cut).
Opened ==
  /\ working' = TRUE /\ turn' = turn + 1
  /\ q' = Append(q, Rev(TRUE, turn + 1, None)) /\ clock' = clock + 1
  /\ halted' = IF gapCut THEN turn + 1 ELSE halted
  /\ claimed' = IF gapCut THEN claimed \cup {turn + 1} ELSE claimed
  /\ gap' = FALSE /\ gapCut' = FALSE /\ UNCHANGED <<own, early, selfs, nows, joined>>

Open ==
  /\ live /\ Between /\ ~own /\ turn < MaxTurns /\ ~(fpc = "wait" /\ ended /= {})
  \* A bound of the model, not the code: the follow-up keeps a turn for itself.
  /\ (fpc /= "send" /\ ~fq) \/ turn + 1 < MaxTurns
  /\ Opened

StartTurn ==
  /\ hpc /= "send"
  /\ Open
  /\ UNCHANGED <<sendVars, live, interrupt, wch, hpc, hkind, hwho, wlive, grace,
                 pending, heard, late, ended, cut, handed, lagged, byRestart, cont, fpc, continued,
                 fturn, earlyWait, fq, superseded, blind, halts, waits, idles, lags, restarts>>

\* The harness starts a turn itself, as claude does when its background task lands: its Init
\* reaches the actor (Unopened) before the turn's first row. The driver holds our messages'
\* echoes until that turn ends (Inbox.busy), so none opens a turn meanwhile.
SelfStart ==
  /\ selfs < MaxSelf /\ live /\ ~working /\ ~own /\ turn \in 1..(MaxTurns - 1)
  /\ ~(fpc = "wait" /\ ended /= {})
  /\ (fpc /= "send" /\ ~fq) \/ turn + 1 < MaxTurns
  /\ own' = TRUE /\ early' = FALSE /\ selfs' = selfs + 1
  /\ UNCHANGED <<sendVars, nowVars, clock, working, live, turn, interrupt, q, halted, wch, hpc, hkind, hwho, wlive,
                 grace, pending, ghosts, halts, waits, idles, lags, restarts>>

\* Its first row (opens_turn) opens it (open_unprompted_turn), and a cut that waited marks it.
SelfOpen ==
  /\ own /\ ~OldSelf
  /\ own' = FALSE /\ early' = FALSE
  /\ working' = TRUE /\ turn' = turn + 1
  /\ q' = Append(q, Rev(TRUE, turn + 1, None)) /\ clock' = clock + 1
  /\ halted' = IF early THEN turn + 1 ELSE halted
  /\ claimed' = IF early THEN claimed \cup {turn + 1} ELSE claimed
  /\ UNCHANGED <<sendVars, nowVars, live, interrupt, wch, hpc, hkind, hwho, wlive, grace, pending, heard, late, ended,
                 cut, handed, lagged, byRestart, cont, fpc, continued, fturn, earlyWait, fq,
                 superseded, blind, selfs, halts, waits, idles, lags, restarts>>

\* It ends with no row that opens it (an interrupt, or an empty turn): there is nothing to tell.
SelfEmpty ==
  /\ own
  /\ own' = FALSE /\ early' = FALSE /\ interrupt' = "none"
  /\ q' = Append(q, Rev(FALSE, turn, None)) /\ clock' = clock + 1
  /\ UNCHANGED <<sendVars, nowVars, working, live, turn, halted, wch, hpc, hkind, hwho, wlive, grace, pending, ghosts,
                 selfs, halts, waits, idles, lags, restarts>>

\* OldSelf: only a message opened a turn, so its TurnDone closed none (closed_turn: None).
SelfEnd ==
  /\ own /\ OldSelf
  /\ own' = FALSE /\ early' = FALSE /\ interrupt' = "none"
  /\ turn' = turn + 1 /\ ended' = ended \cup {turn + 1}
  /\ cut' = IF interrupt = "spawner" THEN cut \cup {turn + 1} ELSE cut
  /\ claimed' = IF interrupt = "spawner" THEN claimed \cup {turn + 1} ELSE claimed
  /\ q' = Append(q, Rev(FALSE, turn + 1, None)) /\ clock' = clock + 1
  /\ UNCHANGED <<sendVars, nowVars, working, live, halted, wch, hpc, hkind, hwho, wlive, grace, pending, heard, late,
                 handed, lagged, byRestart, cont, fpc, continued, fturn, earlyWait, fq,
                 superseded, blind, selfs, halts, waits, idles, lags, restarts>>

\* A turn that completes as a send now arrives closes like any other.
\* TurnDone: handle_event_inner's close_turn, the persist, then announce_revision stamps `at`.
\* The actor answers rev_state only between events, so this is one step to is_idle.
EndTurn ==
  /\ live /\ working /\ ~gap
  /\ working' = FALSE /\ interrupt' = "none"
  /\ q' = Append(q, Rev(FALSE, turn, turn)) /\ clock' = clock + 1
  /\ joined' = IF OldNow /\ interrupt = "now" THEN joined \cup {turn} ELSE joined
  /\ ended' = ended \cup {turn}
  /\ cut' = IF interrupt = "spawner" THEN cut \cup {turn} ELSE cut
  /\ UNCHANGED <<sendVars, own, early, selfs, gap, gapCut, nows, live, turn, halted, wch, hpc, hkind, hwho, wlive, grace, pending,
                 heard, late, claimed, handed, lagged, byRestart, cont, fpc, continued, fturn, earlyWait, fq, superseded, blind, halts, waits,
                 idles, lags, restarts>>

\* The person sends a message now: SessionService::send notes the cut (CutBy::SendNow) and the
\* driver interrupts. The last cause noted before the turn's end is the one it ends with.
SendNow ==
  /\ nows < MaxNows /\ live /\ working /\ ~gap /\ turn < MaxTurns
  /\ nows' = nows + 1 /\ interrupt' = "now"
  /\ UNCHANGED <<sendVars, own, early, selfs, gap, gapCut, joined, clock, working, live, turn, q, halted,
                 wch, hpc, hkind, hwho, wlive, grace, pending, ghosts, halts, waits, idles, lags,
                 restarts>>

\* Its TurnDone closes nothing: the actor still reads as working and names no closed turn.
CutShort ==
  /\ live /\ working /\ ~gap /\ interrupt = "now" /\ ~OldNow
  /\ gap' = TRUE /\ gapCut' = FALSE /\ interrupt' = "none" /\ joined' = joined \cup {turn}
  /\ q' = Append(q, Rev(TRUE, turn, None)) /\ clock' = clock + 1
  /\ UNCHANGED <<sendVars, own, early, selfs, nows, working, live, turn, halted, wch, hpc, hkind, hwho,
                 wlive, grace, pending, ghosts, halts, waits, idles, lags, restarts>>

\* expire_cut_short: the message opened no turn, so the cut one was the end after all.
GapExpires ==
  /\ gap /\ live
  /\ gap' = FALSE /\ gapCut' = FALSE /\ working' = FALSE /\ interrupt' = "none"
  /\ joined' = joined \ {turn} /\ ended' = ended \cup {turn}
  /\ halted' = IF gapCut THEN turn ELSE halted
  /\ claimed' = IF gapCut THEN claimed \cup {turn} ELSE claimed
  /\ cut' = IF gapCut THEN cut \cup {turn} ELSE cut
  /\ q' = Append(q, Rev(FALSE, turn, turn)) /\ clock' = clock + 1
  /\ UNCHANGED <<sendVars, own, early, selfs, nows, live, turn, wch, hpc, hkind, hwho, wlive, grace,
                 pending, heard, late, handed, lagged, byRestart, cont, fpc, continued, fturn, earlyWait,
                 fq, superseded, blind, halts, waits, idles, lags, restarts>>

\* A commit while idle still announces a revision, with working: false.
IdleCommit ==
  /\ live /\ ~working /\ idles < MaxIdle
  /\ idles' = idles + 1
  /\ q' = Append(q, Rev(FALSE, turn, None)) /\ clock' = clock + 1
  /\ UNCHANGED <<sendVars, selfVars, working, live, turn, interrupt, halted, wch, hpc, hkind, hwho, wlive,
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
  /\ UNCHANGED <<sendVars, selfVars, clock, working, live, turn, interrupt, q, halted, wch, wlive, grace,
                 pending, heard, late, ended, cut, handed, lagged, byRestart, cont, fpc, continued, fturn, earlyWait, fq, superseded, blind,
                 waits, idles, lags, restarts>>

\* Old: ChildNotices::halt stamped now_ms() after is_idle returned.
HaltStamp ==
  /\ hpc = "stamp"
  /\ hpc' = "act" /\ halted' = clock + 1 /\ clock' = clock + 1
  /\ UNCHANGED <<sendVars, selfVars, working, live, turn, interrupt, q, wch, hkind, hwho, wlive,
                 grace, pending, ghosts, halts, waits, idles, lags, restarts>>

\* The cut: SessionActors::cut sends Control::Cut, and the actor, between events, reads
\* turn_started_at, runs on_cut (ChildNotices::halt with that turn, only for the spawner),
\* then driver.interrupt() or driver.kill(); one step. Between turns there is no turn to
\* mark and the interrupt is a no-op; in one the harness started and has shown no row of, the
\* mark waits for that row (Unopened.on_cut). The message path settles, then sends: it reads that
\* gap as idle and interrupts nothing.
HaltAct ==
  /\ hpc = "act"
  /\ LET marks == ~Old /\ working /\ hwho = "spawner" /\ (~gap \/ hkind = "kill") IN
     /\ halted' = IF marks THEN turn ELSE halted
     /\ claimed' = IF marks THEN claimed \cup {turn} ELSE claimed
  /\ gapCut' = (hkind /= "kill" /\ (gapCut \/ (gap /\ hwho = "spawner")))
  /\ gap' = (gap /\ hkind /= "kill")
  /\ joined' = IF gap /\ hkind = "kill" THEN joined \ {turn} ELSE joined
  /\ CASE hkind = "interrupt" ->
            /\ interrupt' = IF working \/ own THEN hwho ELSE interrupt
            /\ early' = (early \/ (own /\ hwho = "spawner"))
            /\ hpc' = "none"
            /\ UNCHANGED <<clock, working, live, q, ended, cut, own>>
       [] hkind = "message" ->
            /\ interrupt' = IF working THEN hwho ELSE interrupt
            /\ hpc' = IF working THEN "settle" ELSE "send"
            /\ UNCHANGED <<clock, working, live, q, ended, cut, own, early>>
       [] OTHER ->
            \* The process dies: the Exited event closes any turn, commits (announce_revision,
            \* working: false), then SessionLifecycle Killed follows.
            /\ live' = FALSE /\ working' = FALSE /\ interrupt' = "none" /\ hpc' = "none"
            /\ own' = FALSE /\ early' = FALSE
            /\ q' = q \o <<Rev(FALSE, turn, IF working THEN turn ELSE None), Exit(turn)>>
            /\ clock' = clock + 1
            /\ ended' = IF working THEN ended \cup {turn} ELSE ended
            /\ cut' = IF working /\ hwho = "spawner" THEN cut \cup {turn} ELSE cut
  /\ UNCHANGED <<sendVars, selfs, nows, turn, wch, hkind, hwho, wlive, grace, pending, heard, late,
                 handed, lagged, byRestart, cont, fpc, continued, fturn, earlyWait, fq, superseded, blind, halts, waits, idles, lags, restarts>>

\* message_session polls is_idle until the interrupted turn settles.
HaltSettle ==
  /\ hpc = "settle" /\ ~working
  /\ hpc' = "send"
  /\ UNCHANGED <<sendVars, selfVars, clock, working, live, turn, interrupt, q, halted, wch, hkind, hwho,
                 wlive, grace, pending, ghosts, halts, waits, idles, lags, restarts>>

\* Then sends its message, which opens the next turn.
HaltSend ==
  /\ hpc = "send"
  /\ hpc' = "none"
  /\ IF live /\ Between /\ turn < MaxTurns
     THEN Open
     ELSE UNCHANGED <<working, turn, q, clock, halted, claimed, selfVars>>
  /\ UNCHANGED <<sendVars, live, interrupt, wch, hkind, hwho, wlive, grace,
                 pending, heard, late, ended, cut, handed, lagged, byRestart, cont, fpc, continued,
                 fturn, earlyWait, fq, superseded, blind, halts, waits, idles, lags, restarts>>

\* wait_session: awaiting() registers the wait; returned(idle) on the way out.
WaitStart ==
  /\ ~wlive /\ waits < MaxWaits
  /\ wlive' = TRUE /\ waits' = waits + 1
  /\ UNCHANGED <<sendVars, selfVars, clock, working, live, turn, interrupt, q, halted, wch, hpc, hkind, hwho,
                 grace, pending, ghosts, halts, idles, lags, restarts>>

\* Only a wait that saw the child idle hands its caller the turn's end (Awaiting::returned);
\* it returns the latest reply, so it stands for every turn end before it.
\* observe reads a child whose follow-up is owed (owes_followup) as working. OldFollowup: idle.
WaitReturn ==
  /\ wlive /\ ~working /\ (OldFollowup \/ cont.k = "none")
  /\ wlive' = FALSE /\ grace' = Max(grace, turn)
  /\ handed' = handed \cup ended
  \* It returns the latest turn's reply: early when that is the first turn's. A wait on a dead
  \* child returns it exited.
  /\ earlyWait' = (earlyWait \/ (Followup /\ live /\ turn = First))
  /\ UNCHANGED <<sendVars, selfVars, clock, working, live, turn, interrupt, q, halted, wch, hpc, hkind, hwho,
                  pending, heard, late, ended, cut, claimed, lagged, byRestart, cont, fpc,
                 continued, fturn, superseded, fq, blind, halts, waits, idles, lags, restarts>>

\* OldExpiry: WAIT_GRACE passes and awaited() prunes the entry. The code keeps it.
GraceEnds ==
  /\ OldExpiry /\ grace /= 0 /\ grace' = 0
  /\ UNCHANGED <<sendVars, selfVars, clock, working, live, turn, interrupt, q, halted, wch, hpc, hkind, hwho,
                 wlive, pending, ghosts, halts, waits, idles, lags, restarts>>

\* take_halt(child, closed_turn): the mark names a turn; the end of that turn is cut, and the
\* end of a later one lets an earlier mark go unspent. A revision that closed no turn leaves
\* it. Old: take_halt(child, at) spent the mark on any turn end at or after it.
Cuts(e) == IF Old THEN halted /= None /\ e.at >= halted ELSE e.c /= None /\ halted = e.c
TakeHalt(e) ==
  IF Old
  THEN IF Cuts(e) THEN None ELSE halted
  ELSE IF e.c /= None /\ halted /= None /\ halted <= e.c THEN None ELSE halted

\* ChildNotices::hold_turn_end for a close, `ends` when it would be told: the first close the
\* worker reads after the debt is the first turn's, held until the follow-up settles (or spent
\* once it is sent). A later close is told; once the follow-up is sent it ends the debt, and
\* before that it passes the hold (a told one covers the held end). Order, not time, tells
\* the turns apart. OldFollowup: every end is told.
Hold(ends, t) ==
  CASE OldFollowup \/ cont.k = "none" -> [tell |-> ends, c |-> cont, drop |-> 0]
    [] cont.first = "unseen" ->
         [tell |-> FALSE, drop |-> 0,
          c |-> [cont EXCEPT !.first = "seen", !.held = IF ends /\ ~cont.sent THEN t ELSE 0]]
    [] cont.sent -> [tell |-> ends, c |-> NoCont, drop |-> 0]
    [] OTHER ->
         [tell |-> ends, drop |-> IF ends THEN cont.held ELSE 0,
          c |-> [cont EXCEPT !.first = "passed", !.held = IF ends THEN 0 ELSE @]]

\* spawn_worker's loop: one event through on_event. A turn end it does not cut goes through
\* hold_turn_end to notice_turn_end, which skips it while the spawner awaits the child. A turn
\* end is a working: false revision of a child it saw working that closed a turn (Old: any).
WorkerStep ==
  /\ q /= <<>>
  /\ LET e == Head(q) IN
     /\ q' = Tail(q)
     /\ CASE e.k = "exit" ->
               \* SessionLifecycle Killed: drop_halt (which keeps an unsettled follow-up),
               \* children.remove
               /\ halted' = None /\ wch' = "none" /\ UNCHANGED <<pending, superseded>>
               /\ cont' = IF cont.sent THEN NoCont ELSE cont
          [] e.w ->
               \* followup_opened: a turn opens after the first close, the follow-up sent.
               /\ wch' = "working" /\ UNCHANGED <<halted, pending, superseded>>
               /\ cont' = IF ~OldFollowup /\ cont.sent /\ cont.first = "seen"
                          THEN NoCont ELSE cont
          [] OTHER ->
               LET was == wch = "working"
                   ends == was /\ (Old \/ e.c /= None) /\ ~Cuts(e) /\ e.t > 0
                   h == IF e.c /= None THEN Hold(ends, e.t)
                        ELSE [tell |-> ends, c |-> cont, drop |-> 0] IN
               /\ wch' = IF wch = "none" THEN "none" ELSE "idle"
               /\ halted' = TakeHalt(e)
               /\ cont' = h.c
               /\ superseded' = IF h.drop /= 0 THEN superseded \cup {h.drop} ELSE superseded
               /\ pending' = IF ends /\ h.tell /\ ~Awaited(e.t)
                             THEN pending \cup {e.t} ELSE pending
  /\ UNCHANGED <<sendVars, selfVars, clock, working, live, turn, interrupt, hpc, hkind, hwho, wlive,
                 grace, heard, late, ended, cut, claimed, handed, lagged, byRestart, fpc,
                 continued, fturn, earlyWait, fq, blind, halts, waits, idles, lags, restarts>>

\* await_followup reads the first turn's TurnDone (or the exit) on its own receiver. A first
\* turn that did not complete (a cut, an error) or a lagged receiver sends nothing.
FollowupSees ==
  /\ fpc = "wait"
  /\ \/ /\ ended /= {} /\ turn = First /\ live /\ turn \notin cut
        /\ fpc' = "send" /\ UNCHANGED <<cont, pending>>
     \/ /\ (ended /= {} /\ turn = First) \/ ~live
        \* No send: followup_settled(false) runs at once, telling the first turn's end if held.
        /\ fpc' = "done" /\ cont' = NoCont
        /\ pending' = IF cont.held /= 0 /\ ~Awaited(cont.held)
                      THEN pending \cup {cont.held} ELSE pending
  /\ UNCHANGED <<sendVars, selfVars, clock, working, live, turn, interrupt, q, halted, wch, hpc, hkind, hwho,
                 wlive, grace, heard, late, ended, cut, claimed, handed, lagged,
                 byRestart, continued, fturn, earlyWait, fq, superseded, blind, halts, waits, idles, lags, restarts>>

\* send_followup hands the follow-up to a live harness, or fails on a dead one.
FollowupSend ==
  /\ fpc = "send"
  /\ \/ /\ live /\ fpc' = "settle" /\ fq' = TRUE /\ continued' = {First}
     \/ /\ ~live /\ fpc' = "fail" /\ UNCHANGED <<fq, continued>>
  /\ UNCHANGED <<sendVars, selfVars, clock, working, live, turn, interrupt, q, halted, wch, hpc, hkind, hwho, wlive,
                 grace, pending, heard, late, ended, cut, claimed, handed, lagged, byRestart, cont,
                 fturn, earlyWait, superseded, blind, halts, waits, idles, lags, restarts>>

\* The harness echoes it (or a queued turn opens first): the actor opens the follow-up's turn.
FollowupOpen ==
  /\ fq /\ live /\ Between /\ ~own /\ turn < MaxTurns /\ hpc /= "send"
  /\ Opened
  /\ fq' = FALSE /\ fturn' = turn + 1
  /\ UNCHANGED <<sendVars, live, interrupt, wch, hpc, hkind, hwho, wlive, grace, pending, heard,
                 late, ended, cut, handed, lagged, byRestart, cont, fpc, continued,
                 earlyWait, superseded, blind, halts, waits, idles, lags, restarts>>

\* followup_settled(sent): a sent follow-up's first turn end is spent, or skipped when it comes;
\* an unsent one's held end goes to notice_turn_end.
FollowupSettle ==
  /\ fpc \in {"settle", "fail"}
  /\ LET sent == fpc = "settle"
         owed == cont.k = "owed" /\ ~cont.sent
         held == IF owed THEN cont.held ELSE 0 IN
     /\ cont' = IF ~owed THEN cont
                ELSE IF sent /\ cont.first /= "passed" THEN [cont EXCEPT !.sent = TRUE, !.held = 0]
                ELSE NoCont
     /\ pending' = IF ~sent /\ held /= 0 /\ ~Awaited(held) THEN pending \cup {held} ELSE pending
     /\ superseded' = IF ~sent /\ held /= 0 /\ ~wlive /\ (Awaited(held) \/ sending > held)
                      THEN superseded \cup {held} ELSE superseded
  /\ fpc' = "done"
  /\ UNCHANGED <<sendVars, selfVars, clock, working, live, turn, interrupt, q, halted, wch, hpc, hkind, hwho,
                 wlive, grace, heard, late, ended, cut, claimed, handed, lagged, byRestart,
                 continued, fturn, earlyWait, fq, blind, halts, waits, idles, lags, restarts>>

\* RecvError::Lagged: the oldest events are gone, then resync. resync keeps the entries of
\* live sessions as they were and lets the missed turn ends go; halt marks stay.
Lag ==
  /\ lags < MaxLags /\ q /= <<>>
  /\ \E n \in 1..Len(q) :
       /\ q' = SubSeq(q, n + 1, Len(q))
       /\ lagged' = lagged \cup {q[i].t : i \in 1..n}
  /\ lags' = lags + 1
  /\ wch' = IF live THEN wch ELSE "none"
  \* closes_lost: the first close may be among the lost events.
  /\ cont' = IF cont.k = "owed" /\ cont.first = "unseen" THEN [cont EXCEPT !.first = "seen"] ELSE cont
  /\ blind' = (blind \/ (cont.k = "owed" /\ cont.first = "unseen"))
  /\ UNCHANGED <<sendVars, selfVars, clock, working, live, turn, interrupt, halted, hpc, hkind, hwho, wlive,
                 grace, pending, heard, late, ended, cut, claimed, handed, byRestart, fpc,
                 continued, fturn, earlyWait, fq, superseded, halts, waits, idles, restarts>>

\* The waiter sends the notice once the spawner is idle, often at the end of the very turn
\* whose wait returned the child: NoticeGuard::SessionIdle drops it when a wait or an earlier
\* notice covers its turn. The child's line (Place) sends its notices oldest first, one at a
\* time, which is what lets one newest turn stand for all. The send awaits (the op lock, a Lead's
\* relaunch for its new rules), so a wait may begin or return inside it.
\* OldClaim: NoticeGuard::claim marked the turn told here, before the send.
SendStart(t) ==
  /\ sending = 0 /\ t \in pending /\ \A u \in pending : t <= u
  /\ pending' = pending \ {t}
  /\ IF Awaited(t) THEN UNCHANGED <<sending, known, grace>>
     ELSE /\ sending' = t /\ known' = (t \in handed)
          /\ grace' = IF OldClaim THEN Max(grace, t) ELSE grace
  /\ UNCHANGED <<selfVars, clock, working, live, turn, interrupt, q, halted, wch, hpc, hkind, hwho,
                 wlive, ghosts, kept, fails, halts, waits, idles, lags, restarts>>

\* The harness took it: only now is its turn told (NoticeGuard::told).
SendOk ==
  /\ sending /= 0
  /\ heard' = [heard EXCEPT ![sending] = @ + 1]
  /\ late' = IF known THEN late \cup {sending} ELSE late
  /\ grace' = IF OldExpiry THEN grace ELSE Max(grace, sending)
  /\ sending' = 0 /\ known' = FALSE
  /\ UNCHANGED <<selfVars, clock, working, live, turn, interrupt, q, halted, wch, hpc, hkind, hwho,
                 wlive, pending, ended, cut, claimed, handed, lagged, byRestart, cont, fpc, continued,
                 fturn, earlyWait, fq, superseded, blind, kept, fails, halts, waits, idles, lags,
                 restarts>>

\* It failed (the spawner exited first, or its relaunch did): keep_or_drop asks the guard once
\* more, drops what a wait has or will hand over, and keeps the rest, told, for a Lead's next
\* launch. OldClaim: the guard found the notice's own mark, and dropped it.
SendFail ==
  /\ sending /= 0 /\ fails < MaxFails
  /\ fails' = fails + 1
  /\ IF Awaited(sending) THEN UNCHANGED <<kept, grace, late>>
     ELSE /\ kept' = kept \cup {sending} /\ grace' = Max(grace, sending)
          /\ late' = IF sending \in handed THEN late \cup {sending} ELSE late
  /\ sending' = 0 /\ known' = FALSE
  /\ UNCHANGED <<selfVars, clock, working, live, turn, interrupt, q, halted, wch, hpc, hkind, hwho,
                 wlive, pending, heard, ended, cut, claimed, handed, lagged, byRestart, cont, fpc,
                 continued, fturn, earlyWait, fq, superseded, blind, halts, waits, idles, lags,
                 restarts>>

\* The Lead's next launch reads what it holds (held.rs resend). The rows outlive a restart.
Relaunch ==
  /\ kept /= {} /\ kept' = {}
  /\ heard' = [t \in Turns |-> IF t \in kept THEN heard[t] + 1 ELSE heard[t]]
  /\ UNCHANGED <<selfVars, clock, working, live, turn, interrupt, q, halted, wch, hpc, hkind, hwho,
                 wlive, grace, pending, late, ended, cut, claimed, handed, lagged, byRestart, cont,
                 fpc, continued, fturn, earlyWait, fq, superseded, blind, sending, known, fails,
                 halts, waits, idles, lags, restarts>>

\* ChildNotices::lock's prune: once the worker read the child's end (child_gone, or a lag's
\* keep_children) and its line is empty, with no wait running, its entry goes.
Prune ==
  /\ ~OldExpiry /\ grace /= 0 /\ ~live /\ ~wlive /\ pending = {} /\ sending = 0
  /\ \A i \in DOMAIN q : q[i].k /= "exit"
  /\ grace' = 0
  /\ UNCHANGED <<sendVars, selfVars, clock, working, live, turn, interrupt, q, halted, wch, hpc, hkind, hwho,
                 wlive, pending, ghosts, halts, waits, idles, lags, restarts>>

\* Shutdown stops the worker, then kills every session; ChildNotices is memory. The restart
\* wake (RestartWake.tla) owns the turns it cut, and LeadNotices.tla the held rows.
Restart ==
  /\ restarts < MaxRestarts
  /\ restarts' = restarts + 1
  /\ byRestart' = byRestart \cup {q[i].t : i \in DOMAIN q} \cup pending
                  \cup (IF sending /= 0 THEN {sending} ELSE {})
                  \cup (IF working THEN {turn} ELSE {})
                  \cup (IF wlive THEN ended ELSE {})   \* the wait it killed would have handed them
                  \cup (IF cont.held /= 0 THEN {cont.held} ELSE {})
                  \cup (IF (fpc /= "done" \/ fq) /\ ended /= {} THEN {First} ELSE {})
  /\ ended' = IF working THEN ended \cup {turn} ELSE ended
  /\ working' = FALSE /\ interrupt' = "none" /\ q' = <<>> /\ halted' = None /\ wch' = "none"
  /\ hpc' = "none" /\ wlive' = FALSE /\ grace' = 0 /\ pending' = {}
  /\ sending' = 0 /\ known' = FALSE
  /\ own' = FALSE /\ early' = FALSE /\ gap' = FALSE /\ gapCut' = FALSE /\ UNCHANGED <<selfs, nows, joined>>
  \* A follow-up handed over but not yet opened dies with the harness: it continued nothing.
  /\ cont' = NoCont /\ fpc' = "done" /\ fq' = FALSE
  /\ continued' = IF fq THEN {} ELSE continued
  /\ UNCHANGED <<kept, fails, clock, live, turn, hkind, hwho, heard, late, cut, claimed, handed, lagged,
                 fturn, earlyWait, superseded, blind, halts, waits, idles, lags>>

Quiet == ~own /\ q = <<>> /\ pending = {} /\ sending = 0 /\ kept = {} /\ hpc = "none" /\ ~wlive /\ fpc = "done"

Done == Quiet /\ UNCHANGED vars

Next ==
  \/ SelfStart \/ SelfOpen \/ SelfEmpty \/ SelfEnd
  \/ SendNow \/ CutShort \/ GapExpires
  \/ StartTurn \/ EndTurn \/ IdleCommit
  \/ \E who \in Halters, kind \in Kinds : HaltBegin(who, kind)
  \/ HaltStamp \/ HaltAct \/ HaltSettle \/ HaltSend
  \/ WaitStart \/ WaitReturn \/ GraceEnds \/ Prune
  \/ WorkerStep \/ Lag \/ Restart
  \/ FollowupSees \/ FollowupSend \/ FollowupOpen \/ FollowupSettle
  \/ SendOk \/ SendFail \/ Relaunch
  \/ \E t \in Turns : SendStart(t)
  \/ Done

Spec == Init /\ [][Next]_vars

TypeOK ==
  /\ working \in BOOLEAN /\ live \in BOOLEAN /\ turn \in 0..MaxTurns
  /\ interrupt \in {"none", "spawner", "ancestor", "now"}
  /\ wch \in {"none", "idle", "working"} /\ grace \in 0..MaxTurns
  /\ hpc \in {"none", "stamp", "act", "settle", "send"}
  /\ own \in BOOLEAN /\ early \in BOOLEAN /\ (early => own) /\ ~(own /\ working)
  /\ selfs \in 0..MaxSelf
  /\ gap \in BOOLEAN /\ (gapCut => gap) /\ (gap => working) /\ nows \in 0..MaxNows /\ joined \subseteq Turns
  /\ sending \in 0..MaxTurns /\ known \in BOOLEAN /\ kept \subseteq Turns /\ fails \in 0..MaxFails
  /\ pending \subseteq Turns /\ ended \subseteq Turns /\ cut \subseteq ended
  /\ heard \in [Turns -> Nat]
  /\ cont.k \in {"none", "owed"} /\ cont.sent \in BOOLEAN /\ cont.first \in {"unseen", "seen", "passed"}
  /\ cont.held \in 0..MaxTurns /\ blind \in BOOLEAN
  /\ fpc \in {"wait", "send", "settle", "fail", "done"} /\ continued \subseteq Turns
  /\ fturn \in 0..MaxTurns /\ earlyWait \in BOOLEAN /\ superseded \subseteq Turns /\ fq \in BOOLEAN

\* The spawner reads each turn end of its child at most once.
NoticeOnce == \A t \in Turns : heard[t] <= 1

\* It never reads the end of a turn its own interrupt or kill cut short.
NoCutNotice == \A t \in cut : heard[t] = 0

\* The spawner never reads the end of a turn a send now cut while the next one carries its work on.
NoPartialNotice == \A t \in joined : heard[t] = 0

\* Once everything settles, every turn end the spawner did not set out to cut has reached it
\* exactly once, unless a wait returned it, a lag lost it (resync lets those go), a restart
\* cut it, the follow-up continued it (the follow-up turn's end reports it), or a failed
\* follow-up let a newer turn's report reach the spawner first.
NoStaleHalt ==
  Quiet =>
    \A t \in ended \ (joined \cup claimed \cup handed \cup lagged \cup byRestart \cup continued \cup superseded) :
      heard[t] = 1

\* The spawner never reads the end of a first turn the server's follow-up continued, and no
\* wait returns that turn's reply as the child's latest: its one report is the follow-up's.
\* After a lag gave up the hold, the first turn's end may come early, never be lost.
NoEarlyReport == continued /= {} /\ ~blind => ~earlyWait /\ \A t \in continued : heard[t] = 0

\* A turn end a wait handed the spawner is never sent or kept for it afterwards, however late
\* its queued notice comes due. (A notice whose send began before a later wait returns the same
\* turn is fine: the spawner learns nothing twice from hyprlayer.)
NoWaitedNotice == late = {}

=============================================================================
