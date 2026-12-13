----------------------------- MODULE ChildRelays -----------------------------
(* A session child's asks relayed to its spawner (notices.rs, wake.rs): the worker's *)
(* notice_asks and settle_relays, the waiter's `relaying` and its settle after the   *)
(* send, the spawner relaying the ask to the user as its own question with source    *)
(* `relay:<child>` and the worker's withdraw_dead_relays of it, `answering`,         *)
(* `halting`'s forget, the tab-close `withdraw_relays`,                              *)
(* the child answered in its own tab or exiting, a broadcast lag with its resync,    *)
(* and a server restart. The end of a turn that closes with the ask open (the child *)
(* exits or is killed, or another agent's interrupt cuts it) tells the ask's end     *)
(* too (notice_turn_end's cut_asks and claim_ends). One child, one spawner (a claude session, whose driver      *)
(* knows a question's source), and an ancestor of the spawner that may also halt     *)
(* the child. The child's asks come one at a time.                                   *)
EXTENDS Integers, Sequences, FiniteSets

CONSTANTS
  MaxAsks,      \* asks the child raises
  Halters,      \* who may call halting: "spawner", "ancestor"
  MaxHalts,
  MaxTabCloses, \* the person closing the child's tab (withdraw_session_relays)
  MaxLags,
  MaxRestarts,
  Old,          \* TRUE: the code before the fixes, a broken variant (any caller's halting
                \* forgot the relays; nothing read a relay question raised after its settle)
  OldSettle,    \* TRUE: the code before the double-settle fix, a broken variant (the waiter's
                \* settle took the relay, then marked the settle only once its withdrawal failed)
  OldEnd,       \* TRUE: the code before the one-end fix, a broken variant (the turn end of an
                \* exit or cut that left the ask open sent its notice beside the settle's)
  OldWithdrawn, \* TRUE: the code before finding 12, a broken variant (the log read an
                \* interrupt's withdrawal as an answer: claude's cancel of a question, the deny
                \* outcome after its permission's, opencode's stop)
  OldRefused    \* TRUE: the code before a refused answer marked its ask's end, a broken variant
                \* (the close of the turn that withdrew it told the spawner again)

Asks == 1..MaxAsks
None == 0

VARIABLES
  live,       \* the child's process runs
  ask,        \* the child's open ask, or None
  raised,     \* asks raised so far
  q,          \* the child's broadcast events the worker has not read: "ask", "moved", "exit",
              \* and the two that close a turn with an ask open: "exitAsk" (an exit or a kill)
              \* and "cut" (an interrupt), each the closing revision with its lifecycle
  closing,    \* the asks those closes left open, in the order of their events in q
  ends,       \* ChildNotices.ends: asks whose end a path took on telling (settle_relay, claim_ends)
  heardEnd,   \* turn-end notices for a close that left the ask open, read per ask
  noticed,    \* the worker's Child.noticed
  pend,       \* notices handed to notify_spawner_guarded: [k |-> "ask" | "settled", a |-> ask]
  post,       \* asks whose waiter sent the notice and has yet to run `relayed`
  claims,     \* asks whose relay the waiter's settle took (settle_relay) and has yet to tell
  relayed,    \* ChildNotices.relayed (one spawner, so a set of asks)
  settled,    \* ChildNotices.settled
  sq,         \* the spawner's open question with source relay:<child>: the ask it relays, or None
  sqNew,      \* that question was raised and the worker has not read the event yet
  watch,      \* ChildNotices.watched holds the child: its next event checks sq again
  ans,        \* the ask the spawner's `answering` is answering, or None
  ansTook,    \* that call's take_relay found the relay
  knows,      \* asks whose notice the spawner read
  toUser,     \* asks the spawner relayed to the user
  ended,      \* asks that ended
  heardAsk,   \* ask notices the spawner read, per ask
  told,       \* times the spawner learned an ask ended without its answer, per ask
  early,      \* questions withdrawn as ended while their ask was still open
  dont,       \* asks the spawner knows not to relay: a tab-close withdrawal said so, or it
              \* halted the child itself
  withdrawing, \* the ask an interrupt withdrew whose turn has yet to close, or None
  asAnswer,   \* that withdrawal reads as an answer in the log (OldWithdrawn)
  halts, tabCloses, lags, restarts

vars == <<withdrawing, asAnswer, closing, ends, heardEnd, live, ask, raised, q, noticed, pend, post, claims, relayed, settled, sq, sqNew, watch, ans, ansTook, knows,
          toUser, ended, heardAsk, told, early, dont, halts, tabCloses, lags, restarts>>

Init ==
  /\ live = TRUE /\ ask = None /\ raised = 0 /\ q = <<>> /\ noticed = {} /\ pend = {}
  /\ post = {} /\ claims = {} /\ relayed = {} /\ settled = {} /\ sq = None /\ sqNew = FALSE /\ watch = FALSE /\ ans = None
  /\ ansTook = FALSE /\ knows = {} /\ toUser = {} /\ ended = {}
  /\ heardAsk = [a \in Asks |-> 0] /\ told = [a \in Asks |-> 0] /\ early = {} /\ dont = {}
  /\ halts = 0 /\ tabCloses = 0 /\ lags = 0 /\ restarts = 0
  /\ closing = <<>> /\ ends = {} /\ heardEnd = [a \in Asks |-> 0]
  /\ withdrawing = None /\ asAnswer = FALSE

\* The spawner takes a notice only when idle (Waiter::caller_ready): not mid-question,
\* not mid-answer.
SpawnerIdle == sq = None /\ ans = None

\* settled(): the ask is no longer open, or the child is gone (is_live false). A withdrawal
\* (ask_end's Withdrawn) waits for its turn's close; one whose row reads as an answer does not.
IsSettled(a) == ~live \/ (ask /= a /\ (a /= withdrawing \/ asAnswer))

\* settle_relays(child) then tell_settled for each relayed ask that settled: take_relay, then
\* withdraw_relayed_questions answers every open question with source relay:<child>; if it
\* answered none, the settle is marked and an AskSettled notice queued.
\* settle_relay takes the relay and marks `ends` in one step; an ask whose end another path
\* took on (OldEnd: no such mark) loses its relay and tells nothing.
\* Takes and returns [relayed, settled, sq, pend, told, early, ends] as a record.
Settle(s) ==
  LET done == {a \in s.relayed : IsSettled(a)} IN
  IF done = {} THEN s
  ELSE LET a == CHOOSE x \in done : TRUE
           t == [s EXCEPT !.relayed = s.relayed \ {a}, !.ends = s.ends \cup {a}] IN
    IF ~OldEnd /\ a \in s.ends THEN [s EXCEPT !.relayed = s.relayed \ {a}]
    ELSE IF s.sq /= None
    THEN [t EXCEPT !.sq = None, !.told = [s.told EXCEPT ![a] = @ + 1],
                   !.early = IF s.sq = ask /\ live THEN s.early \cup {s.sq} ELSE s.early]
    ELSE [t EXCEPT !.settled = s.settled \cup {a},
                   !.pend = s.pend \cup {[k |-> "settled", a |-> a]}]

\* With asks one at a time at most two relays are open; settling twice drains them.
SettleAll(s) == Settle(Settle(s))

State == [relayed |-> relayed, settled |-> settled, sq |-> sq, pend |-> pend, told |-> told,
          early |-> early, ends |-> ends]

\* withdraw_dead_relays(spawner): a relay:<child> question open while the child has no live
\* relay is withdrawn (withdraw_relayed_questions, then read_settles) once asks_over finds the
\* child no longer asking; while it asks, the child is watched instead. `w` is the watch the
\* check starts from: on_child_event took it (unwatch), the other callers left it.
Dead(s, w) ==
  IF s.sq /= None /\ s.relayed = {}
  THEN IF live /\ ask /= None
       THEN [s EXCEPT !.watch = TRUE]
       ELSE [s EXCEPT !.sq = None, !.settled = {}, !.watch = w,
                      !.told = IF s.sq \in ended THEN [s.told EXCEPT ![s.sq] = @ + 1] ELSE s.told,
                      !.early = IF s.sq = ask /\ live THEN s.early \cup {s.sq} ELSE s.early]
  ELSE [s EXCEPT !.watch = w]

WithWatch(s) == [relayed |-> s.relayed, settled |-> s.settled, sq |-> s.sq, pend |-> s.pend,
                 told |-> s.told, early |-> s.early, ends |-> s.ends, watch |-> watch]

\* "done" and "exitDone" close a turn whose withdrawn ask read as answered: cut_asks finds no
\* ask, so its end is a plain turn end, "finished its turn".
CloseEvents == {"exitAsk", "cut", "done", "exitDone"}
AskCloses == {"exitAsk", "cut"}

\* The child asks (PermissionAsk / QuestionAsk; lifecycle_for gives AwaitingPermission or
\* AwaitingQuestion).
Raise ==
  /\ live /\ ask = None /\ withdrawing = None /\ raised < MaxAsks
  /\ raised' = raised + 1 /\ ask' = raised + 1 /\ q' = Append(q, "ask")
  /\ UNCHANGED <<withdrawing, asAnswer, closing, ends, heardEnd, claims, live, noticed, pend, post, relayed, settled, sq, sqNew, watch, ans, ansTook, knows, toUser,
                 ended, heardAsk, told, early, dont, halts, tabCloses, lags, restarts>>

\* The person answers it in the child's own tab; the resumed turn's events follow.
OwnTab ==
  /\ live /\ ask /= None
  /\ ask' = None /\ ended' = ended \cup {ask} /\ q' = Append(q, "moved")
  /\ UNCHANGED <<withdrawing, asAnswer, closing, ends, heardEnd, claims, live, raised, noticed, pend, post, relayed, settled, sq, sqNew, watch, ans, ansTook, knows,
                 toUser, heardAsk, told, early, dont, halts, tabCloses, lags, restarts>>

\* The child exits (the person stops it, or it crashes) with whatever it asked. An ask left
\* open, or withdrawn by an interrupt whose turn has yet to close, is closed by the Exited
\* entry that closes the turn.
ExitChild ==
  /\ live
  /\ live' = FALSE /\ ask' = None /\ withdrawing' = None /\ asAnswer' = FALSE
  /\ CASE ask /= None ->
            q' = Append(q, "exitAsk") /\ closing' = Append(closing, ask)
       [] withdrawing /= None ->
            /\ q' = Append(q, IF asAnswer THEN "exitDone" ELSE "exitAsk")
            /\ closing' = Append(closing, withdrawing)
       [] OTHER -> q' = Append(q, "exit") /\ UNCHANGED closing
  /\ ended' = IF ask /= None THEN ended \cup {ask} ELSE ended
  /\ UNCHANGED <<ends, heardEnd, claims, raised, noticed, pend, post, relayed, settled, sq, sqNew, watch, ans, ansTook, knows, toUser,
                 heardAsk, told, early, dont, halts, tabCloses, lags, restarts>>

\* AgentControlService::halting then the kill or interrupt, which ends the ask. Only the
\* child's spawner forgets its relays (Old: any caller), and only its cut marks the turn
\* (ChildNotices::halt), so the closing revision of another caller's cut carries the ask it
\* left open to the turn end. An interrupt's withdrawal (PermissionResolved or QuestionAnswered
\* withdrawn) is a row of its own, a child event, and CloseCut closes its turn later; it settles
\* nothing until that close (ask_end's Withdrawn, which a deny outcome after it keeps).
\* OldWithdrawn: the log may read the withdrawal as an answer (a claude question's cancel, or
\* a permission's, whose deny outcome claude writes before its result; opencode's stop).
\* A spawner blocked on its own question or answer makes no tool call.
Halt(who) ==
  /\ live /\ halts < MaxHalts /\ withdrawing = None
  /\ who = "spawner" => SpawnerIdle
  /\ halts' = halts + 1
  /\ dont' = IF who = "spawner" THEN dont \cup ((knows \cup {ask}) \ {None}) ELSE dont
  /\ LET carried == ask /= None /\ who /= "spawner" IN
     \/ /\ live' = FALSE                                        \* kill_session
        /\ q' = Append(q, IF carried THEN "exitAsk" ELSE "exit")
        /\ closing' = IF carried THEN Append(closing, ask) ELSE closing
        /\ UNCHANGED <<withdrawing, asAnswer>>
     \/ /\ live' = TRUE                                         \* interrupt_session
        /\ q' = Append(q, "moved")
        /\ withdrawing' = IF carried THEN ask ELSE None
        /\ asAnswer' \in IF carried /\ OldWithdrawn THEN BOOLEAN ELSE {FALSE}
        /\ UNCHANGED closing
  /\ ask' = None /\ ended' = IF ask /= None THEN ended \cup {ask} ELSE ended
  /\ IF Old \/ who = "spawner"
     THEN relayed' = {} /\ settled' = {}
     ELSE UNCHANGED <<relayed, settled>>
  /\ UNCHANGED <<ends, heardEnd, claims, raised, noticed, pend, post, sq, sqNew, watch, ans, ansTook, knows, toUser, heardAsk, told,
                 early, tabCloses, lags, restarts>>

\* The interrupted turn closes (TurnDone) with the ask withdrawn: cut_asks finds it, unless its
\* withdrawal read as an answer.
CloseCut ==
  /\ live /\ withdrawing /= None
  /\ q' = Append(q, IF asAnswer THEN "done" ELSE "cut")
  /\ closing' = Append(closing, withdrawing)
  /\ withdrawing' = None /\ asAnswer' = FALSE
  /\ UNCHANGED <<ends, heardEnd, claims, live, ask, raised, noticed, pend, post, relayed, settled, sq, sqNew,
                 watch, ans, ansTook, knows, toUser, ended, heardAsk, told, early, dont, halts, tabCloses,
                 lags, restarts>>

\* spawn_worker: settle_relays(child) for any child event (relay_child), then on_event.
\* "ask" runs notice_asks: an open ask not yet in Child.noticed gets a notice. "exit" is a
\* lifecycle end: children.remove. on_child_event then checks a watched child's spawner again.
\* A close that left an ask open ("exitAsk", "cut") reaches notice_turn_end after the settle:
\* cut_asks finds the ask, and claim_ends lets the turn end tell it only when no settle took
\* on its end (OldEnd: the turn end always sent its notice). The claim marks the settle unread,
\* and its notice carries NoticeGuard::AskSettled, as a settle's does. A close that found no
\* ask ("done", "exitDone") sends the turn's reply under its SessionIdle guard, which only a
\* wait drops (this model has none).
WorkerStep ==
  /\ q /= <<>>
  /\ LET e == Head(q)
         s0 == WithWatch(SettleAll(State))
         s == IF watch THEN Dead(s0, FALSE) ELSE s0
         fresh == live /\ ask /= None /\ ask \notin noticed /\ e = "ask"
         closes == e \in CloseEvents
         a == IF closes THEN Head(closing) ELSE None
         tells == e \in AskCloses /\ (OldEnd \/ a \notin s.ends)
         replies == closes /\ e \notin AskCloses
         askPend == (IF fresh THEN s.pend \cup {[k |-> "ask", a |-> ask]} ELSE s.pend)
                    \cup (IF replies THEN {[k |-> "reply", a |-> a]} ELSE {})
     IN /\ q' = Tail(q)
        /\ relayed' = s.relayed /\ sq' = s.sq /\ told' = s.told
        /\ early' = s.early /\ watch' = s.watch
        /\ closing' = IF closes THEN Tail(closing) ELSE closing
        /\ ends' = IF tells THEN s.ends \cup {a} ELSE s.ends
        /\ settled' = IF tells /\ ~OldEnd THEN s.settled \cup {a} ELSE s.settled
        /\ pend' = IF tells THEN askPend \cup {[k |-> "end", a |-> a]} ELSE askPend
        /\ noticed' = CASE e \in {"exit", "exitAsk", "exitDone"} -> {}
                        [] fresh -> noticed \cup {ask}
                        [] OTHER -> noticed
  /\ UNCHANGED <<withdrawing, asAnswer, heardEnd, claims, dont, live, ask, raised, post, sqNew, ans, ansTook, knows, toUser, ended, heardAsk, halts,
                 tabCloses, lags, restarts>>

\* RecvError::Lagged drops the oldest events; resync settles every relayed child, then runs
\* notice_asks and withdraw_dead_relays for each live session (the spawner among them).
\* The turn ends it drops are let go, with the asks their closes carried.
Lag ==
  /\ lags < MaxLags /\ q /= <<>>
  /\ \E n \in 1..Len(q) :
       /\ q' = SubSeq(q, n + 1, Len(q))
       /\ LET k == Cardinality({i \in 1..n : q[i] \in CloseEvents}) IN
          closing' = SubSeq(closing, k + 1, Len(closing))
  /\ lags' = lags + 1
  /\ LET s0 == WithWatch(SettleAll(State))
         s == IF Old THEN s0 ELSE Dead(s0, watch)
         fresh == live /\ ask /= None /\ ask \notin noticed
     IN /\ relayed' = s.relayed /\ settled' = s.settled /\ sq' = s.sq /\ told' = s.told
        /\ early' = s.early /\ watch' = s.watch
        /\ pend' = IF fresh THEN s.pend \cup {[k |-> "ask", a |-> ask]} ELSE s.pend
        /\ noticed' = IF ~live THEN {} ELSE IF fresh THEN noticed \cup {ask} ELSE noticed
        /\ ends' = s.ends
  /\ UNCHANGED <<withdrawing, asAnswer, heardEnd, claims, dont, live, ask, raised, post, sqNew, ans, ansTook, knows, toUser, ended, heardAsk, halts,
                 tabCloses, restarts>>

\* Waiter::deliver for an ask notice: dropped if NoticeGuard::SessionPrompt is stale;
\* otherwise `relaying` records the relay, then the send.
DeliverAsk(a) ==
  /\ [k |-> "ask", a |-> a] \in pend /\ SpawnerIdle
  /\ pend' = pend \ {[k |-> "ask", a |-> a]}
  /\ IF live /\ ask = a
     THEN /\ relayed' = relayed \cup {a} /\ knows' = knows \cup {a}
          /\ heardAsk' = [heardAsk EXCEPT ![a] = @ + 1] /\ post' = post \cup {a}
     ELSE UNCHANGED <<relayed, knows, heardAsk, post>>
  /\ UNCHANGED <<withdrawing, asAnswer, closing, ends, heardEnd, claims, live, ask, raised, q, noticed, settled, sq, sqNew, watch, ans, ansTook, toUser, ended, told,
                 early, dont, halts, tabCloses, lags, restarts>>

\* Waiter::relayed after the send: settle_relays, so an answer that raced the send is seen.
\* Unlike the worker's settle, which runs in the worker's own loop, this one runs beside the
\* worker: taking each settled relay (settle_relay, which marks the settle with it) is one
\* step, and telling it (tell_settled's withdrawal or notice) another. OldSettle: the take
\* did not mark, and the tell marked only when it sent the notice.
PostSend(a) ==
  /\ a \in post
  /\ LET done == {x \in relayed : IsSettled(x)}
         taken == IF OldEnd THEN done ELSE done \ ends IN
     /\ post' = post \ {a}
     /\ relayed' = relayed \ done
     /\ claims' = claims \cup taken
     /\ settled' = IF OldSettle THEN settled ELSE settled \cup taken
     /\ ends' = ends \cup done
  /\ UNCHANGED <<withdrawing, asAnswer, closing, heardEnd, dont, live, ask, raised, q, noticed, pend, sq, sqNew, watch, ans, ansTook, knows,
                 toUser, ended, heardAsk, told, early, halts, tabCloses, lags, restarts>>

\* tell_settled for a taken relay. Its settle already spent (a dead relay's withdrawal, the
\* spawner's halt, a tab close), it tells nothing. Otherwise withdraw_relayed_questions answers
\* the spawner's open relay:<child> question, once asks_over finds the child no longer asking,
\* and reads the settle (read_settle). With none open, or the child asking again, the
\* AskSettled notice is queued, and a question left open has the child watched, as in Dead.
\* OldSettle: no mark to check and no asks_over, so it always tells, withdrawing whatever
\* relay question is open, and marks the settle only as it queues the notice.
Tell(a) ==
  /\ a \in claims
  /\ claims' = claims \ {a}
  /\ CASE ~OldSettle /\ a \notin settled ->
            UNCHANGED <<sq, told, early, settled, pend, watch>>
       [] sq /= None /\ (OldSettle \/ ~live \/ ask = None) ->
            /\ sq' = None /\ told' = [told EXCEPT ![a] = @ + 1]
            /\ early' = IF sq = ask /\ live THEN early \cup {sq} ELSE early
            /\ settled' = settled \ {a}
            /\ UNCHANGED <<pend, watch>>
       [] OTHER ->
            /\ settled' = settled \cup {a}
            /\ pend' = pend \cup {[k |-> "settled", a |-> a]}
            /\ watch' = (watch \/ sq /= None)
            /\ UNCHANGED <<sq, told, early>>
  /\ UNCHANGED <<withdrawing, asAnswer, closing, ends, heardEnd, dont, live, ask, raised, q, noticed, post, relayed, sqNew, ans, ansTook,
                 knows, toUser, ended, heardAsk, halts, tabCloses, lags, restarts>>

\* The turn end's notice for a close that left the ask open: NoticeGuard::AskSettled holds
\* while the settle claim_ends marked is unread, and the send reads it (OldEnd: the turn
\* end's SessionIdle guard, which only a wait drops; this model has none).
DeliverEnd(a) ==
  /\ [k |-> "end", a |-> a] \in pend /\ SpawnerIdle
  /\ pend' = pend \ {[k |-> "end", a |-> a]}
  /\ IF OldEnd \/ a \in settled
     THEN heardEnd' = [heardEnd EXCEPT ![a] = @ + 1] /\ settled' = settled \ {a}
     ELSE UNCHANGED <<heardEnd, settled>>
  /\ UNCHANGED <<withdrawing, asAnswer, closing, ends, claims, live, ask, raised, q, noticed, post, relayed, sq, sqNew, watch, ans,
                 ansTook, knows, toUser, ended, heardAsk, told, early, dont, halts, tabCloses, lags, restarts>>

\* A plain turn end: "finished its turn", for a turn whose ask the spawner learned ended.
DeliverReply(a) ==
  /\ [k |-> "reply", a |-> a] \in pend /\ SpawnerIdle
  /\ pend' = pend \ {[k |-> "reply", a |-> a]}
  /\ heardEnd' = [heardEnd EXCEPT ![a] = @ + 1]
  /\ UNCHANGED <<withdrawing, asAnswer, closing, ends, claims, live, ask, raised, q, noticed, post, relayed,
                 settled, sq, sqNew, watch, ans, ansTook, knows, toUser, ended, heardAsk, told, early, dont,
                 halts, tabCloses, lags, restarts>>

\* An AskSettled notice: NoticeGuard::AskSettled holds while the settle is unread; the send
\* marks it read.
DeliverSettled(a) ==
  /\ [k |-> "settled", a |-> a] \in pend /\ SpawnerIdle
  /\ pend' = pend \ {[k |-> "settled", a |-> a]}
  /\ IF a \in settled
     THEN told' = [told EXCEPT ![a] = @ + 1] /\ settled' = settled \ {a}
     ELSE UNCHANGED <<told, settled>>
  /\ UNCHANGED <<withdrawing, asAnswer, closing, ends, heardEnd, claims, live, ask, raised, q, noticed, post, relayed, sq, sqNew, watch, ans, ansTook, knows, toUser,
                 ended, heardAsk, early, dont, halts, tabCloses, lags, restarts>>

\* The spawner, having read the ask's notice, asks the user with source relay:<child>; its
\* turn then waits on the answer. It heeds what hyprlayer told it: no relay of an ask it
\* learned ended, of a child it halted, or one a tab-close withdrawal said not to relay
\* again. After a restart nothing tells it, so it may relay from its history.
RelayToUser(a) ==
  /\ SpawnerIdle /\ a \in knows /\ a \notin toUser /\ told[a] = 0 /\ heardEnd[a] = 0 /\ a \notin dont
  /\ sq' = a /\ sqNew' = ~Old /\ toUser' = toUser \cup {a}
  /\ UNCHANGED <<withdrawing, asAnswer, closing, ends, heardEnd, claims, live, ask, raised, q, noticed, pend, post, relayed, settled, watch, ans, ansTook, knows, ended,
                 heardAsk, told, early, dont, halts, tabCloses, lags, restarts>>

\* The worker reads the spawner's own SessionLifecycle AwaitingQuestion (on_event):
\* withdraw_dead_relays. Settling first (on_child_event for the spawner) changes nothing here:
\* the spawner is nobody's relayed child.
CheckRelayQuestion ==
  /\ sqNew
  /\ sqNew' = FALSE
  /\ LET s == Dead(WithWatch(State), watch)
     IN /\ sq' = s.sq /\ settled' = s.settled /\ told' = s.told /\ early' = s.early
        /\ watch' = s.watch
  /\ UNCHANGED <<withdrawing, asAnswer, closing, ends, heardEnd, claims, dont, live, ask, raised, q, noticed, pend, post, relayed, ans, ansTook, knows,
                 toUser, ended, heardAsk, halts, tabCloses, lags, restarts>>

\* The user answers the spawner's question, and the spawner starts `answering`: take_relay.
UserAnswers ==
  /\ sq /= None
  /\ sq' = None
  /\ ans' = sq /\ ansTook' = (sq \in relayed)
  /\ relayed' = relayed \ {sq}
  /\ UNCHANGED <<withdrawing, asAnswer, closing, ends, heardEnd, claims, live, ask, raised, q, noticed, pend, post, settled, sqNew, watch, knows, toUser, ended,
                 heardAsk, told, early, dont, halts, tabCloses, lags, restarts>>

\* The answer lands, or fails: the relay goes back and settle_relays runs; PromptAnswered
\* also tells the spawner the ask was answered (read_settles), and end_told takes its relay and
\* marks its end, so the close of a turn that withdrew it tells nothing more (OldRefused: no
\* mark, the relay back).
AnswerLands ==
  /\ ans /= None
  /\ ans' = None /\ ansTook' = FALSE
  /\ IF live /\ ask = ans
     THEN /\ ask' = None /\ ended' = ended \cup {ans} /\ q' = Append(q, "moved")
          /\ UNCHANGED <<relayed, settled, sq, pend, told, early, ends>>
     ELSE LET back == IF ansTook THEN relayed \cup {ans} ELSE relayed
              s == SettleAll([State EXCEPT !.relayed = back])
              answered == live   \* PromptAnswered; a gone child's error is another one
          IN /\ relayed' = IF answered /\ ~OldRefused THEN s.relayed \ {ans} ELSE s.relayed
             /\ sq' = s.sq /\ pend' = s.pend /\ early' = s.early
             /\ ends' = IF answered /\ ~OldRefused THEN s.ends \cup {ans} ELSE s.ends
             /\ settled' = IF answered THEN {} ELSE s.settled
             /\ told' = IF answered /\ s.told[ans] = told[ans]
                        THEN [s.told EXCEPT ![ans] = @ + 1] ELSE s.told
             /\ UNCHANGED <<ask, ended, q>>
  /\ UNCHANGED <<withdrawing, asAnswer, closing, heardEnd, claims, dont, live, raised, noticed, post, sqNew, watch, knows, toUser, heardAsk,
                 halts, tabCloses,
                 lags, restarts>>

\* The person closes the child's tab: withdraw_relays answers the spawner's relay:<child>
\* questions ("the tab was closed") and, if it answered one, forgets the child's relays.
TabClose ==
  /\ tabCloses < MaxTabCloses
  /\ tabCloses' = tabCloses + 1
  /\ IF sq /= None
     THEN sq' = None /\ relayed' = {} /\ settled' = {}
          /\ dont' = dont \cup knows \cup (IF ask /= None THEN {ask} ELSE {})
     ELSE UNCHANGED <<sq, relayed, settled, dont>>
  /\ UNCHANGED <<withdrawing, asAnswer, closing, ends, heardEnd, claims, live, ask, raised, q, noticed, pend, post, sqNew, watch, ans, ansTook, knows, toUser, ended,
                 heardAsk, told, early, halts, lags, restarts>>

\* Shutdown kills every session: the child's ask and the spawner's question die with their
\* processes, and ChildNotices is memory. LeadNotices.tla covers a Lead's held rows.
Restart ==
  /\ restarts < MaxRestarts
  /\ restarts' = restarts + 1
  /\ ended' = IF ask /= None THEN ended \cup {ask} ELSE ended
  /\ ask' = None /\ q' = <<>> /\ noticed' = {} /\ pend' = {} /\ post' = {} /\ claims' = {}
  /\ relayed' = {} /\ settled' = {} /\ sq' = None /\ sqNew' = FALSE /\ watch' = FALSE
  /\ ans' = None /\ ansTook' = FALSE /\ closing' = <<>> /\ ends' = {}
  /\ withdrawing' = None /\ asAnswer' = FALSE
  /\ UNCHANGED <<heardEnd, live, raised, knows, toUser, heardAsk, told, early, dont, halts, tabCloses, lags>>

\* A cut turn still closing is not settled: its close tells the withdrawn ask's end.
Quiet == q = <<>> /\ post = {} /\ claims = {} /\ ans = None /\ ~sqNew /\ withdrawing = None

Done == Quiet /\ UNCHANGED vars

Next ==
  \/ Raise \/ OwnTab \/ ExitChild \/ \E who \in Halters : Halt(who) \/ CloseCut
  \/ WorkerStep \/ Lag
  \/ \E a \in Asks : DeliverAsk(a) \/ PostSend(a) \/ Tell(a) \/ DeliverSettled(a) \/ DeliverEnd(a)
                    \/ DeliverReply(a)
                    \/ RelayToUser(a)
  \/ CheckRelayQuestion \/ UserAnswers \/ AnswerLands \/ TabClose \/ Restart
  \/ Done

Spec == Init /\ [][Next]_vars

TypeOK ==
  /\ live \in BOOLEAN /\ ask \in Asks \cup {None} /\ raised \in 0..MaxAsks
  /\ relayed \subseteq Asks /\ settled \subseteq Asks /\ sq \in Asks \cup {None}
  /\ heardAsk \in [Asks -> Nat] /\ told \in [Asks -> Nat] /\ heardEnd \in [Asks -> Nat]
  /\ ends \subseteq Asks /\ closing \in Seq(Asks)
  /\ withdrawing \in Asks \cup {None} /\ asAnswer \in BOOLEAN

\* Once everything settles, a question the spawner relayed to the user is open only while the
\* child still asks. Its source names the child, not the ask (relays()), so this is the
\* finest the code can promise.
RelayClosesWithAsk == Quiet => (sq /= None => live /\ ask /= None)

\* A relay question is never withdrawn as answered or gone while its ask is still open.
NoEarlyWithdraw == early = {}

\* The spawner reads each ask's notice at most once.
AskNoticeOnce == \A a \in Asks : heardAsk[a] <= 1

\* And learns at most once that an ask it was relayed ended without its answer.
NoticeOnce == \A a \in Asks : told[a] <= 1

\* An ask a close left open (the child exited or was killed, or another agent's interrupt cut
\* it) costs the spawner one notice: the turn end and the settle never both tell it.
EndNoticeOnce == \A a \in Asks : told[a] + heardEnd[a] <= 1

=============================================================================
