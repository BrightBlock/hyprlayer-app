----------------------------- MODULE ChildRelays -----------------------------
(* A session child's asks relayed to its spawner (notices.rs, wake.rs): the worker's *)
(* notice_asks and settle_relays, the waiter's `relaying` and its settle after the   *)
(* send, the spawner relaying the ask to the user as its own question with source    *)
(* `relay:<child>` and the worker's withdraw_dead_relays of it, `answering`,         *)
(* `halting`'s forget, the tab-close `withdraw_relays`,                              *)
(* the child answered in its own tab or exiting, a broadcast lag with its resync,    *)
(* and a server restart. One child, one spawner (a claude session, whose driver      *)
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
  OldSettle     \* TRUE: the code before the double-settle fix, a broken variant (the waiter's
                \* settle took the relay, then marked the settle only once its withdrawal failed)

Asks == 1..MaxAsks
None == 0

VARIABLES
  live,       \* the child's process runs
  ask,        \* the child's open ask, or None
  raised,     \* asks raised so far
  q,          \* the child's broadcast events the worker has not read: "ask", "moved", "exit"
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
  halts, tabCloses, lags, restarts

vars == <<live, ask, raised, q, noticed, pend, post, claims, relayed, settled, sq, sqNew, watch, ans, ansTook, knows,
          toUser, ended, heardAsk, told, early, dont, halts, tabCloses, lags, restarts>>

Init ==
  /\ live = TRUE /\ ask = None /\ raised = 0 /\ q = <<>> /\ noticed = {} /\ pend = {}
  /\ post = {} /\ claims = {} /\ relayed = {} /\ settled = {} /\ sq = None /\ sqNew = FALSE /\ watch = FALSE /\ ans = None
  /\ ansTook = FALSE /\ knows = {} /\ toUser = {} /\ ended = {}
  /\ heardAsk = [a \in Asks |-> 0] /\ told = [a \in Asks |-> 0] /\ early = {} /\ dont = {}
  /\ halts = 0 /\ tabCloses = 0 /\ lags = 0 /\ restarts = 0

\* The spawner takes a notice only when idle (Waiter::caller_ready): not mid-question,
\* not mid-answer.
SpawnerIdle == sq = None /\ ans = None

\* settled(): the ask is no longer open, or the child is gone (is_live false).
IsSettled(a) == ~live \/ ask /= a

\* settle_relays(child) then tell_settled for each relayed ask that settled: take_relay, then
\* withdraw_relayed_questions answers every open question with source relay:<child>; if it
\* answered none, the settle is marked and an AskSettled notice queued.
\* Returns [relayed, settled, sq, pend, told, early] as a record.
Settle(rel, set, sq0, pd, tl, er) ==
  LET done == {a \in rel : IsSettled(a)} IN
  IF done = {} THEN [relayed |-> rel, settled |-> set, sq |-> sq0, pend |-> pd, told |-> tl,
                     early |-> er]
  ELSE LET a == CHOOSE x \in done : TRUE IN
    IF sq0 /= None
    THEN [relayed |-> rel \ {a}, settled |-> set, sq |-> None, pend |-> pd,
          told |-> [tl EXCEPT ![a] = @ + 1],
          early |-> IF sq0 = ask /\ live THEN er \cup {sq0} ELSE er]
    ELSE [relayed |-> rel \ {a}, settled |-> set \cup {a}, sq |-> sq0,
          pend |-> pd \cup {[k |-> "settled", a |-> a]}, told |-> tl, early |-> er]

\* With asks one at a time at most two relays are open; settling twice drains them.
SettleAll(rel, set, sq0, pd, tl, er) ==
  LET s1 == Settle(rel, set, sq0, pd, tl, er) IN
  Settle(s1.relayed, s1.settled, s1.sq, s1.pend, s1.told, s1.early)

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
                 told |-> s.told, early |-> s.early, watch |-> watch]

ApplySettle(s) ==
  /\ relayed' = s.relayed /\ settled' = s.settled /\ sq' = s.sq /\ pend' = s.pend
  /\ told' = s.told /\ early' = s.early

\* The child asks (PermissionAsk / QuestionAsk; lifecycle_for gives AwaitingPermission or
\* AwaitingQuestion).
Raise ==
  /\ live /\ ask = None /\ raised < MaxAsks
  /\ raised' = raised + 1 /\ ask' = raised + 1 /\ q' = Append(q, "ask")
  /\ UNCHANGED <<claims, live, noticed, pend, post, relayed, settled, sq, sqNew, watch, ans, ansTook, knows, toUser,
                 ended, heardAsk, told, early, dont, halts, tabCloses, lags, restarts>>

\* The person answers it in the child's own tab; the resumed turn's events follow.
OwnTab ==
  /\ live /\ ask /= None
  /\ ask' = None /\ ended' = ended \cup {ask} /\ q' = Append(q, "moved")
  /\ UNCHANGED <<claims, live, raised, noticed, pend, post, relayed, settled, sq, sqNew, watch, ans, ansTook, knows,
                 toUser, heardAsk, told, early, dont, halts, tabCloses, lags, restarts>>

\* The child exits (the person stops it, or it crashes) with whatever it asked.
ExitChild ==
  /\ live
  /\ live' = FALSE /\ ask' = None /\ q' = Append(q, "exit")
  /\ ended' = IF ask /= None THEN ended \cup {ask} ELSE ended
  /\ UNCHANGED <<claims, raised, noticed, pend, post, relayed, settled, sq, sqNew, watch, ans, ansTook, knows, toUser,
                 heardAsk, told, early, dont, halts, tabCloses, lags, restarts>>

\* AgentControlService::halting then the kill or interrupt, which ends the ask. Only the
\* child's spawner forgets its relays (Old: any caller).
\* A spawner blocked on its own question or answer makes no tool call.
Halt(who) ==
  /\ live /\ halts < MaxHalts
  /\ who = "spawner" => SpawnerIdle
  /\ halts' = halts + 1
  /\ dont' = IF who = "spawner" THEN dont \cup ((knows \cup {ask}) \ {None}) ELSE dont
  /\ \/ live' = FALSE /\ q' = Append(q, "exit")              \* kill_session
     \/ live' = TRUE /\ q' = Append(q, "moved")              \* interrupt_session
  /\ ask' = None /\ ended' = IF ask /= None THEN ended \cup {ask} ELSE ended
  /\ IF Old \/ who = "spawner"
     THEN relayed' = {} /\ settled' = {}
     ELSE UNCHANGED <<relayed, settled>>
  /\ UNCHANGED <<claims, raised, noticed, pend, post, sq, sqNew, watch, ans, ansTook, knows, toUser, heardAsk, told,
                 early, tabCloses, lags, restarts>>

\* spawn_worker: settle_relays(child) for any child event (relay_child), then on_event.
\* "ask" runs notice_asks: an open ask not yet in Child.noticed gets a notice. "exit" is a
\* lifecycle end: children.remove. on_child_event then checks a watched child's spawner again.
WorkerStep ==
  /\ q /= <<>>
  /\ LET e == Head(q)
         s0 == WithWatch(SettleAll(relayed, settled, sq, pend, told, early))
         s == IF watch THEN Dead(s0, FALSE) ELSE s0
         fresh == live /\ ask /= None /\ ask \notin noticed /\ e = "ask"
     IN /\ q' = Tail(q)
        /\ relayed' = s.relayed /\ settled' = s.settled /\ sq' = s.sq /\ told' = s.told
        /\ early' = s.early /\ watch' = s.watch
        /\ pend' = IF fresh THEN s.pend \cup {[k |-> "ask", a |-> ask]} ELSE s.pend
        /\ noticed' = CASE e = "exit" -> {}
                        [] fresh -> noticed \cup {ask}
                        [] OTHER -> noticed
  /\ UNCHANGED <<claims, dont, live, ask, raised, post, sqNew, ans, ansTook, knows, toUser, ended, heardAsk, halts,
                 tabCloses, lags, restarts>>

\* RecvError::Lagged drops the oldest events; resync settles every relayed child, then runs
\* notice_asks and withdraw_dead_relays for each live session (the spawner among them).
Lag ==
  /\ lags < MaxLags /\ q /= <<>>
  /\ \E n \in 1..Len(q) : q' = SubSeq(q, n + 1, Len(q))
  /\ lags' = lags + 1
  /\ LET s0 == WithWatch(SettleAll(relayed, settled, sq, pend, told, early))
         s == IF Old THEN s0 ELSE Dead(s0, watch)
         fresh == live /\ ask /= None /\ ask \notin noticed
     IN /\ relayed' = s.relayed /\ settled' = s.settled /\ sq' = s.sq /\ told' = s.told
        /\ early' = s.early /\ watch' = s.watch
        /\ pend' = IF fresh THEN s.pend \cup {[k |-> "ask", a |-> ask]} ELSE s.pend
        /\ noticed' = IF ~live THEN {} ELSE IF fresh THEN noticed \cup {ask} ELSE noticed
  /\ UNCHANGED <<claims, dont, live, ask, raised, post, sqNew, ans, ansTook, knows, toUser, ended, heardAsk, halts,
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
  /\ UNCHANGED <<claims, live, ask, raised, q, noticed, settled, sq, sqNew, watch, ans, ansTook, toUser, ended, told,
                 early, dont, halts, tabCloses, lags, restarts>>

\* Waiter::relayed after the send: settle_relays, so an answer that raced the send is seen.
\* Unlike the worker's settle, which runs in the worker's own loop, this one runs beside the
\* worker: taking each settled relay (settle_relay, which marks the settle with it) is one
\* step, and telling it (tell_settled's withdrawal or notice) another. OldSettle: the take
\* did not mark, and the tell marked only when it sent the notice.
PostSend(a) ==
  /\ a \in post
  /\ LET done == {x \in relayed : IsSettled(x)} IN
     /\ post' = post \ {a}
     /\ relayed' = relayed \ done
     /\ claims' = claims \cup done
     /\ settled' = IF OldSettle THEN settled ELSE settled \cup done
  /\ UNCHANGED <<dont, live, ask, raised, q, noticed, pend, sq, sqNew, watch, ans, ansTook, knows,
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
  /\ UNCHANGED <<dont, live, ask, raised, q, noticed, post, relayed, sqNew, ans, ansTook,
                 knows, toUser, ended, heardAsk, halts, tabCloses, lags, restarts>>

\* An AskSettled notice: NoticeGuard::AskSettled holds while the settle is unread; the send
\* marks it read.
DeliverSettled(a) ==
  /\ [k |-> "settled", a |-> a] \in pend /\ SpawnerIdle
  /\ pend' = pend \ {[k |-> "settled", a |-> a]}
  /\ IF a \in settled
     THEN told' = [told EXCEPT ![a] = @ + 1] /\ settled' = settled \ {a}
     ELSE UNCHANGED <<told, settled>>
  /\ UNCHANGED <<claims, live, ask, raised, q, noticed, post, relayed, sq, sqNew, watch, ans, ansTook, knows, toUser,
                 ended, heardAsk, early, dont, halts, tabCloses, lags, restarts>>

\* The spawner, having read the ask's notice, asks the user with source relay:<child>; its
\* turn then waits on the answer. It heeds what hyprlayer told it: no relay of an ask it
\* learned ended, of a child it halted, or one a tab-close withdrawal said not to relay
\* again. After a restart nothing tells it, so it may relay from its history.
RelayToUser(a) ==
  /\ SpawnerIdle /\ a \in knows /\ a \notin toUser /\ told[a] = 0 /\ a \notin dont
  /\ sq' = a /\ sqNew' = ~Old /\ toUser' = toUser \cup {a}
  /\ UNCHANGED <<claims, live, ask, raised, q, noticed, pend, post, relayed, settled, watch, ans, ansTook, knows, ended,
                 heardAsk, told, early, dont, halts, tabCloses, lags, restarts>>

\* The worker reads the spawner's own SessionLifecycle AwaitingQuestion (on_event):
\* withdraw_dead_relays. Settling first (on_child_event for the spawner) changes nothing here:
\* the spawner is nobody's relayed child.
CheckRelayQuestion ==
  /\ sqNew
  /\ sqNew' = FALSE
  /\ LET s == Dead(WithWatch([relayed |-> relayed, settled |-> settled, sq |-> sq, pend |-> pend,
                              told |-> told, early |-> early]), watch)
     IN /\ sq' = s.sq /\ settled' = s.settled /\ told' = s.told /\ early' = s.early
        /\ watch' = s.watch
  /\ UNCHANGED <<claims, dont, live, ask, raised, q, noticed, pend, post, relayed, ans, ansTook, knows,
                 toUser, ended, heardAsk, halts, tabCloses, lags, restarts>>

\* The user answers the spawner's question, and the spawner starts `answering`: take_relay.
UserAnswers ==
  /\ sq /= None
  /\ sq' = None
  /\ ans' = sq /\ ansTook' = (sq \in relayed)
  /\ relayed' = relayed \ {sq}
  /\ UNCHANGED <<claims, live, ask, raised, q, noticed, pend, post, settled, sqNew, watch, knows, toUser, ended,
                 heardAsk, told, early, dont, halts, tabCloses, lags, restarts>>

\* The answer lands, or fails: the relay goes back and settle_relays runs; PromptAnswered
\* also tells the spawner the ask was answered (read_settles).
AnswerLands ==
  /\ ans /= None
  /\ ans' = None /\ ansTook' = FALSE
  /\ IF live /\ ask = ans
     THEN /\ ask' = None /\ ended' = ended \cup {ans} /\ q' = Append(q, "moved")
          /\ UNCHANGED <<relayed, settled, sq, pend, told, early>>
     ELSE LET back == IF ansTook THEN relayed \cup {ans} ELSE relayed
              s == SettleAll(back, settled, sq, pend, told, early)
              answered == live   \* PromptAnswered; a gone child's error is another one
          IN /\ relayed' = s.relayed /\ sq' = s.sq /\ pend' = s.pend /\ early' = s.early
             /\ settled' = IF answered THEN {} ELSE s.settled
             /\ told' = IF answered /\ s.told[ans] = told[ans]
                        THEN [s.told EXCEPT ![ans] = @ + 1] ELSE s.told
             /\ UNCHANGED <<ask, ended, q>>
  /\ UNCHANGED <<claims, dont, live, raised, noticed, post, sqNew, watch, knows, toUser, heardAsk, halts, tabCloses,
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
  /\ UNCHANGED <<claims, live, ask, raised, q, noticed, pend, post, sqNew, watch, ans, ansTook, knows, toUser, ended,
                 heardAsk, told, early, halts, lags, restarts>>

\* Shutdown kills every session: the child's ask and the spawner's question die with their
\* processes, and ChildNotices is memory. LeadNotices.tla covers a Lead's held rows.
Restart ==
  /\ restarts < MaxRestarts
  /\ restarts' = restarts + 1
  /\ ended' = IF ask /= None THEN ended \cup {ask} ELSE ended
  /\ ask' = None /\ q' = <<>> /\ noticed' = {} /\ pend' = {} /\ post' = {} /\ claims' = {}
  /\ relayed' = {} /\ settled' = {} /\ sq' = None /\ sqNew' = FALSE /\ watch' = FALSE
  /\ ans' = None /\ ansTook' = FALSE
  /\ UNCHANGED <<live, raised, knows, toUser, heardAsk, told, early, dont, halts, tabCloses, lags>>

Quiet == q = <<>> /\ post = {} /\ claims = {} /\ ans = None /\ ~sqNew

Done == Quiet /\ UNCHANGED vars

Next ==
  \/ Raise \/ OwnTab \/ ExitChild \/ \E who \in Halters : Halt(who)
  \/ WorkerStep \/ Lag
  \/ \E a \in Asks : DeliverAsk(a) \/ PostSend(a) \/ Tell(a) \/ DeliverSettled(a) \/ RelayToUser(a)
  \/ CheckRelayQuestion \/ UserAnswers \/ AnswerLands \/ TabClose \/ Restart
  \/ Done

Spec == Init /\ [][Next]_vars

TypeOK ==
  /\ live \in BOOLEAN /\ ask \in Asks \cup {None} /\ raised \in 0..MaxAsks
  /\ relayed \subseteq Asks /\ settled \subseteq Asks /\ sq \in Asks \cup {None}
  /\ heardAsk \in [Asks -> Nat] /\ told \in [Asks -> Nat]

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

=============================================================================
