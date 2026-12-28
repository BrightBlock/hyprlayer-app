---------------------------- MODULE OpenCodeTurns ----------------------------
(* One composer session on the shared OpenCode 2 server (@opencode/cli 2.4+):
   SessionService::send / respond_permission / interrupt, OpenCodeDriver (send_user_turn's
   echo or held echo, the POSTs it queues in order, interrupt's ask drain, stop and inbox
   cancels) and its filter task over the server's event stream (Core::take: inbox delivered
   and cancelled, a run's start and end, asks; the read-back after a gap in the stream, or
   after a stop that found no run), OpenCode itself (its inbox, runs, asks, death), the relay
   and the forwarder actor, and one desktop's session store, which hands a message sent
   mid-turn to the next step, or sends it now. The relay, actor and desktop steps are SessionTurns' (claude); SKILL.md maps
   every action to the code. *)
EXTENDS Integers, Sequences, FiniteSets

CONSTANTS Composer, Agent, Asks,
          MaxInterrupts,
          MaxDrops,      \* events the driver never sees (a stream reconnect, a lagged receiver)
          MaxDowns,      \* the OpenCode server dying
          MaxWakes,      \* runs OpenCode starts on its own: a subagent's result waking the session
          MaxFails,      \* runs that fail
          MaxLost,       \* answers to an ask that never reach OpenCode
          MaxNows,       \* messages sent now, or waiting ones asked for now
          Refusals,      \* whether a denied ask ends its run
          MaxTakes,      \* waiting messages the person takes back
          Commands,      \* messages that are a `/command`, whose inbox item OpenCode names itself
          SlowAnswers,   \* a prompt's answer reaches the driver a step after OpenCode admits it
          Reads          \* a read-back: "exact" (OpenCode's log stood still under its requests, so
                         \* they are one moment) or "moved" (it never did within the bound: each
                         \* request is its own moment, and only what the log held at the first one
                         \* is covered)

Msgs == Composer \cup Agent

VARIABLES
  \* OpenCode: up, its inbox of undelivered messages, whether a run is going, whether the inbox
  \* waits for a new prompt (a stopped run leaves it parked), the messages the running run read,
  \* open asks, the event stream, and each message's deliveries
  alive, inbox, running, parkedInbox, runMsgs, cOpen, asked, out, drops, downs, wakes, fails, losts,
  delivered,
  \* the message being answered, and the stored messages (a delivered user message, a step, a
  \* reply, a run's end) the driver has neither read back nor had the event of, kept while a read-back can
  \* still come
  answering, log,
  \* the driver: its turn (open, the messages of it a run read, a run going, a stop asked,
  \* something shown since the last end), its undelivered messages and those whose echo
  \* waits, the asks it holds and those of them a read-back listed, the replies it has shown,
  \* its events out, and its POSTs in order
  open, turnMsgs, executing, stopping, unended, undel, heldEcho, pending, listed, shown, bus, pipe,
  \* a stopped turn's TurnDone held until the stop's withdrawals of held messages come back
  doneOwed, stopCancels,
  \* messages already steered again once after a run ended without reading them, and those whose
  \* prompt OpenCode has answered
  woken, posted,
  \* the messages a stop is withdrawing: those undelivered when it was pressed
  stopTargets,
  \* the prompt OpenCode has admitted whose answer the driver has yet to read, and the commands
  \* whose name in the inbox it knows: nothing OpenCode says of any other is matched to it
  unanswered, named,
  \* waiting messages asked for now: those whose withdrawal has not come back, and those it
  \* brought back, which go out again once none is left
  renow, rewith,
  \* waiting messages being taken back, those OpenCode withdrew for it, and a wake that waits for the
  \* last of them; for the rules, whether one ran a message being taken back
  taking, gotBack, wakeHeld, ranTaken,
  \* the take-backs that have not returned, those whose DELETE is on its way, and how many there were
  calls, deletes, takes,
  \* the queued events the last read-back covers, the ends it showed whose events it does not
  \* cover, a stop that found no run and still owes its read-back, and the read-back going on
  older, folded, missed, rb,
  \* the service and forwarder actor: in_turn, next_turn, the stored rows, the relay's held agent
  \* messages, the ids handed back since the last TurnDone, and the resends due
  live, inTurn, nextTurn, stored, accepted, failed, held, dropped, resendDue,
  \* the desktop
  vLive, streaming, vOpen, clicked, sends, chip, stopped,
  \* the rules' bookkeeping: stops pressed, a stop a run outlived, and the messages a stop was for
  interrupts, droppedStop, stopFor, beforeStop,
  \* the messages OpenCode replied to, how each message's run ended, the asks whose answer was lost
  \* with no read-back since, a turn that ended before a reply it had coming, and one that ended
  \* as its run did not, and whether the relay has passed on anything since the last end
  replied, fate, unheard, early, misreported, unclosed,
  \* sends now, and whether one cut the run that was already answering its own message
  nows, cutOwn

ocCore == <<alive, inbox, running, parkedInbox, runMsgs, cOpen, asked, drops, downs, wakes, fails, losts,
            delivered, answering, replied, fate>>
ocVars == <<ocCore, out, log>>
dVars == <<open, turnMsgs, executing, stopping, unended, undel, heldEcho, pending, listed, shown, bus, pipe,
           doneOwed, stopCancels, woken, unanswered, named, renow, rewith, taking, gotBack, wakeHeld,
           ranTaken, early, misreported>>
takeVars == <<calls, deletes, takes>>
rbVars == <<older, folded, missed, rb>>
drvVars == <<dVars, posted, stopTargets, rbVars>>
svcVars == <<unclosed, live, inTurn, nextTurn, stored, accepted, failed, held, dropped, resendDue>>
viewVars == <<vLive, streaming, vOpen, clicked, sends, chip, stopped>>
stopVars == <<interrupts, droppedStop, stopFor, beforeStop>>
vars == <<ocVars, drvVars, svcVars, viewVars, stopVars, unheard, nows, cutOwn, takeVars>>

InSeq(x, s) == \E i \in 1..Len(s) : s[i] = x
Range(s) == {s[i] : i \in 1..Len(s)}
Without(s, x) == SelectSeq(s, LAMBDA y : y /= x)

RECURSIVE SetToSeq(_)
SetToSeq(S) == IF S = {} THEN <<>> ELSE LET x == CHOOSE y \in S : TRUE IN <<x>> \o SetToSeq(S \ {x})

NoRb == [on |-> FALSE, stop |-> FALSE, todo |-> {}, left |-> {}, waits |-> {}, log |-> <<>>, ends |-> 0]

\* The sequence without its first entry that passes.
RECURSIVE Drop1(_, _)
Drop1(q, T) == IF q = <<>> THEN <<>>
               ELSE IF Head(q) \in T THEN Tail(q) ELSE <<Head(q)>> \o Drop1(Tail(q), T)

Outcomes == {"succeeded", "failed", "interrupted"}
Ends == {<<"end", o>> : o \in Outcomes}

\* What OpenCode stores, kept only while a read-back can still read it. A run's end is its `idle`,
\* or the step it aborted when it stores none.
Readable == \/ drops < MaxDrops \/ InSeq(<<"connected">>, out) \/ rb.on \/ missed
            \/ interrupts < MaxInterrupts \/ InSeq(<<"interrupt">>, pipe)
Store(q) == log' = IF Readable THEN log \o q ELSE <<>>

Closes(S) == SetToSeq({<<"resolved", r>> : r \in S})

Init ==
  /\ alive = TRUE /\ inbox = <<>> /\ running = FALSE /\ parkedInbox = FALSE /\ runMsgs = {}
  /\ cOpen = {} /\ asked = {} /\ out = <<>> /\ drops = 0 /\ downs = 0 /\ wakes = 0 /\ fails = 0
  /\ losts = 0 /\ delivered = [m \in Msgs |-> 0] /\ answering = {} /\ log = <<>>
  /\ replied = {} /\ fate = [m \in Msgs |-> "none"]
  /\ open = FALSE /\ turnMsgs = {} /\ executing = FALSE /\ stopping = FALSE
  /\ unended = FALSE /\ undel = {} /\ heldEcho = {} /\ pending = {} /\ listed = {} /\ shown = {}
  /\ bus = <<>> /\ pipe = <<>> /\ doneOwed = FALSE /\ stopCancels = {} /\ woken = {}
  /\ unanswered = {} /\ named = {}
  /\ taking = {} /\ gotBack = {} /\ wakeHeld = FALSE /\ ranTaken = FALSE
  /\ calls = {} /\ deletes = {} /\ takes = 0
  /\ renow = {} /\ rewith = {} /\ nows = 0 /\ cutOwn = FALSE
  /\ early = FALSE /\ misreported = FALSE /\ posted = {} /\ stopTargets = {}
  /\ older = 0 /\ folded = 0 /\ missed = FALSE /\ rb = NoRb
  /\ live = TRUE /\ inTurn = FALSE /\ nextTurn = FALSE /\ stored = {} /\ accepted = {}
  /\ failed = {} /\ held = {} /\ dropped = {} /\ resendDue = {}
  /\ vLive = TRUE /\ streaming = FALSE /\ vOpen = {} /\ clicked = {}
  /\ sends = [m \in Composer |-> 0] /\ chip = [m \in Composer |-> "none"] /\ stopped = FALSE
  /\ interrupts = 0 /\ droppedStop = FALSE /\ stopFor = {} /\ beforeStop = {} /\ unheard = {} /\ unclosed = FALSE

(* ---- Core: the driver's state as one record, so a read-back folds several events into a step ---- *)

D == [open |-> open, turnMsgs |-> turnMsgs, executing |-> executing, stopping |-> stopping,
      unended |-> unended, undel |-> undel, heldEcho |-> heldEcho, pending |-> pending,
      listed |-> listed, shown |-> shown, bus |-> bus, pipe |-> pipe, doneOwed |-> doneOwed,
      stopCancels |-> stopCancels, woken |-> woken, unanswered |-> unanswered, named |-> named,
      taking |-> taking, gotBack |-> gotBack, wakeHeld |-> wakeHeld, ranTaken |-> ranTaken,
      renow |-> renow, rewith |-> rewith, early |-> early, misreported |-> misreported]

Become(d) ==
  /\ open' = d.open /\ turnMsgs' = d.turnMsgs /\ executing' = d.executing /\ stopping' = d.stopping
  /\ unended' = d.unended /\ undel' = d.undel /\ heldEcho' = d.heldEcho /\ pending' = d.pending
  /\ listed' = d.listed \cap d.pending /\ shown' = d.shown /\ bus' = d.bus /\ pipe' = d.pipe
  /\ doneOwed' = d.doneOwed /\ stopCancels' = d.stopCancels /\ woken' = d.woken
  /\ unanswered' = d.unanswered /\ named' = d.named \cap d.undel
  /\ renow' = d.renow /\ rewith' = d.rewith
  /\ taking' = d.taking /\ gotBack' = d.gotBack /\ wakeHeld' = d.wakeHeld /\ ranTaken' = d.ranTaken
  /\ early' = d.early /\ misreported' = d.misreported

Emit(d, ev) == [d EXCEPT !.bus = Append(@, ev)]
Post(d, p) == [d EXCEPT !.pipe = Append(@, p)]

Pending(d) == d.stopCancels \cap d.undel /= {}

End(d) == [Emit(d, <<"turnDone">>) EXCEPT !.unended = FALSE]

\* emit_owed: the end a stopped turn still owes goes out ahead of what comes next, unless what it
\* was for (a hand-back) never came.
Owed(d) == LET e == [d EXCEPT !.doneOwed = FALSE] IN IF d.doneOwed /\ d.unended THEN End(e) ELSE e

\* settle_owed: it goes out once the last withdrawal came back.
Settle(d) == IF Pending(d) THEN d ELSE Owed(d)

\* finish: a stopped turn's end waits for the stop's withdrawals of its held messages, so each
\* hand-back comes first (the relay resends an agent's at the TurnDone).
Finish(d) ==
  [(IF Pending(d) THEN [d EXCEPT !.doneOwed = TRUE, !.unended = TRUE] ELSE End(d))
     EXCEPT !.open = FALSE, !.turnMsgs = {}, !.stopping = FALSE]

\* show: what is shown outside a turn needs an end after it.
Show(d, ev) == Emit([d EXCEPT !.unended = TRUE], ev)
LoneEnd(d) == ~d.open /\ d.unended /\ ~d.doneOwed

Say(d, m) == IF m \in d.shown THEN d ELSE Show([d EXCEPT !.shown = @ \cup {m}], <<"text", m>>)

Decline(d, S) ==
  [d EXCEPT !.bus = @ \o Closes(d.pending \cap S), !.pending = @ \ S]

\* own_id: what OpenCode says of an inbox item is about message m only once the driver knows its name.
Knows(d, m) == m \notin Commands \/ m \in d.named

\* left_to_run: those no stop (one undelivered when it was pressed), no send now and no take-back is
\* withdrawing.
LeftToRun(d) == d.undel \ (stopTargets \cup d.renow \cup d.rewith \cup d.taking)

\* wakes: the run a wake starts reads all that waits, so it holds while a message is being taken back.
Holds(d) == d.taking /= {} \/ d.wakeHeld

\* wake_parked: the messages left to run are woken once, which starts a run for them: a run that never
\* read them, or one that failed before it did, leaves them parked. One whose prompt is still unanswered
\* may be parked too. One a second run also left unread is withdrawn and handed back, as a stop would,
\* so a failing run is not woken forever.
Wake(d) ==
  LET left == LeftToRun(d)
      told == {m \in left \cap posted : ~InSeq(<<"prompt", m>>, d.pipe)}
      giveUp == told \cap d.woken
      e == [d EXCEPT !.pipe = @ \o SetToSeq({<<"cancel", m>> : m \in giveUp})
                               \o (IF (left \ giveUp) \cup d.taking = {} THEN <<>> ELSE <<<<"wake">>>>),
                     !.woken = @ \cup told,
                     !.stopCancels = @ \cup (giveUp \cap d.heldEcho)]
  \* with no turn left open, a hand-back still needs a TurnDone after it for the relay
  IN [e EXCEPT !.doneOwed = @ \/ (~e.open /\ Pending(e))]

\* adopt_or_withdraw: the next user item the driver does not know is its command's. One a stop, a send
\* now or a take-back is withdrawing is withdrawn again, now by name.
Adopt(d, m) ==
  IF m \notin Commands \cap d.undel \/ m \in d.named THEN d
  ELSE LET e == [d EXCEPT !.named = @ \cup {m}]
       IN IF m \in stopTargets \cup d.renow \cup d.taking THEN Post(e, <<"cancel", m>>) ELSE e

RECURSIVE AdoptAll(_, _)
AdoptAll(d, q) == IF q = <<>> THEN d ELSE AdoptAll(Adopt(d, Head(q)), Tail(q))

\* name_commands: the stored messages and the inbox, asked of OpenCode, name every command posted.
LookUp(d) == AdoptAll(d, SetToSeq({m \in Commands : InSeq(<<"user", m>>, log) \/ InSeq(m, inbox)}))

\* execution_end: the run's asks close; the turn ends if this run read one of its messages or a
\* stop was asked; a run outside a turn ends one only if it showed something, or failed.
EndRun(d, outcome) ==
  LET e == Decline([d EXCEPT !.executing = FALSE], Asks)
      ours == (e.open /\ e.turnMsgs /= {}) \/ e.stopping
      lone == LoneEnd(e) \/ (~e.open /\ outcome = "failed")
      told == IF outcome = "failed" /\ ~e.stopping THEN Emit(e, <<"text">>) ELSE e
      \* the rules' view of a turn no stop asked to end
      cut == ~e.stopping /\ \E m \in e.turnMsgs : m \in (replied \cup answering) \ e.shown
      wrong == ~e.stopping /\ \E m \in e.turnMsgs : fate[m] /= outcome
  IN [(IF ours \/ lone THEN Finish(told) ELSE e)
        EXCEPT !.early = @ \/ cut, !.misreported = @ \/ wrong]

\* end_folded: the event of an end the read-back already showed.
EndFolded(d) ==
  LET e == Decline([d EXCEPT !.executing = FALSE, !.stopping = @ /\ d.open], Asks \ d.listed)
  IN IF LoneEnd(e) THEN Finish(e) ELSE e

\* cut_for: the held asks close withdrawn and the run is stopped, ahead of the messages it is for.
\* Nothing is withdrawn from the inbox, and the turn ends as its run does: no stop waits.
CutFor(d, S) == Post(Decline(d, Asks), <<"cut", S>>)

\* resend_now: once every withdrawal asked for came back, or its message was read, the run is cut
\* for those still unread and they go out again, under new ids. None unread: nothing is cut.
ResendNow(d) ==
  IF d.renow /= {} \/ d.rewith = {} THEN d
  ELSE LET e == CutFor(d, d.rewith)
       IN [e EXCEPT !.pipe = @ \o SetToSeq({<<"prompt", m>> : m \in d.rewith}), !.rewith = {}]

\* inbox.delivered: the held echo goes out; a delivery opens the turn if none is open.
Deliver(d, m) ==
  IF m \notin d.undel \/ ~Knows(d, m) THEN d
  ELSE LET e == Owed([d EXCEPT !.undel = @ \ {m}, !.heldEcho = @ \ {m}, !.stopCancels = @ \ {m},
                               !.renow = @ \ {m}, !.taking = @ \ {m}])
       IN ResendNow([(IF m \in d.heldEcho THEN Emit(e, <<"echo", m>>) ELSE e)
             EXCEPT !.open = TRUE, !.turnMsgs = @ \cup {m}])

\* inbox.cancelled: a held one is handed back; the last echoed one of a turn nothing of went to a
\* run ends it, a run going or not.
Cancel(d, m) ==
  IF m \notin d.undel \/ ~Knows(d, m) THEN d
  ELSE IF m \in d.taking
    THEN ResendNow([d EXCEPT !.taking = @ \ {m}, !.gotBack = @ \cup {m}, !.renow = @ \ {m},
                             !.undel = @ \ {m}, !.heldEcho = @ \ {m}])
  ELSE IF m \in d.renow THEN ResendNow([d EXCEPT !.renow = @ \ {m}, !.rewith = @ \cup {m}])
  ELSE LET e == [d EXCEPT !.undel = @ \ {m}, !.heldEcho = @ \ {m}, !.stopCancels = @ \ {m}]
           last == d.open /\ d.turnMsgs = {} /\ (e.undel \ e.heldEcho) = {}
       IN Settle(CASE m \in d.heldEcho -> Show(e, <<"declined", m>>)
                   [] m \notin d.heldEcho /\ last -> Finish(e)
                   [] OTHER -> e)

\* stop_missed: OpenCode had no run to stop, and the read-back since found none either. A message it
\* handed back needs an end after it, a turn open or not: the relay resends an agent's at one.
StopMissed(d) ==
  IF d.stopping /\ ~d.executing
    THEN [(IF d.open \/ LoneEnd(d) \/ Pending(d) THEN Finish(d) ELSE d) EXCEPT !.stopping = FALSE]
    ELSE d

(* ---- send_user_turn: the echo, or the echo held for the delivery; the prompt POST ---- *)

\* Core::send. Mid-turn the echo of a message whose sender hears back waits for OpenCode to read
\* it; otherwise it goes out first and opens the turn.
Send(d, m) ==
  LET e == IF d.open THEN [d EXCEPT !.heldEcho = @ \cup {m}]
           \* a stop pressed with no turn open is not this new turn's
           ELSE [Emit(Owed(d), <<"echo", m>>) EXCEPT !.open = TRUE, !.turnMsgs = {}, !.stopping = FALSE]
  IN Post([e EXCEPT !.undel = @ \cup {m}, !.woken = @ \ {m}, !.named = @ \ {m}], <<"prompt", m>>)

SendFrom(d, m) ==
  /\ live
  /\ Become(Send(d, m))
  /\ accepted' = accepted \cup {m}
  \* the code's fresh id per send: nothing said of the last one matches this one
  /\ out' = [i \in 1..Len(out) |->
               IF out[i] \in {<<"enqueued", m>>, <<"cancelled", m>>, <<"delivered", m>>} THEN <<"stale">> ELSE out[i]]
  /\ rb' = [rb EXCEPT !.left = @ \ {m}]
  /\ posted' = posted \ {m} /\ stopTargets' = stopTargets \ {m}
  /\ UNCHANGED <<ocCore, log, older, folded, missed, unheard, cutOwn>>

SendServer(m) == SendFrom(D, m) /\ UNCHANGED nows

\* Enter: mid-turn its message goes out at once (`hand_over`), unless an ask is open, which it
\* waits for, and stays
\* `unechoed` until its echo; a handed-back one is sent again once the view is idle.
ClientSend(m) ==
  /\ m \in Composer /\ vLive /\ sends[m] < 2 /\ vOpen = {}
  /\ (chip[m] = "none" /\ sends[m] = 0) \/ (chip[m] = "queued" /\ ~streaming)
  /\ SendServer(m)
  /\ sends' = [sends EXCEPT ![m] = @ + 1]
  /\ streaming' = TRUE
  /\ chip' = [chip EXCEPT ![m] = "unechoed"] /\ stopped' = FALSE
  /\ UNCHANGED <<unclosed, live, inTurn, nextTurn, stored, failed, held, dropped, resendDue,
                 vLive, vOpen, clicked, stopVars>>

\* Send now: the cut goes out ahead of the message, so it can only stop a run that has not read it.
\* With no turn known it is a plain send.
ClientNow(m) ==
  /\ m \in Composer /\ vLive /\ sends[m] = 0 /\ chip[m] = "none"
  /\ nows < MaxNows /\ nows' = nows + 1
  /\ streaming \/ vOpen /= {}
  /\ SendFrom(IF open \/ executing THEN CutFor(D, {m}) ELSE D, m)
  /\ sends' = [sends EXCEPT ![m] = @ + 1]
  /\ streaming' = TRUE
  /\ chip' = [chip EXCEPT ![m] = "unechoed"] /\ stopped' = FALSE
  /\ UNCHANGED <<unclosed, live, inTurn, nextTurn, stored, failed, held, dropped, resendDue,
                 vLive, vOpen, clicked, stopVars>>

\* Send now with an empty box: OpenCode may be reading a waiting message this moment, and says so
\* only by event, so each is withdrawn first and only one it had not read is worth a cut. One a stop is
\* already withdrawing is left to it.
ClientNowWaiting ==
  LET S == {m \in (heldEcho \ stopCancels) \cap Composer : chip[m] = "unechoed"} IN
  /\ S /= {} /\ vLive /\ live /\ renow = {} /\ rewith = {}
  /\ nows < MaxNows /\ nows' = nows + 1
  /\ Become([D EXCEPT !.renow = S, !.pipe = @ \o SetToSeq({<<"cancel", m>> : m \in S})])
  /\ UNCHANGED <<ocVars, posted, stopTargets, rbVars, svcVars, viewVars, stopVars, unheard, cutOwn>>

AgentSend(m) ==
  /\ m \in Agent /\ m \notin accepted
  /\ SendServer(m)
  /\ held' = held \cup {m}
  /\ UNCHANGED <<unclosed, live, inTurn, nextTurn, stored, failed, dropped, resendDue, viewVars, stopVars>>

\* cancel_queued_message: the person takes a waiting message back. Its DELETE goes out beside the POSTs,
\* not behind them; a command with no name yet is withdrawn once it has one.
ClientTakeBack(m) ==
  /\ m \in heldEcho \cap Composer /\ chip[m] = "unechoed" /\ m \notin calls \cup renow \cup rewith
  /\ vLive /\ live /\ takes < MaxTakes /\ takes' = takes + 1
  /\ Become([D EXCEPT !.taking = @ \cup {m}])
  /\ calls' = calls \cup {m} /\ deletes' = deletes \cup (IF Knows(D, m) THEN {m} ELSE {})
  /\ UNCHANGED <<ocVars, posted, stopTargets, rbVars, svcVars, viewVars, stopVars, unheard, nows, cutOwn>>

\* OpenCode withdraws what its inbox still holds, or the DELETE fails.
OcTake(m) ==
  /\ m \in deletes /\ deletes' = deletes \ {m}
  /\ \/ /\ alive /\ InSeq(m, inbox)
        /\ inbox' = Without(inbox, m) /\ out' = Append(out, <<"cancelled", m>>) /\ stopFor' = stopFor \ {m}
     \/ UNCHANGED <<inbox, out, stopFor>>
  /\ UNCHANGED <<alive, running, parkedInbox, runMsgs, cOpen, asked, drops, downs, wakes, fails, losts,
                 delivered, answering, replied, fate, log, drvVars, svcVars, viewVars, interrupts,
                 droppedStop, beforeStop, unheard, nows, cutOwn, calls, takes>>

\* It returns once the message is withdrawn or read, or at its deadline, and a wake held for it goes out.
TakeEnds(m) ==
  /\ m \in calls \ deletes /\ calls' = calls \ {m}
  /\ LET d == [D EXCEPT !.taking = @ \ {m}, !.gotBack = @ \ {m}]
     IN Become(IF d.taking = {} /\ d.wakeHeld THEN Post([d EXCEPT !.wakeHeld = FALSE], <<"wake">>) ELSE d)
  /\ chip' = IF m \in gotBack THEN [chip EXCEPT ![m] = "taken"] ELSE chip
  /\ UNCHANGED <<ocVars, posted, stopTargets, rbVars, svcVars, vLive, streaming, vOpen, clicked, sends,
                 stopped, stopVars, unheard, nows, cutOwn, deletes, takes>>

(* ---- respond_permission and interrupt ---- *)

Take(d, r) == IF r \in d.pending THEN Emit([d EXCEPT !.pending = @ \ {r}], <<"resolved", r>>) ELSE d

\* take_ask: an ask the driver holds closes at once; the reply is POSTed either way.
ClientAnswer(r) ==
  /\ r \in vOpen \ clicked /\ live
  /\ clicked' = clicked \cup {r}
  /\ Become(Post(Take(D, r), <<"reply", r>>))
  /\ UNCHANGED <<ocVars, posted, stopTargets, rbVars, svcVars, vLive, streaming, vOpen, sends, chip,
                 stopped, stopVars, unheard>>

\* OpenCodeDriver::reply_as: a spawner's answer_prompt / answer_question, or the server's answer
\* to a question relaying a child's ask. Only an ask the driver holds is taken (take_ask) and
\* replied to; any other id does nothing.
AgentAnswer(r) ==
  /\ r \in pending /\ live
  /\ Become(Post(Take(D, r), <<"reply", r>>))
  /\ UNCHANGED <<ocVars, posted, stopTargets, rbVars, svcVars, viewVars, stopVars, unheard>>

\* interrupt: every held ask closes withdrawn; a cancel for each undelivered message, then the
\* stop, go out in order behind what is queued. The stop stays asked until a run's end, or the
\* stop finding none, settles it, with or without a turn open.
Interrupt ==
  /\ interrupts < MaxInterrupts /\ live
  /\ interrupts' = interrupts + 1
  \* withdrawals first: a run a subagent's result wakes must find none of them parked
  \* one a send now already brought back is handed back here: no withdrawal is coming for it
  /\ Become([Decline([D EXCEPT !.undel = @ \ rewith, !.heldEcho = @ \ rewith, !.renow = {}, !.rewith = {},
                                !.bus = @ \o SetToSeq({<<"declined", m>> : m \in rewith}),
                                !.unended = @ \/ rewith /= {}], Asks)
              EXCEPT !.stopping = @ \/ open \/ executing \/ undel /= {},
                !.pipe = @ \o SetToSeq({<<"cancel", m>> : m \in undel \ rewith}) \o <<<<"interrupt">>>>,
                !.stopCancels = @ \cup (heldEcho \ rewith)])
  /\ beforeStop' = accepted
  /\ stopTargets' = stopTargets \cup undel
  /\ stopped' \in {stopped, TRUE}
  /\ UNCHANGED <<ocVars, posted, rbVars, svcVars, vLive, streaming, vOpen, clicked, sends, chip,
                 droppedStop, stopFor, unheard>>

(* ---- OpenCode ---- *)

\* A run's end: its asks go with no reply event, and the rest of the inbox waits parked.
RunEnds(outcome) ==
  /\ running' = FALSE /\ runMsgs' = {} /\ cOpen' = {} /\ answering' = {}
  /\ parkedInbox' = (inbox /= <<>>)
  /\ fate' = [m \in Msgs |-> IF m \in runMsgs THEN outcome ELSE fate[m]]
  /\ Store(<<<<"end", outcome>>>>)
  /\ unheard' = {}

\* OpenCode handles the driver's POSTs one at a time, in order (`spawn_posts` sends each once
\* the one before is answered). A dead server fails every one.
OcPost ==
  /\ pipe /= <<>> /\ unanswered = {}
  /\ LET p == Head(pipe)
         d == [D EXCEPT !.pipe = Tail(@)]
         \* post_failed: a held echo is handed back; an echoed message's turn fails
         gone == [d EXCEPT !.undel = @ \ {p[2]}, !.heldEcho = @ \ {p[2]}]
         last == open /\ turnMsgs = {} /\ (undel \ heldEcho) = {p[2]}
     IN
     IF ~alive
       THEN /\ IF p[1] = "prompt" /\ live
                 THEN /\ failed' = failed \cup {p[2]}
                      /\ Become(CASE p[2] \in heldEcho -> Show(gone, <<"declined", p[2]>>)
                                  [] p[2] \notin heldEcho /\ last -> Finish(Emit(gone, <<"text">>))
                                  [] OTHER -> Emit(gone, <<"text">>))
                 ELSE /\ Become(d) /\ UNCHANGED failed
            /\ UNCHANGED <<ocVars, posted, missed, stopFor, unheard, cutOwn>>
       ELSE /\ Become(CASE p[1] = "prompt" /\ SlowAnswers -> [d EXCEPT !.unanswered = {p[2]}]
                        \* a command whose name is still on its way is looked up first, and so is one to wake
                        [] p[1] = "cancel" /\ ~Knows(D, p[2]) -> LookUp(d)
                        [] p[1] = "wake" ->
                             [LookUp(d) EXCEPT !.wakeHeld = @ \/ Holds(D),
                                !.ranTaken = @ \/ (~Holds(D) /\ Range(inbox) \cap LeftToRun(D) /= {}
                                                   /\ taking \cap Range(inbox) /= {})]
                        [] OTHER -> d)
            /\ UNCHANGED <<alive, asked, drops, downs, wakes, fails, delivered, replied, failed>>
            /\ cutOwn' = (cutOwn \/ (p[1] = "cut" /\ running /\ p[2] \cap runMsgs /= {}))
            /\ CASE p[1] = "prompt" ->
                      \* admitted, it starts a run at once if none is going (the race probe:
                      \* a stop right after the prompt's answer always found the run)
                      /\ inbox' = Append(inbox, p[2]) /\ parkedInbox' = FALSE
                      /\ running' = TRUE /\ runMsgs' = IF running THEN runMsgs ELSE {}
                      /\ out' = out \o <<<<"enqueued", p[2]>>>> \o (IF running THEN <<>> ELSE <<<<"started">>>>)
                      /\ posted' = IF SlowAnswers THEN posted ELSE posted \cup {p[2]}
                      /\ UNCHANGED <<cOpen, answering, log, losts, fate, missed, stopFor, unheard>>
                 [] p[1] = "interrupt" /\ running ->
                      \* the run stops; the stop is also for what the inbox still holds
                      /\ RunEnds("interrupted")
                      /\ out' = Append(out, <<"ended", "interrupted">>)
                      /\ stopFor' = Range(inbox) \cap beforeStop
                      /\ UNCHANGED <<inbox, losts, posted, missed>>
                 [] p[1] = "cut" /\ running ->
                      /\ RunEnds("interrupted")
                      /\ out' = Append(out, <<"ended", "interrupted">>)
                      /\ stopFor' = stopFor \ runMsgs
                      /\ UNCHANGED <<inbox, losts, posted, missed>>
                 [] p[1] = "interrupt" /\ ~running ->
                      \* interrupted: false. The filter task reads back, then settles the stop
                      /\ missed' = TRUE
                      /\ parkedInbox' = (parkedInbox \/ inbox /= <<>>)
                      /\ stopFor' = Range(inbox) \cap beforeStop
                      /\ UNCHANGED <<inbox, running, runMsgs, cOpen, out, answering, log, losts, fate, posted, unheard>>
                 [] p[1] = "cancel" /\ InSeq(p[2], inbox) ->
                      /\ inbox' = Without(inbox, p[2])
                      /\ out' = Append(out, <<"cancelled", p[2]>>)
                      \* withdrawn, it never runs for this stop; a resend is a new message
                      /\ stopFor' = stopFor \ {p[2]}
                      /\ UNCHANGED <<running, parkedInbox, runMsgs, cOpen, answering, log, losts, fate, posted, missed, unheard>>
                 [] p[1] = "wake" /\ ~Holds(D) /\ Range(inbox) \cap LeftToRun(D) /= {} ->
                      \* the newest the inbox holds, queued and then steered: that starts a run for all that waits
                      /\ parkedInbox' = FALSE /\ running' = TRUE
                      /\ runMsgs' = IF running THEN runMsgs ELSE {}
                      /\ out' = IF running THEN out ELSE Append(out, <<"started">>)
                      /\ UNCHANGED <<inbox, cOpen, answering, log, losts, fate, stopFor, posted, missed, unheard>>
                 [] p[1] = "reply" /\ p[2] \in cOpen ->
                      \/ /\ cOpen' = cOpen \ {p[2]}
                         /\ out' = Append(out, <<"replied", p[2]>>)
                         /\ UNCHANGED <<inbox, running, parkedInbox, runMsgs, answering, log, losts, fate, stopFor, posted, missed, unheard>>
                      \/ \* denied: the run ends, interrupted
                         /\ Refusals /\ running
                         /\ RunEnds("interrupted")
                         /\ stopFor' = stopFor \ runMsgs
                         /\ out' = out \o <<<<"replied", p[2]>>, <<"ended", "interrupted">>>>
                         /\ UNCHANGED <<inbox, losts, posted, missed>>
                      \/ \* denied on 2.4, OpenCode itself runs what waits
                         /\ Refusals /\ running /\ inbox /= <<>>
                         /\ running' = TRUE /\ runMsgs' = {} /\ cOpen' = {} /\ answering' = {}
                         /\ parkedInbox' = FALSE /\ unheard' = {}
                         /\ fate' = [m \in Msgs |-> IF m \in runMsgs THEN "interrupted" ELSE fate[m]]
                         /\ Store(<<<<"end", "interrupted">>>>)
                         /\ stopFor' = stopFor \ runMsgs
                         /\ out' = out \o <<<<"replied", p[2]>>, <<"ended", "interrupted">>, <<"started">>>>
                         /\ UNCHANGED <<inbox, losts, posted, missed>>
                      \/ \* the answer never arrives, and OpenCode waits on
                         /\ losts < MaxLost /\ losts' = losts + 1
                         /\ unheard' = unheard \cup {p[2]}
                         /\ UNCHANGED <<inbox, running, parkedInbox, runMsgs, cOpen, out, answering, log, fate, stopFor, posted, missed>>
                 [] OTHER ->
                      UNCHANGED <<inbox, running, parkedInbox, runMsgs, cOpen, out, answering, log, losts, fate, stopFor, posted, missed, unheard>>
  /\ UNCHANGED <<stopTargets, older, folded, rb, unclosed, live, inTurn, nextTurn, stored, accepted, held, dropped, resendDue,
                 viewVars, interrupts, droppedStop, beforeStop, nows>>

\* The driver reads the answer to the prompt it sent last (`admitted`).
Answered ==
  /\ unanswered /= {}
  /\ Become([D EXCEPT !.unanswered = {}])
  /\ posted' = posted \cup (unanswered \cap undel)
  /\ UNCHANGED <<ocVars, stopTargets, rbVars, svcVars, viewVars, stopVars, unheard>>

\* A subagent's result wakes the session with a run no prompt started.
OcWake ==
  /\ alive /\ ~running /\ wakes < MaxWakes
  /\ running' = TRUE /\ runMsgs' = {} /\ wakes' = wakes + 1
  /\ out' = Append(out, <<"started">>)
  /\ UNCHANGED <<alive, inbox, parkedInbox, cOpen, asked, drops, downs, fails, losts, delivered, answering, replied,
                 fate, log, drvVars, svcVars, viewVars, stopVars, unheard>>

\* At a step boundary the run reads the next inbox message, steered in, and answers it. One step
\* moves it from the inbox to the stored messages. A read-back at one moment that falls between a
\* delivery and its reply only has less to fold in, so there the reply comes with the delivery.
OcDeliver ==
  /\ alive /\ running /\ inbox /= <<>> /\ cOpen = {} /\ answering = {}
  /\ LET m == Head(inbox)
         whole == Reads = "exact"
     IN
     /\ inbox' = Tail(inbox)
     /\ delivered' = [delivered EXCEPT ![m] = @ + 1]
     /\ runMsgs' = runMsgs \cup {m}
     /\ answering' = IF whole THEN {} ELSE {m}
     /\ replied' = IF whole THEN replied \cup {m} ELSE replied
     /\ out' = out \o <<<<"delivered", m>>>> \o (IF whole THEN <<<<"text", m>>>> ELSE <<>>)
     /\ Store(<<<<"user", m>>>> \o (IF whole THEN <<<<"text", m>>>> ELSE <<>>))
  /\ UNCHANGED <<alive, running, parkedInbox, cOpen, asked, drops, downs, wakes, fails, losts, fate, drvVars,
                 svcVars, viewVars, stopVars, unheard>>

OcReply ==
  /\ alive /\ running /\ answering /= {} /\ cOpen = {}
  /\ LET m == CHOOSE x \in answering : TRUE IN
     out' = Append(out, <<"text", m>>) /\ Store(<<<<"text", m>>>>)
  /\ answering' = {} /\ replied' = replied \cup answering
  /\ UNCHANGED <<alive, inbox, running, parkedInbox, runMsgs, cOpen, asked, drops, downs, wakes, fails, losts,
                 delivered, fate, drvVars, svcVars, viewVars, stopVars, unheard>>

\* A step asks: its start is stored and sent ahead of the ask.
OcAsk(r) ==
  /\ alive /\ running /\ r \notin asked
  /\ asked' = asked \cup {r} /\ cOpen' = cOpen \cup {r}
  /\ out' = out \o <<<<"step">>, <<"ask", r>>>> /\ Store(<<<<"step">>>>)
  /\ UNCHANGED <<alive, inbox, running, parkedInbox, runMsgs, drops, downs, wakes, fails, losts, delivered,
                 answering, replied, fate, drvVars, svcVars, viewVars, stopVars, unheard>>

\* Another OpenCode client (its TUI or web UI) answers the ask: permission.replied.
OcElsewhereReply(r) ==
  /\ alive /\ r \in cOpen
  /\ cOpen' = cOpen \ {r} /\ unheard' = unheard \ {r}
  /\ out' = Append(out, <<"replied", r>>)
  /\ UNCHANGED <<alive, inbox, running, parkedInbox, runMsgs, asked, drops, downs, wakes, fails, losts, delivered,
                 answering, replied, fate, log, drvVars, svcVars, viewVars, stopVars>>

\* The run ends: it succeeds once the inbox is drained, or fails at any point; a failed run leaves
\* the rest of the inbox parked.
OcFinish(outcome) ==
  /\ alive /\ running
  /\ outcome = "succeeded" => (inbox = <<>> /\ cOpen = {} /\ answering = {})
  /\ outcome = "failed" => fails < MaxFails
  /\ fails' = fails + (IF outcome = "failed" THEN 1 ELSE 0)
  /\ RunEnds(outcome)
  /\ out' = Append(out, <<"ended", outcome>>)
  \* a stop OpenCode took while this run's message waited to run did not stop it
  /\ droppedStop' = (droppedStop \/ (outcome = "succeeded" /\ runMsgs \cap stopFor /= {}))
  /\ stopFor' = stopFor \ runMsgs
  /\ UNCHANGED <<alive, inbox, asked, drops, downs, wakes, losts, delivered, replied, drvVars,
                 svcVars, viewVars, interrupts, beforeStop>>

\* The server dies: its runs and its event stream with it. Its durable inbox stays for a resume,
\* which the model leaves out.
OcDown ==
  /\ alive /\ downs < MaxDowns
  /\ alive' = FALSE /\ downs' = downs + 1
  /\ running' = FALSE /\ runMsgs' = {} /\ cOpen' = {} /\ out' = <<>>
  /\ answering' = {} /\ log' = <<>> /\ unheard' = {}
  /\ UNCHANGED <<inbox, parkedInbox, asked, drops, wakes, fails, losts, delivered, replied, fate,
                 drvVars, svcVars, viewVars, stopVars>>

\* watch_exit sees the child gone and every driver on the server sends Exited (crashed).
ServerExited ==
  /\ ~alive /\ live /\ ~InSeq(<<"exited">>, bus)
  /\ Become(Emit(D, <<"exited">>))
  /\ UNCHANGED <<ocVars, posted, stopTargets, rbVars, svcVars, viewVars, stopVars, unheard>>

\* An event the driver never sees: a reconnect gap, or its broadcast receiver lagging. The new
\* stream starts with server.connected; a lagged receiver's next read is the Lagged error.
SseDrop ==
  /\ out /= <<>> /\ drops < MaxDrops /\ Head(out) /= <<"connected">>
  /\ out' = <<<<"connected">>>> \o Tail(out) /\ drops' = drops + 1
  /\ UNCHANGED <<alive, inbox, running, parkedInbox, runMsgs, cOpen, asked, downs, wakes, fails, losts, delivered,
                 answering, replied, fate, log, drvVars, svcVars, viewVars, stopVars, unheard>>

(* ---- the filter task: Core::take, and the read-back ---- *)

\* A message sent again has a new id: its prompt has yet to be answered, and nothing said of the
\* old one matches it.
Renewed == {m \in Msgs : InSeq(<<"prompt", m>>, pipe') /\ ~InSeq(<<"prompt", m>>, pipe)}
Reposted(q) ==
  /\ posted' = (posted \cup (named' \ named)) \ Renewed
  /\ out' = [i \in 1..Len(q) |->
               IF q[i][1] \in {"enqueued", "cancelled", "delivered"} /\ q[i][2] \in Renewed THEN <<"stale">> ELSE q[i]]

\* An event at or before the log position a read-back read is covered: its run's start and end are
\* already told. Asks carry no position: an old one with no run known to be going is stale, any other
\* opens again until its reply or its run's end, right behind it, closes it; an ask the read-back
\* listed is newer than any end it covers.
DriverRead ==
  /\ out /= <<>> /\ Head(out) /= <<"connected">> /\ ~rb.on
  /\ LET ev == Head(out)
         covered == older > 0
         \* the event of an end the read-back showed, past the position it covers
         known == ev[1] = "ended" /\ ~covered /\ folded > 0
     IN
     /\ older' = IF covered THEN older - 1 ELSE 0
     /\ folded' = IF known THEN folded - 1 ELSE folded
     /\ log' = CASE covered \/ known -> log
                 [] ev[1] = "delivered" -> Drop1(log, {<<"user", ev[2]>>})
                 [] ev[1] \in {"step", "text"} -> Drop1(log, {ev})
                 [] ev[1] = "ended" -> Drop1(log, Ends)
                 [] OTHER -> log
     /\ Become(
          CASE ev[1] = "stale" -> D
            [] ev[1] = "enqueued" -> IF covered THEN D ELSE Adopt(D, ev[2])
            [] ev[1] \in {"started", "step"} -> IF covered THEN D ELSE [D EXCEPT !.executing = TRUE]
            [] ev[1] = "delivered" -> Deliver(D, ev[2])
            [] ev[1] = "text" -> Say(IF covered THEN D ELSE [D EXCEPT !.executing = TRUE], ev[2])
            [] ev[1] = "cancelled" -> Cancel(D, ev[2])
            [] ev[1] = "ended" ->
                 CASE covered -> Decline(D, Asks \ listed)
                   [] known -> EndFolded(D)
                   [] OTHER -> EndRun(Wake(D), ev[2])
            [] ev[1] = "ask" ->
                 IF ev[2] \in pending \/ (~executing /\ ~open) THEN D ELSE Show([D EXCEPT !.pending = @ \cup {ev[2]}], <<"ask", ev[2]>>)
            [] ev[1] = "replied" -> Take(D, ev[2]))
  /\ Reposted(Tail(out))
  /\ UNCHANGED <<ocCore, stopTargets, missed, rb, svcVars, viewVars, stopVars, unheard>>

\* The stored messages the driver was not told of, oldest first, as the events they stand for.
RECURSIVE Fold(_, _)
Fold(d, q) ==
  IF q = <<>> THEN d
  ELSE LET x == Head(q)
           going == [d EXCEPT !.executing = TRUE]
       IN Fold(CASE x[1] = "user" -> [Deliver(d, x[2]) EXCEPT !.executing = TRUE]
                 [] x[1] = "step" -> going
                 [] x[1] = "text" -> Say(going, x[2])
                 [] x[1] = "end" -> EndRun(d, x[2]), Tail(q))

RECURSIVE CancelAll(_, _)
CancelAll(d, q) == IF q = <<>> THEN d ELSE CancelAll(Cancel(d, Head(q)), Tail(q))

\* Core::resync over what was read: a command not known by name is one of the stored messages or waits
\* in the inbox. A message that had left the inbox and is not stored was
\* cancelled; then the stored messages; then, with no run going at that one moment, whatever run the
\* driver still knows of is over. Its open asks come last: one it does not hold is passed on, one it
\* holds that OpenCode dropped closes.
ReadBack(v) ==
  LET known == AdoptAll(D, SetToSeq({m \in Commands : InSeq(<<"user", m>>, v.log) \/ m \in v.waits}))
      a == CancelAll(known, SetToSeq({m \in undel \cap v.left : ~InSeq(<<"user", m>>, v.log)}))
      b == Fold(a, v.log)
      ended == \E i \in 1..Len(v.log) : v.log[i] \in Ends
      unstored == v.idle /\ (b.executing \/ (b.open /\ b.turnMsgs /= {}))
      w == IF ended \/ unstored THEN Wake(b) ELSE b
      c == IF unstored THEN EndRun(w, "interrupted") ELSE w
      stale == c.pending \ cOpen
      fresh == cOpen \ c.pending
      e == Decline(c, stale)
      f == IF fresh = {} THEN e
           ELSE [e EXCEPT !.bus = @ \o SetToSeq({<<"ask", r>> : r \in fresh}),
                          !.unended = TRUE, !.pending = @ \cup fresh]
      g == [f EXCEPT !.listed = f.pending]
  IN Become(IF v.stop THEN StopMissed(g) ELSE g)

EndsIn(q) == Len(SelectSeq(q, LAMBDA e : e[1] = "ended"))

Gap == out /= <<>> /\ Head(out) = <<"connected">>

\* What a read-back is for (a stop that found no run, or a gap), and the events queued behind it.
Cause(stop) == IF stop THEN missed ELSE Gap
Queued(stop) == IF stop THEN out ELSE Tail(out)

\* The filter task reads server.connected (or Lagged), or a stop found no run, and it reads back
\* what OpenCode holds. What the driver knows of its prompts is noted first: one whose prompt
\* OpenCode has not answered yet is not in its inbox either.
RbStart(stop) ==
  /\ Cause(stop) /\ Reads = "moved" /\ ~rb.on /\ alive
  /\ out' = Queued(stop) /\ older' = Len(Queued(stop)) /\ missed' = (missed /\ ~stop)
  /\ rb' = [NoRb EXCEPT !.on = TRUE, !.stop = stop, !.todo = {"inbox", "messages"}, !.left = undel \cap posted]
  /\ UNCHANGED <<ocCore, log, dVars, posted, stopTargets, folded, svcVars, viewVars, stopVars, unheard>>

\* Past the bound the requests are taken as they came: each once the last is answered.
RbRead(w) ==
  /\ rb.on /\ alive /\ w \in rb.todo
  /\ w = "messages" => rb.todo = {"messages"}
  /\ rb' = [rb EXCEPT !.todo = @ \ {w},
                      !.left = IF w = "inbox" THEN @ \ Range(inbox) ELSE @,
                      !.waits = IF w = "inbox" THEN Range(inbox) \cap Commands ELSE @,
                      !.log = IF w = "messages" THEN log ELSE @,
                      !.ends = IF w = "messages" THEN EndsIn(SubSeq(out, older + 1, Len(out))) ELSE @]
  /\ UNCHANGED <<ocVars, dVars, posted, stopTargets, older, folded, missed, svcVars, viewVars, stopVars, unheard>>

Resync(stop) ==
  \/ /\ rb.on /\ alive /\ rb.todo = {} /\ stop = rb.stop
     /\ ReadBack([stop |-> stop, left |-> rb.left, waits |-> rb.waits, log |-> rb.log, idle |-> FALSE])
     /\ rb' = NoRb /\ folded' = rb.ends /\ unheard' = {}
     /\ log' = SubSeq(log, Len(rb.log) + 1, Len(log))
     /\ Reposted(out) /\ UNCHANGED <<ocCore, older, missed, stopTargets, svcVars, viewVars, stopVars>>
  \/ /\ Reads = "exact" /\ Cause(stop) /\ alive
     /\ ReadBack([stop |-> stop, left |-> (undel \cap posted) \ Range(inbox), waits |-> Range(inbox),
                  log |-> log, idle |-> ~running])
     /\ older' = Len(Queued(stop)) /\ missed' = (missed /\ ~stop)
     /\ log' = <<>> /\ folded' = 0 /\ unheard' = {}
     /\ Reposted(Queued(stop)) /\ UNCHANGED <<ocCore, rb, stopTargets, svcVars, viewVars, stopVars>>
  \/ \* a dead server answers nothing; the stop that asked still settles
     /\ ~alive /\ IF rb.on THEN stop = rb.stop ELSE stop /\ missed
     /\ Become(IF stop THEN StopMissed([D EXCEPT !.executing = FALSE]) ELSE D)
     /\ rb' = NoRb /\ missed' = (missed /\ (rb.on \/ ~stop))
     /\ UNCHANGED <<ocVars, older, folded, posted, stopTargets, svcVars, viewVars, stopVars, unheard>>

(* ---- spawn_relay + ActorState::handle_event (author_for's next_turn), the desktop ---- *)

\* On Exited the relay drops the driver and ends; the desktop clears its working state and its
\* cards and hands back its own unechoed messages, and the relay reports an agent's
\* (held::report_undelivered).
RelayExited ==
  /\ bus /= <<>> /\ Head(bus) = <<"exited">> /\ resendDue = {}
  /\ Become([D EXCEPT !.bus = <<>>])
  /\ live' = FALSE /\ vLive' = FALSE /\ unclosed' = FALSE
  /\ inTurn' = FALSE /\ nextTurn' = FALSE /\ streaming' = FALSE /\ vOpen' = {}
  /\ chip' = [m \in Composer |-> IF chip[m] = "unechoed"
                                   THEN IF stopped THEN "returned" ELSE "queued"
                                   ELSE chip[m]]
  /\ failed' = failed \cup held /\ held' = {} /\ dropped' = {}
  /\ UNCHANGED <<ocVars, posted, stopTargets, rbVars, stored, accepted, resendDue, clicked, sends, stopped,
                 stopVars, unheard>>

Relay ==
  /\ bus /= <<>> /\ Head(bus) /= <<"exited">> /\ resendDue = {}
  /\ LET ev == Head(bus)
         back == IF stopped THEN "returned" ELSE "queued"
     IN
     /\ Become([D EXCEPT !.bus = Tail(@)])
     /\ unclosed' = CASE ev[1] \in {"echo", "text", "ask", "declined"} -> TRUE
                      [] ev[1] = "turnDone" -> FALSE
                      [] OTHER -> unclosed
     /\ inTurn' = CASE ev[1] = "echo" -> TRUE
                   [] ev[1] = "text" -> TRUE   \* open_unprompted_turn
                   [] ev[1] = "turnDone" -> FALSE
                   [] OTHER -> inTurn
     /\ nextTurn' = CASE ev[1] = "echo" /\ inTurn -> TRUE
                     [] ev[1] = "text" /\ ~inTurn -> FALSE
                     [] OTHER -> nextTurn
     /\ stored' = IF ev[1] \in {"echo", "ask"} THEN stored \cup {ev[2]} ELSE stored
     /\ streaming' = CASE ev[1] \in {"echo", "ask", "text"} -> TRUE
                      [] ev[1] = "turnDone" -> FALSE
                      [] OTHER -> streaming
     \* OpenCode's permission actions (read, shell) never match a tool's (Read, Bash), so a tool
     \* result never decides a card here
     /\ vOpen' = CASE ev[1] = "ask" -> vOpen \cup {ev[2]}
                  [] ev[1] = "resolved" -> vOpen \ {ev[2]}
                  [] OTHER -> vOpen
     \* an ask shown again can be answered again
     /\ clicked' = IF ev[1] = "ask" THEN clicked \ {ev[2]} ELSE clicked
     /\ chip' = CASE ev[1] = "echo" /\ ev[2] \in Composer -> [chip EXCEPT ![ev[2]] = "none"]
                 [] ev[1] = "declined" /\ ev[2] \in Composer /\ chip[ev[2]] = "unechoed" ->
                      [chip EXCEPT ![ev[2]] = back]
                 [] OTHER -> chip
     /\ held' = IF ev[1] = "echo" THEN held \ {ev[2]} ELSE held
     /\ dropped' = CASE ev[1] = "declined" -> dropped \cup {ev[2]}
                    [] ev[1] = "turnDone" -> {}
                    [] OTHER -> dropped
     /\ resendDue' = IF ev[1] = "turnDone" THEN dropped \cap held ELSE {}
  /\ UNCHANGED <<ocVars, posted, stopTargets, rbVars, live, accepted, failed, vLive, sends, stopped,
                 stopVars, unheard>>

\* held::send_again: OpenCode's send never fails.
RelayResend ==
  \E m \in resendDue :
    /\ resendDue' = resendDue \ {m}
    /\ SendServer(m)
    /\ UNCHANGED <<unclosed, live, inTurn, nextTurn, stored, failed, held, dropped, viewVars, stopVars>>

\* The attach's reply says whether the forwarder's turn is open (turn_started_at); the view
\* shows it working unless an ask parks it, as restored_view does.
ClientReload ==
  /\ vLive /\ live
  /\ vOpen' = pending \cap stored
  /\ streaming' = (inTurn /\ pending \cap stored = {})
  /\ UNCHANGED <<ocVars, drvVars, svcVars, vLive, clicked, sends, chip, stopped, stopVars, unheard>>

(* ---- the rules ---- *)

Quiet ==
  /\ calls = {} /\ unanswered = {} /\ out = <<>> /\ ~rb.on /\ ~missed /\ bus = <<>> /\ pipe = <<>> /\ resendDue = {} /\ (live => ~doneOwed)
  /\ alive => (~running /\ (inbox = <<>> \/ parkedInbox))
  /\ alive \/ ~live

Done == Quiet /\ UNCHANGED vars

\* The steps that send nothing now.
Frame(A) == A /\ UNCHANGED <<nows, cutOwn>>

Untaken ==
  \/ \E m \in Composer : ClientSend(m) \/ ClientNow(m)
  \/ ClientNowWaiting
  \/ \E m \in Agent : AgentSend(m)
  \/ \E r \in Asks : Frame(ClientAnswer(r) \/ AgentAnswer(r) \/ OcAsk(r) \/ OcElsewhereReply(r))
  \/ Frame(Interrupt)
  \/ OcPost \/ Frame(Answered \/ OcWake \/ OcDeliver \/ OcReply)
  \/ \E outcome \in {"succeeded", "failed"} : Frame(OcFinish(outcome))
  \/ Frame(OcDown \/ ServerExited \/ SseDrop)
  \/ Frame(DriverRead \/ \E stop \in BOOLEAN : RbStart(stop) \/ Resync(stop))
  \/ \E w \in {"inbox", "messages"} : Frame(RbRead(w))
  \/ Frame(Relay \/ RelayExited \/ ClientReload) \/ RelayResend \/ Done

Next ==
  \/ Untaken /\ UNCHANGED takeVars
  \/ \E m \in Composer : ClientTakeBack(m) \/ OcTake(m) \/ TakeEnds(m)

Spec == Init /\ [][Next]_vars

\* A parked inbox runs again on a new prompt or a wake, which the driver sends on reading the end
\* of a run that never read its turn; a run going reads it too.
Unparks == wakeHeld \/ out /= <<>> \/ rb.on \/ missed \/ \E i \in 1..Len(pipe) : pipe[i][1] \in {"prompt", "wake"}

OnItsWay(m) ==
  \/ InSeq(<<"prompt", m>>, pipe) \/ InSeq(<<"cancel", m>>, pipe)
  \/ alive /\ InSeq(m, inbox) /\ (running \/ ~parkedInbox \/ Unparks)
  \/ InSeq(<<"echo", m>>, bus) \/ InSeq(<<"declined", m>>, bus)
  \/ m \in resendDue

\* No relaunch: a message is kept once OpenCode reads it, or reported failed when the server's
\* death drops the driver first. A stored echo counts only while OpenCode does not hold the
\* message parked unread. A dead server's inbox stays for a resume to read, which the model
\* leaves out.
Kept(m) ==
  \/ m \notin accepted
  \/ delivered[m] > 0
  \/ OnItsWay(m)
  \/ m \in failed
  \/ m \in stored /\ ~(alive /\ InSeq(m, inbox) /\ parkedInbox /\ ~running /\ ~Unparks)
  \/ m \in Composer /\ chip[m] /= "none"
  \/ m \in held /\ ~Quiet
  \/ ~alive /\ InSeq(m, inbox)

NoLostUserMessage == \A m \in Composer : Kept(m)
NoLostAgentMessage == \A m \in Agent : Kept(m)

\* Once everything is over, OpenCode holds nothing unread, whatever the desktop still shows of it.
NothingParked == (Quiet /\ live /\ alive) => inbox = <<>>

\* What the person takes back is taken back or read, never both: NothingParked has the rest of it.
TakenOrRead == \A m \in Composer : chip[m] = "taken" => delivered[m] = 0

\* No wake runs a message being taken back.
WakeLeavesTaken == ~ranTaken

NoDoubleSend == \A m \in Msgs : delivered[m] <= 1

TurnProgress == Quiet => ~inTurn /\ ~streaming

AskResolution == Quiet => vOpen \subseteq cOpen

\* An ask whose answer was lost shows again with the next read-back.
AskVisible ==
  (out = <<>> /\ ~rb.on /\ ~missed /\ bus = <<>> /\ pipe = <<>>) => cOpen \ unheard \subseteq vOpen

InterruptSafe ==
  (Quiet /\ interrupts > 0 /\ alive) => ~inTurn /\ ~streaming /\ vOpen = {}

\* A stop OpenCode takes while a message sent before it waits to run keeps that message's run from
\* finishing.
InterruptHonored == ~droppedStop

\* A stop is over once everything is: none waits for a later run.
StopSettles == (Quiet /\ live) => ~stopping

\* A turn no stop asked to end ends after the reply to each message its run read, and every reply
\* shows in the end.
ReplyBeforeEnd == ~early /\ ((Quiet /\ live) => replied \subseteq shown)

\* A turn no stop asked to end ends as the run that read its messages did.
EndIsItsRuns == ~misreported

\* With no stop pressed, an end closes something: a turn, an ask shown outside one, or a hand-back.
EndClosesSomething ==
  (interrupts = 0 /\ bus /= <<>> /\ Head(bus) = <<"turnDone">>) => unclosed

\* A send now never cuts the run already answering its message: OpenCode would not run it again.
NowAnswered == ~cutOwn

\* None waits on a withdrawal once everything is over.
NowSettles == (Quiet /\ live) => renow = {} /\ rewith = {}

TypeOK ==
  /\ renow \subseteq undel /\ rewith \subseteq undel /\ nows \in Nat /\ cutOwn \in BOOLEAN
  /\ alive \in BOOLEAN /\ running \in BOOLEAN /\ parkedInbox \in BOOLEAN /\ missed \in BOOLEAN
  /\ Range(inbox) \subseteq Msgs /\ runMsgs \subseteq Msgs /\ turnMsgs \subseteq Msgs
  /\ cOpen \subseteq Asks /\ asked \subseteq Asks /\ pending \subseteq Asks /\ listed \subseteq pending
  /\ vOpen \subseteq Asks /\ stored \subseteq Msgs \cup Asks /\ unheard \subseteq Asks
  /\ accepted \subseteq Msgs /\ failed \subseteq Msgs
  /\ undel \subseteq Msgs /\ heldEcho \subseteq undel
  /\ held \subseteq Agent /\ chip \in [Composer -> {"none", "unechoed", "queued", "returned", "taken"}]
  /\ taking \subseteq undel /\ wakeHeld \in BOOLEAN /\ deletes \subseteq calls /\ calls \subseteq Composer
  /\ answering \subseteq Msgs /\ replied \subseteq Msgs /\ shown \subseteq Msgs
  /\ older \in Nat /\ (alive => older <= Len(out)) /\ folded \in Nat /\ fate \in [Msgs -> Outcomes \cup {"none"}]
  /\ open \in BOOLEAN /\ executing \in BOOLEAN /\ stopping \in BOOLEAN /\ unended \in BOOLEAN
  /\ doneOwed \in BOOLEAN /\ stopCancels \subseteq Msgs /\ woken \subseteq Msgs /\ posted \subseteq Msgs /\ stopTargets \subseteq Msgs
  /\ fails \in Nat /\ losts \in Nat
  /\ unanswered \subseteq Msgs /\ named \subseteq undel \cap Commands
=============================================================================
