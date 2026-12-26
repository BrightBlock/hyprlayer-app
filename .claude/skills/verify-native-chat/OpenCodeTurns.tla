---------------------------- MODULE OpenCodeTurns ----------------------------
(* One composer session on the shared OpenCode 2 server (@opencode/cli 2.4+):
   SessionService::send / respond_permission / interrupt, OpenCodeDriver (send_user_turn's
   echo or held echo, the POSTs it queues in order, interrupt's ask drain, stop and inbox
   cancels) and its filter task over the server's event stream (Core::take: inbox delivered
   and cancelled, a run's start and end, asks; the read-back after a gap in the stream), OpenCode
   itself (its inbox, runs, asks, death), the relay and the forwarder actor, and one desktop's
   session store, which steers a message sent mid-turn. The relay, actor and desktop steps are
   SessionTurns' (claude); SKILL.md maps every action to the code. *)
EXTENDS Integers, Sequences, FiniteSets

CONSTANTS Composer, Agent, Asks,
          MaxInterrupts,
          MaxDrops,      \* events the driver never sees (a stream reconnect, a lagged receiver)
          MaxDowns,      \* the OpenCode server dying
          MaxWakes,      \* runs OpenCode starts on its own: a subagent's result waking the session
          MaxFails,      \* runs that fail
          Refusals,      \* whether a denied ask ends its run, which OpenCode stores no `idle` for
          Reads          \* a read-back's requests: "atomic" (one step), "ordered" (the code: inbox,
                         \* active, messages, each once the last has answered) or "together"

Msgs == Composer \cup Agent

VARIABLES
  \* OpenCode: up, its inbox of undelivered messages, whether a run is going, whether the inbox
  \* waits for a new prompt (a stopped run leaves it parked), the messages the running run read,
  \* open asks, the event stream, and each message's deliveries
  alive, inbox, running, parkedInbox, runMsgs, cOpen, asked, out, drops, downs, wakes, fails,
  delivered,
  \* the message being answered, and the stored messages (a delivered user message, a reply, a
  \* run's `idle`) whose events the driver has not read, kept while a read-back can still come
  answering, log,
  \* the driver: its turn (open, a message of it delivered, a run going, a stop asked, a run it
  \* did not start), its undelivered messages and those
  \* whose echo waits, the asks it holds and has closed, its events out, its POSTs in order, and
  \* the queued events a read-back already covers
  open, deliv, executing, stopping, foreign, undel, heldEcho, pending, closed, bus, pipe,
  older,
  \* a stopped turn's TurnDone held until the stop's withdrawals of held messages come back
  doneOwed, stopCancels,
  \* messages already steered again once after a run ended without reading them, and those whose
  \* prompt OpenCode has answered
  woken, posted,
  \* the messages a stop is withdrawing: those undelivered when it was pressed
  stopTargets,
  \* the read-back going on, what it has read so far, and, after it, the replies and the count of
  \* ends it showed whose events are still to come, the asks older than the last of them, and
  \* whether it left steering parked messages again to those ends, and the turn's messages whose
  \* delivery it was that showed
  rb, replayed, covered, over, owesWake, readIn,
  \* the service and forwarder actor: in_turn, next_turn, the stored rows, the relay's held agent
  \* messages, the ids handed back since the last TurnDone, and the resends due
  live, inTurn, nextTurn, stored, accepted, failed, held, dropped, resendDue,
  \* the desktop
  vLive, streaming, vOpen, clicked, sends, chip, stopped,
  \* the rules' bookkeeping: stops pressed, and the messages a stop was for,
  \* and a turn that ended before a reply it had coming
  interrupts, droppedStop, stopFor, beforeStop, early

ocVars == <<alive, inbox, running, parkedInbox, runMsgs, cOpen, asked, out, drops, downs, wakes, fails,
            delivered, answering, log>>
ocRest == <<alive, inbox, running, parkedInbox, runMsgs, cOpen, asked, drops, downs, wakes, fails,
            delivered, answering, log>>
drvVars == <<open, deliv, executing, stopping, foreign, undel, heldEcho, pending, closed,
             bus, pipe, older, doneOwed, stopCancels, woken, posted, stopTargets, rb, replayed, covered, over, owesWake, readIn>>
svcVars == <<live, inTurn, nextTurn, stored, accepted, failed, held, dropped, resendDue>>
viewVars == <<vLive, streaming, vOpen, clicked, sends, chip, stopped>>
ruleVars == <<interrupts, droppedStop, stopFor, beforeStop, early>>
vars == <<ocVars, drvVars, svcVars, viewVars, ruleVars>>

InSeq(x, s) == \E i \in 1..Len(s) : s[i] = x
Range(s) == {s[i] : i \in 1..Len(s)}
Without(s, x) == SelectSeq(s, LAMBDA y : y /= x)

RECURSIVE SetToSeq(_)
SetToSeq(S) == IF S = {} THEN <<>> ELSE LET x == CHOOSE y \in S : TRUE IN <<x>> \o SetToSeq(S \ {x})

NoRb == [todo |-> {}, left |-> {}, busy |-> FALSE, log |-> <<>>, ends |-> 0, on |-> FALSE]

\* The sequence without its first entry that passes.
RECURSIVE Drop1(_, _)
Drop1(q, T) == IF q = <<>> THEN <<>>
               ELSE IF Head(q) \in T THEN Tail(q) ELSE <<Head(q)>> \o Drop1(Tail(q), T)

Outcomes == {"succeeded", "failed", "interrupted"}
Idles == {<<"idle", o, S>> : o \in Outcomes, S \in SUBSET Asks}

\* The asks older than a run ending now: OpenCode's ids sort by when they were made, an ask's
\* against a run's end. A read-back in one step never needs it.
Older == IF Reads = "atomic" THEN Asks ELSE asked
\* The messages delivered before a run ending now: a delivered message is stored with its event's
\* `created`, and the end carries its own.
Before == IF Reads = "atomic" THEN Msgs ELSE {m \in Msgs : delivered[m] > 0}

\* What OpenCode stores, kept only while a read-back can still read it.
Store(q) == log' = IF drops < MaxDrops \/ InSeq(<<"connected">>, out) \/ rb.on THEN log \o q ELSE <<>>

Closes(S) == SetToSeq({<<"resolved", r>> : r \in S})

Init ==
  /\ alive = TRUE /\ inbox = <<>> /\ running = FALSE /\ parkedInbox = FALSE /\ runMsgs = {}
  /\ cOpen = {} /\ asked = {} /\ out = <<>> /\ drops = 0 /\ downs = 0 /\ wakes = 0 /\ fails = 0
  /\ delivered = [m \in Msgs |-> 0] /\ answering = {} /\ log = <<>>
  /\ open = FALSE /\ deliv = FALSE /\ executing = FALSE /\ stopping = FALSE
  /\ foreign = FALSE /\ undel = {} /\ heldEcho = {} /\ pending = {} /\ closed = {}
  /\ bus = <<>> /\ pipe = <<>> /\ older = 0 /\ doneOwed = FALSE /\ stopCancels = {} /\ woken = {} /\ posted = {} /\ stopTargets = {}
  /\ rb = NoRb /\ replayed = {} /\ covered = 0 /\ over = {} /\ owesWake = FALSE /\ readIn = {} /\ early = FALSE
  /\ live = TRUE /\ inTurn = FALSE /\ nextTurn = FALSE /\ stored = {} /\ accepted = {}
  /\ failed = {} /\ held = {} /\ dropped = {} /\ resendDue = {}
  /\ vLive = TRUE /\ streaming = FALSE /\ vOpen = {} /\ clicked = {}
  /\ sends = [m \in Composer |-> 0] /\ chip = [m \in Composer |-> "none"] /\ stopped = FALSE
  /\ interrupts = 0 /\ droppedStop = FALSE /\ stopFor = {} /\ beforeStop = {}

(* ---- send_user_turn: the echo, or the echo held for the delivery; the prompt POST ---- *)

\* Always Ok. Mid-turn the echo of a message whose sender hears back waits for OpenCode to read
\* it; otherwise it goes out first and opens the turn.
SendServer(m) ==
  /\ live
  \* a stop pressed with no turn open is not this new turn's
  /\ IF open
       THEN /\ heldEcho' = heldEcho \cup {m} /\ UNCHANGED <<bus, open, deliv, stopping>>
       ELSE /\ bus' = Append(bus, <<"echo", m>>) /\ open' = TRUE /\ deliv' = FALSE
            /\ stopping' = FALSE
            /\ UNCHANGED heldEcho
  /\ undel' = undel \cup {m}
  /\ pipe' = Append(pipe, <<"prompt", m>>)
  /\ accepted' = accepted \cup {m}
  \* the code's fresh id per send: nothing said of the last one matches this one
  /\ out' = [i \in 1..Len(out) |->
               IF out[i] \in {<<"cancelled", m>>, <<"delivered", m>>} THEN <<"enqueued", m>> ELSE out[i]]
  /\ log' = Without(log, <<"user", m>>)
  /\ rb' = [rb EXCEPT !.left = @ \ {m}, !.log = Without(@, <<"user", m>>)]
  /\ readIn' = IF open THEN readIn ELSE {}
  /\ woken' = woken \ {m} /\ posted' = posted \ {m} /\ stopTargets' = stopTargets \ {m}

\* The composer steers OpenCode: mid-turn its message goes out at once (`steer_message`) and stays
\* `unechoed` until its echo; a handed-back one is sent again once the view is idle.
ClientSend(m) ==
  /\ m \in Composer /\ vLive /\ sends[m] < 2
  /\ (chip[m] = "none" /\ sends[m] = 0) \/ (chip[m] = "queued" /\ ~streaming)
  /\ SendServer(m)
  /\ sends' = [sends EXCEPT ![m] = @ + 1]
  /\ streaming' = TRUE
  /\ chip' = [chip EXCEPT ![m] = "unechoed"] /\ stopped' = FALSE
  /\ UNCHANGED <<alive, inbox, running, parkedInbox, runMsgs, cOpen, asked, drops, downs, wakes, fails,
                 delivered, answering, executing, foreign, pending, closed, older, doneOwed, stopCancels, replayed, covered, over, owesWake,
                 live, inTurn, nextTurn, stored, failed, held, dropped, resendDue,
                 vLive, vOpen, clicked, ruleVars>>

AgentSend(m) ==
  /\ m \in Agent /\ m \notin accepted
  /\ SendServer(m)
  /\ held' = held \cup {m}
  /\ UNCHANGED <<alive, inbox, running, parkedInbox, runMsgs, cOpen, asked, drops, downs, wakes, fails,
                 delivered, answering, executing, foreign, pending, closed, older, doneOwed, stopCancels, replayed, covered, over, owesWake,
                 live, inTurn, nextTurn, stored, failed, dropped, resendDue, viewVars, ruleVars>>

(* ---- respond_permission and interrupt ---- *)

\* take_ask: an ask the driver holds closes at once; the reply is POSTed either way.
ClientAnswer(r) ==
  /\ r \in vOpen \ clicked /\ live
  /\ clicked' = clicked \cup {r}
  /\ IF r \in pending
       THEN pending' = pending \ {r} /\ closed' = closed \cup {r}
            /\ bus' = Append(bus, <<"resolved", r>>)
       ELSE UNCHANGED <<pending, closed, bus>>
  /\ pipe' = Append(pipe, <<"reply", r>>)
  /\ UNCHANGED <<ocVars, open, deliv, executing, stopping, foreign, undel, heldEcho,
                 older, doneOwed, stopCancels, woken, posted, stopTargets, rb, replayed, covered, over, owesWake, readIn, svcVars, vLive, streaming, vOpen, sends, chip, stopped, ruleVars>>

\* OpenCodeDriver::reply_as: a spawner's answer_prompt / answer_question, or the server's answer
\* to a question relaying a child's ask. Only an ask the driver holds is taken (take_ask) and
\* replied to; any other id does nothing.
AgentAnswer(r) ==
  /\ r \in pending /\ live
  /\ pending' = pending \ {r} /\ closed' = closed \cup {r}
  /\ bus' = Append(bus, <<"resolved", r>>)
  /\ pipe' = Append(pipe, <<"reply", r>>)
  /\ UNCHANGED <<ocVars, open, deliv, executing, stopping, foreign, undel, heldEcho,
                 older, doneOwed, stopCancels, woken, posted, stopTargets, rb, replayed, covered, over, owesWake, readIn, svcVars, vLive, streaming, vOpen,
                 clicked, sends, chip, stopped, ruleVars>>

\* interrupt: every held ask closes withdrawn; a cancel for each undelivered message, then the
\* stop, go out in order behind what is queued. The stop stays asked until a run's end, or the
\* stop finding none, settles it, with or without a turn open.
Interrupt ==
  /\ interrupts < MaxInterrupts /\ live
  /\ interrupts' = interrupts + 1
  /\ bus' = bus \o Closes(pending)
  /\ closed' = closed \cup pending /\ pending' = {}
  /\ stopping' = (stopping \/ open \/ executing \/ undel /= {})
  \* withdrawals first: a run a subagent's result wakes must find none of them parked
  /\ pipe' = pipe \o SetToSeq({<<"cancel", m>> : m \in undel}) \o <<<<"interrupt">>>>
  /\ beforeStop' = accepted
  /\ stopTargets' = stopTargets \cup undel
  /\ stopCancels' = stopCancels \cup heldEcho
  /\ stopped' \in {stopped, TRUE}
  /\ UNCHANGED <<ocVars, open, deliv, executing, foreign, undel, heldEcho, older, doneOwed, woken, posted,
                 rb, replayed, covered, over, owesWake, readIn, svcVars, vLive, streaming, vOpen, clicked, sends, chip, droppedStop, stopFor, early>>

(* ---- OpenCode ---- *)

\* OpenCode handles the driver's POSTs one at a time, in order (`spawn_posts` sends each once
\* the one before is answered). A dead server fails every one.
OcPost ==
  /\ pipe /= <<>>
  /\ LET p == Head(pipe) IN
     /\ pipe' = Tail(pipe)
     /\ IF ~alive
          THEN \* post_failed: a held echo is handed back; an echoed message's turn fails
               /\ IF p[1] = "prompt" /\ live
                    THEN /\ undel' = undel \ {p[2]} /\ heldEcho' = heldEcho \ {p[2]}
                         /\ failed' = failed \cup {p[2]}
                         /\ LET last == open /\ ~deliv /\ (undel \ heldEcho) = {p[2]} IN
                            /\ bus' = IF p[2] \in heldEcho THEN Append(bus, <<"declined", p[2]>>)
                                      ELSE bus \o <<<<"text">>>> \o (IF last THEN <<<<"turnDone">>>> ELSE <<>>)
                            /\ open' = (open /\ ~(last /\ p[2] \notin heldEcho))
                            /\ stopping' = (stopping /\ open')
                    ELSE UNCHANGED <<undel, heldEcho, failed, bus, open, stopping, doneOwed, posted>>
               /\ UNCHANGED <<inbox, running, parkedInbox, runMsgs, cOpen, out, answering, log, stopFor, doneOwed, posted>>
          ELSE /\ UNCHANGED <<failed>>
               /\ CASE p[1] = "prompt" ->
                         \* admitted, it starts a run at once if none is going (the race probe:
                         \* a stop right after the prompt's answer always found the run)
                         /\ inbox' = Append(inbox, p[2]) /\ parkedInbox' = FALSE
                         /\ running' = TRUE /\ runMsgs' = IF running THEN runMsgs ELSE {}
                         /\ out' = out \o <<<<"enqueued", p[2]>>>> \o (IF running THEN <<>> ELSE <<<<"started">>>>)
                         /\ posted' = posted \cup {p[2]}
                         /\ UNCHANGED <<cOpen, undel, heldEcho, bus, open, stopping, answering, log,
                                        stopFor, doneOwed>>
                    [] p[1] = "interrupt" /\ running ->
                         \* the run stops and drops its asks with no reply; the inbox waits parked,
                         \* and the stop is for what it still holds
                         /\ running' = FALSE /\ runMsgs' = {} /\ cOpen' = {} /\ answering' = {}
                         /\ Store(<<<<"idle", "interrupted", Older>>>>)
                         /\ parkedInbox' = (inbox /= <<>>)
                         /\ out' = Append(out, <<"ended", "interrupted", Older, Before>>)
                         /\ stopFor' = Range(inbox) \cap beforeStop
                         /\ UNCHANGED <<inbox, undel, heldEcho, bus, open, stopping, doneOwed, posted>>
                    [] p[1] = "interrupt" ->
                         \* interrupted: false. stop_missed: with no run going and none seen, the
                         \* turn ends now, or once the stop's withdrawals come back
                         /\ LET missed == stopping /\ ~executing
                                 owe == missed /\ (stopCancels \cap undel) /= {}
                             IN
                            /\ bus' = IF missed /\ ~owe THEN Append(bus, <<"turnDone">>) ELSE bus
                            /\ doneOwed' = (doneOwed \/ owe)
                            /\ open' = (open /\ ~missed) /\ stopping' = (stopping /\ ~missed)
                         /\ parkedInbox' = (parkedInbox \/ inbox /= <<>>)
                         /\ stopFor' = Range(inbox) \cap beforeStop
                         /\ UNCHANGED <<inbox, running, runMsgs, cOpen, out, undel, heldEcho, answering, log, posted>>
                    [] p[1] = "cancel" /\ InSeq(p[2], inbox) ->
                         /\ inbox' = Without(inbox, p[2])
                         /\ out' = Append(out, <<"cancelled", p[2]>>)
                         \* withdrawn, it never runs for this stop; a resend is a new message
                         /\ stopFor' = stopFor \ {p[2]}
                         /\ UNCHANGED <<running, parkedInbox, runMsgs, cOpen, undel, heldEcho, bus, open,
                                        stopping, answering, log, doneOwed, posted>>
                    [] p[1] = "wake" /\ InSeq(p[2], inbox) ->
                         \* steering a parked message starts a run for it
                         /\ parkedInbox' = FALSE /\ running' = TRUE
                         /\ runMsgs' = IF running THEN runMsgs ELSE {}
                         /\ out' = IF running THEN out ELSE Append(out, <<"started">>)
                         /\ UNCHANGED <<inbox, cOpen, undel, heldEcho, bus, open, stopping,
                                        answering, log, stopFor, doneOwed, posted>>
                    [] p[1] = "reply" /\ p[2] \in cOpen ->
                         \/ /\ cOpen' = cOpen \ {p[2]}
                            /\ out' = Append(out, <<"replied", p[2]>>)
                            /\ UNCHANGED <<inbox, running, parkedInbox, runMsgs, undel, heldEcho, bus, open,
                                           stopping, answering, log, stopFor, doneOwed, posted>>
                         \/ \* denied: the run ends, interrupted, and nothing stored says so
                            /\ Refusals /\ running
                            /\ running' = FALSE /\ runMsgs' = {} /\ cOpen' = {} /\ answering' = {}
                            /\ parkedInbox' = (inbox /= <<>>) /\ stopFor' = stopFor \ runMsgs
                            /\ out' = out \o <<<<"replied", p[2]>>, <<"ended", "refused", Older, Before>>>>
                            /\ UNCHANGED <<inbox, undel, heldEcho, bus, open, stopping, log, doneOwed, posted>>
                    [] OTHER ->
                         UNCHANGED <<inbox, running, parkedInbox, runMsgs, cOpen, out, undel, heldEcho,
                                     bus, open, stopping, answering, log, stopFor, doneOwed, posted>>
  /\ UNCHANGED <<alive, asked, drops, downs, wakes, fails, delivered, deliv, executing, foreign, pending,
                 closed, older, stopCancels, woken, stopTargets, rb, replayed, covered, over, owesWake, readIn, live, inTurn, nextTurn, stored, accepted, held, dropped, resendDue,
                 viewVars, interrupts, droppedStop, beforeStop, early>>

\* A subagent's result wakes the session with a run no prompt started.
OcWake ==
  /\ alive /\ ~running /\ wakes < MaxWakes
  /\ running' = TRUE /\ runMsgs' = {} /\ wakes' = wakes + 1
  /\ out' = Append(out, <<"started">>)
  /\ UNCHANGED <<alive, inbox, parkedInbox, cOpen, asked, drops, downs, fails, delivered, answering, log,
                 drvVars, svcVars, viewVars, ruleVars>>

\* At a step boundary the run reads the next inbox message, steered in, and answers it. One step
\* moves it from the inbox to the stored messages. A read-back in one step cannot fall between a
\* delivery and its reply, so then the reply comes with it.
OcDeliver ==
  /\ alive /\ running /\ inbox /= <<>> /\ cOpen = {} /\ answering = {}
  /\ LET m == Head(inbox)
         whole == Reads = "atomic"
     IN
     /\ inbox' = Tail(inbox)
     /\ delivered' = [delivered EXCEPT ![m] = @ + 1]
     /\ runMsgs' = runMsgs \cup {m}
     /\ answering' = IF whole THEN {} ELSE {m}
     /\ out' = out \o <<<<"delivered", m>>>> \o (IF whole THEN <<<<"text", m>>>> ELSE <<>>)
     /\ Store(<<<<"user", m>>>> \o (IF whole THEN <<<<"text", m>>>> ELSE <<>>))
  /\ UNCHANGED <<alive, running, parkedInbox, cOpen, asked, drops, downs, wakes, fails, drvVars,
                 svcVars, viewVars, ruleVars>>

OcReply ==
  /\ alive /\ running /\ answering /= {} /\ cOpen = {}
  /\ LET m == CHOOSE x \in answering : TRUE IN
     out' = Append(out, <<"text", m>>) /\ Store(<<<<"text", m>>>>)
  /\ answering' = {}
  /\ UNCHANGED <<alive, inbox, running, parkedInbox, runMsgs, cOpen, asked, drops, downs, wakes, fails,
                 delivered, drvVars, svcVars, viewVars, ruleVars>>

OcAsk(r) ==
  /\ alive /\ running /\ r \notin asked
  /\ asked' = asked \cup {r} /\ cOpen' = cOpen \cup {r}
  /\ out' = Append(out, <<"ask", r>>)
  /\ UNCHANGED <<alive, inbox, running, parkedInbox, runMsgs, drops, downs, wakes, fails, delivered,
                 answering, log, drvVars, svcVars, viewVars, ruleVars>>

\* Another OpenCode client (its TUI or web UI) answers the ask: permission.replied.
OcElsewhereReply(r) ==
  /\ alive /\ r \in cOpen
  /\ cOpen' = cOpen \ {r}
  /\ out' = Append(out, <<"replied", r>>)
  /\ UNCHANGED <<alive, inbox, running, parkedInbox, runMsgs, asked, drops, downs, wakes, fails, delivered,
                 answering, log, drvVars, svcVars, viewVars, ruleVars>>

\* The run ends: it succeeds once the inbox is drained, or fails at any point, dropping its asks;
\* a failed run leaves the rest of the inbox parked.
OcFinish(outcome) ==
  /\ alive /\ running
  /\ outcome = "succeeded" => (inbox = <<>> /\ cOpen = {} /\ answering = {})
  /\ outcome = "failed" => fails < MaxFails
  /\ fails' = fails + (IF outcome = "failed" THEN 1 ELSE 0)
  /\ running' = FALSE /\ runMsgs' = {} /\ cOpen' = {} /\ answering' = {}
  /\ Store(<<<<"idle", outcome, Older>>>>)
  /\ parkedInbox' = (inbox /= <<>>)
  /\ out' = Append(out, <<"ended", outcome, Older, Before>>)
  \* a stop OpenCode took while this run's message waited to run did not stop it
  /\ droppedStop' = (droppedStop \/ (outcome = "succeeded" /\ runMsgs \cap stopFor /= {}))
  /\ stopFor' = stopFor \ runMsgs
  /\ UNCHANGED <<alive, inbox, asked, drops, downs, wakes, delivered, drvVars,
                 svcVars, viewVars, interrupts, beforeStop, early>>

\* The server dies: its runs and its event stream with it. Its durable inbox stays for a resume,
\* which the model leaves out.
OcDown ==
  /\ alive /\ downs < MaxDowns
  /\ alive' = FALSE /\ downs' = downs + 1
  /\ running' = FALSE /\ runMsgs' = {} /\ cOpen' = {} /\ out' = <<>>
  /\ answering' = {} /\ log' = <<>>
  /\ UNCHANGED <<inbox, parkedInbox, asked, drops, wakes, fails, delivered,
                 drvVars, svcVars, viewVars, ruleVars>>

\* watch_exit sees the child gone and every driver on the server sends Exited (crashed).
ServerExited ==
  /\ ~alive /\ live /\ ~InSeq(<<"exited">>, bus)
  /\ bus' = Append(bus, <<"exited">>)
  /\ UNCHANGED <<ocVars, open, deliv, executing, stopping, foreign, undel, heldEcho,
                 pending, closed, pipe, older, doneOwed, stopCancels, woken, posted, stopTargets, rb, replayed, covered, over, owesWake, readIn, svcVars, viewVars, ruleVars>>

\* An event the driver never sees: a reconnect gap, or its broadcast receiver lagging. The new
\* stream starts with server.connected; a lagged receiver's next read is the Lagged error.
SseDrop ==
  /\ out /= <<>> /\ drops < MaxDrops /\ Head(out) /= <<"connected">>
  /\ out' = <<<<"connected">>>> \o Tail(out) /\ drops' = drops + 1
  /\ UNCHANGED <<alive, inbox, running, parkedInbox, runMsgs, cOpen, asked, downs, wakes, fails, delivered,
                 answering, log, drvVars, svcVars, viewVars, ruleVars>>

(* ---- the filter task: Core::take, and the read-back ---- *)

\* The driver's state as one record, so a read-back folds several events into one step. `unshown`
\* are the replies still to come.
D == [open |-> open, deliv |-> deliv, executing |-> executing, stopping |-> stopping,
      foreign |-> foreign, undel |-> undel, heldEcho |-> heldEcho, pending |-> pending,
      closed |-> closed, bus |-> bus, pipe |-> pipe, doneOwed |-> doneOwed,
      stopCancels |-> stopCancels, woken |-> woken, early |-> early, over |-> over, readIn |-> readIn,
      unshown |-> answering \cup {m \in Msgs \ replayed : InSeq(<<"text", m>>, out)}]

Become(d) ==
  /\ open' = d.open /\ deliv' = d.deliv /\ executing' = d.executing /\ stopping' = d.stopping
  /\ foreign' = d.foreign /\ undel' = d.undel /\ heldEcho' = d.heldEcho /\ pending' = d.pending
  /\ closed' = d.closed /\ bus' = d.bus /\ pipe' = d.pipe /\ doneOwed' = d.doneOwed
  /\ stopCancels' = d.stopCancels /\ woken' = d.woken /\ early' = d.early /\ over' = d.over /\ readIn' = d.readIn

Pending(d) == d.stopCancels \cap d.undel /= {}

\* settle_owed: the owed end goes out once the last withdrawal came back.
Settle(d) ==
  IF d.doneOwed /\ ~Pending(d)
    THEN [d EXCEPT !.doneOwed = FALSE, !.bus = Append(@, <<"turnDone">>)] ELSE d

\* finish: a stopped turn's end waits for the stop's withdrawals of its held messages, so each
\* hand-back comes first (the relay resends an agent's at the TurnDone). A run still going goes on
\* outside a turn, and its end closes it.
Finish(d) ==
  [d EXCEPT !.doneOwed = @ \/ Pending(d),
            !.bus = IF Pending(d) THEN @ ELSE Append(@, <<"turnDone">>),
            !.open = FALSE, !.deliv = FALSE, !.stopping = FALSE, !.foreign = d.executing, !.readIn = {}]

Decline(d, S) ==
  [d EXCEPT !.bus = @ \o Closes(d.pending \cap S), !.closed = @ \cup (d.pending \cap S),
            !.pending = @ \ S]

\* wake_parked: unless a stop is withdrawing them (those undelivered when it was pressed), the
\* messages OpenCode holds are steered again once, which starts a run for them: a run that never
\* read them, or one that failed before it did, leaves them parked. One a second run also left
\* unread is withdrawn and handed back, as a stop would, so a failing run is not woken forever.
Wake(d) ==
  LET parked == (d.undel \cap posted) \ stopTargets
      again == parked \ d.woken
      giveUp == parked \cap d.woken
      e == [d EXCEPT !.pipe = @ \o SetToSeq({<<"wake", m>> : m \in again})
                               \o SetToSeq({<<"cancel", m>> : m \in giveUp}),
                     !.woken = @ \cup again,
                     !.stopCancels = @ \cup (giveUp \cap d.heldEcho)]
  \* with no turn left open, a hand-back still needs a TurnDone after it for the relay
  IN [e EXCEPT !.doneOwed = @ \/ (~e.open /\ Pending(e))]

\* execution_end: the run drops the asks the driver holds that are older than its end; the turn ends if this run read one of
\* its messages or a stop was asked, and a run no prompt started closes on its own.
EndRun(d, S) ==
  LET e == Decline([d EXCEPT !.executing = FALSE], S)
      ours == (e.open /\ e.deliv) \/ e.stopping
      cutOff == ours /\ ~e.stopping /\ \E m \in e.unshown \ e.undel : delivered[m] > 0
      f == IF ours \/ (~e.open /\ e.foreign) THEN Finish(e) ELSE e
  IN [f EXCEPT !.foreign = FALSE, !.early = @ \/ cutOff]

\* inbox.delivered: the held echo goes out; a delivery opens the turn if none is open.
Deliver(d, m) ==
  IF m \notin d.undel THEN d
  ELSE Settle([d EXCEPT !.undel = @ \ {m}, !.heldEcho = @ \ {m}, !.stopCancels = @ \ {m},
                        !.bus = IF m \in d.heldEcho THEN Append(@, <<"echo", m>>) ELSE @,
                        !.open = @ \/ ~d.doneOwed, !.deliv = @ \/ ~d.doneOwed])

\* inbox.cancelled: a held one is handed back; the last echoed one of a turn nothing of went to a
\* run ends it, a run going or not.
Cancel(d, m) ==
  IF m \notin d.undel THEN d
  ELSE LET e == [d EXCEPT !.undel = @ \ {m}, !.heldEcho = @ \ {m}, !.stopCancels = @ \ {m}]
           last == d.open /\ ~d.deliv /\ m \notin d.heldEcho /\ (e.undel \ e.heldEcho) = {}
       IN Settle(CASE m \in d.heldEcho -> [e EXCEPT !.bus = Append(@, <<"declined", m>>)]
                   [] last -> [Finish(e) EXCEPT !.foreign = e.foreign \/ e.executing]
                   [] OTHER -> e)

Say(d, m) == [d EXCEPT !.bus = Append(@, <<"text", m>>), !.unshown = @ \ {m}]

DriverRead ==
  /\ out /= <<>> /\ Head(out) /= <<"connected">> /\ ~rb.on
  /\ LET ev == Head(out)
         isOlder == older > 0
         \* an end the read-back showed
         known == ev[1] = "ended" /\ ev[2] /= "refused" /\ ~isOlder /\ covered > 0
         \* an end from before a delivery the read-back showed is another run's
         predates == ev[1] = "ended" /\ ~stopping /\ readIn \ ev[4] /= {}
     IN
     /\ out' = Tail(out)
     /\ older' = IF isOlder THEN older - 1 ELSE 0
     /\ covered' = IF known THEN covered - 1 ELSE covered
     /\ replayed' = IF ev[1] = "text" THEN replayed \ {ev[2]} ELSE replayed
     /\ log' = CASE ev[1] = "delivered" -> Drop1(log, {<<"user", ev[2]>>})
                 [] ev[1] = "text" -> Drop1(log, {ev})
                 [] ev[1] = "ended" /\ ev[2] /= "refused" -> Drop1(log, Idles)
                 [] OTHER -> log
     /\ Become(
          CASE ev[1] = "enqueued" -> D
            [] ev[1] = "started" ->
                 \* the read-back said whether a run is going; and a stop asked as this run started,
                 \* while an earlier one was ending, goes out again
                 IF isOlder THEN D
                 ELSE [D EXCEPT !.executing = TRUE, !.foreign = @ \/ ~open,
                                !.pipe = IF stopping THEN Append(@, <<"interrupt">>) ELSE @]
            [] ev[1] = "delivered" -> IF isOlder THEN D ELSE Deliver(D, ev[2])
            [] ev[1] = "text" ->
                 \* text the read-back replayed is not shown again
                 IF isOlder \/ ev[2] \in replayed THEN D ELSE Say(D, ev[2])
            [] ev[1] = "cancelled" -> IF isOlder THEN D ELSE Cancel(D, ev[2])
            [] ev[1] = "ended" ->
                 CASE isOlder -> D
                   [] known ->
                        \* the turn has ended; a read-back that found a run going left this end to
                        \* steer again what that run never read
                        Decline([(IF owesWake THEN Wake(D) ELSE D)
                                   EXCEPT !.executing = FALSE, !.foreign = FALSE], ev[3])
                   [] predates ->
                        Decline([Wake(D) EXCEPT !.executing = FALSE, !.foreign = FALSE], ev[3])
                   [] OTHER -> EndRun(Wake(D), ev[3])
            [] ev[1] = "ask" ->
                 \* once closed, an ask id never opens again; one queued before a read-back is
                 \* covered by it, which passed on every ask OpenCode still held, and one older than
                 \* an end it showed was dropped by that end
                 IF ev[2] \in pending \cup closed \cup over \/ isOlder THEN D
                 ELSE [D EXCEPT !.pending = @ \cup {ev[2]}, !.bus = Append(@, <<"ask", ev[2]>>)]
            [] ev[1] = "replied" ->
                 IF ev[2] \notin pending THEN D
                 ELSE [D EXCEPT !.pending = @ \ {ev[2]}, !.closed = @ \cup {ev[2]},
                                !.bus = Append(@, <<"resolved", ev[2]>>)])
  /\ UNCHANGED <<alive, inbox, running, parkedInbox, runMsgs, cOpen, asked, drops, downs, wakes, fails,
                 delivered, answering, posted, stopTargets, rb, svcVars, viewVars,
                 owesWake, interrupts, droppedStop, stopFor, beforeStop>>

\* The stored messages the driver was not told of, oldest first, as the events they stand for.
\* A run read back with no turn open goes on outside one, as `started` would have said.
Outside(d) == [d EXCEPT !.foreign = @ \/ ~d.open]

ReadIn(d, m) == IF Reads = "atomic" \/ ~d.deliv \/ m \notin undel THEN d
                ELSE [d EXCEPT !.readIn = @ \cup {m}]

RECURSIVE Fold(_, _)
Fold(d, q) ==
  IF q = <<>> THEN d
  ELSE LET x == Head(q) IN
       Fold(CASE x[1] = "user" -> Outside(ReadIn(Deliver(d, x[2]), x[2]))
              [] x[1] = "text" -> Outside(Say(d, x[2]))
              [] OTHER -> EndRun([d EXCEPT !.over = IF Reads = "atomic" THEN @ ELSE x[3]], x[3]), Tail(q))

RECURSIVE CancelAll(_, _)
CancelAll(d, q) == IF q = <<>> THEN d ELSE CancelAll(Cancel(d, Head(q)), Tail(q))

\* Core::resync over what was read: the stored messages first; then a message that had left the
\* inbox and is not stored was cancelled; then, with no run going, whatever run the driver knew of
\* is over even with no `idle` stored (a denied ask's), unless a message was read after the inbox
\* was, by a run whose events follow. Its open asks come last: one it does not hold is passed on,
\* one it holds that OpenCode dropped closes.
StoredUnread(v) == {m \in undel : InSeq(<<"user", m>>, v.log)}
Quieted(v) == ~v.busy /\ StoredUnread(v) \subseteq v.left

ReadBack(v) ==
  LET read == StoredUnread(v)
      a == CancelAll(Fold(D, v.log), SetToSeq((undel \ read) \cap v.left))
      quiet == Quieted(v)
      w == Wake(a)
      b == IF ~quiet THEN a
           ELSE IF w.executing \/ w.deliv \/ w.stopping \/ w.foreign THEN EndRun(w, Asks) ELSE w
      c == IF v.busy THEN [b EXCEPT !.executing = TRUE, !.foreign = @ \/ ~b.open] ELSE b
      stale == c.pending \ cOpen
      fresh == cOpen \ (c.pending \cup c.closed)
  IN Become([c EXCEPT !.pending = (@ \ stale) \cup fresh, !.closed = @ \cup stale,
                      !.bus = @ \o Closes(stale) \o SetToSeq({<<"ask", r>> : r \in fresh})])

EndsIn(q) == Len(SelectSeq(q, LAMBDA e : e[1] = "ended" /\ e[2] /= "refused"))

\* The filter task reads server.connected (or Lagged) and reads back what OpenCode holds now. What
\* the driver knows of its prompts is noted first: one whose prompt OpenCode has not answered yet
\* is not in its inbox either. The events queued by then are older than every read.
RbStart ==
  /\ out /= <<>> /\ Head(out) = <<"connected">> /\ ~rb.on /\ Reads /= "atomic"
  /\ older' = Len(out) - 1 /\ out' = Tail(out)
  /\ rb' = [NoRb EXCEPT !.on = TRUE, !.todo = {"inbox", "active", "messages"},
                        !.left = undel \cap posted]
  /\ UNCHANGED <<ocRest, open, deliv, executing, stopping, foreign, undel, heldEcho, pending, closed, bus,
                 pipe, doneOwed, stopCancels, woken, posted, stopTargets, replayed, covered, over, owesWake, readIn, svcVars,
                 viewVars, ruleVars>>

RbRead(w) ==
  /\ rb.on /\ alive /\ w \in rb.todo
  /\ Reads = "ordered" => CASE w = "inbox" -> TRUE
                            [] w = "active" -> "inbox" \notin rb.todo
                            [] OTHER -> rb.todo = {"messages"}
  /\ rb' = [rb EXCEPT !.todo = @ \ {w},
                      !.left = IF w = "inbox" THEN @ \ Range(inbox) ELSE @,
                      !.busy = IF w = "active" THEN running ELSE @,
                      !.log = IF w = "messages" THEN log ELSE @,
                      !.ends = IF w = "messages" THEN EndsIn(SubSeq(out, older + 1, Len(out))) ELSE @]
  /\ UNCHANGED <<ocVars, open, deliv, executing, stopping, foreign, undel, heldEcho, pending, closed, bus,
                 pipe, older, doneOwed, stopCancels, woken, posted, stopTargets, replayed, covered, over, owesWake, readIn,
                 svcVars, viewVars, ruleVars>>

ResyncRest == <<alive, inbox, running, parkedInbox, runMsgs, cOpen, asked, drops, downs, wakes, fails,
                delivered, answering, posted, stopTargets, svcVars, viewVars,
                interrupts, droppedStop, stopFor, beforeStop>>

Resync ==
  \/ /\ rb.on /\ alive /\ rb.todo = {}
     /\ ReadBack(rb) /\ rb' = NoRb /\ covered' = rb.ends
     /\ owesWake' = (rb.ends > 0 /\ ~Quieted(rb))
     /\ replayed' = {m \in Msgs : InSeq(<<"text", m>>, rb.log) /\ InSeq(<<"text", m>>, out)}
     /\ log' = IF drops < MaxDrops THEN log ELSE <<>>
     /\ UNCHANGED <<out, older, ResyncRest>>
  \/ /\ Reads = "atomic" /\ out /= <<>> /\ Head(out) = <<"connected">>
     /\ ReadBack([left |-> (undel \cap posted) \ Range(inbox), busy |-> running, log |-> log])
     /\ older' = Len(out) - 1 /\ out' = Tail(out)
     /\ log' = IF drops < MaxDrops THEN log ELSE <<>>
     /\ UNCHANGED <<rb, replayed, covered, owesWake, ResyncRest>>
  \/ \* every read of a dead server fails, which changes nothing
     /\ rb.on /\ ~alive /\ rb' = NoRb
     /\ UNCHANGED <<ocVars, open, deliv, executing, stopping, foreign, undel, heldEcho, pending, closed,
                    bus, pipe, older, doneOwed, stopCancels, woken, posted, stopTargets, replayed,
                    covered, over, owesWake, readIn, svcVars, viewVars, ruleVars>>

(* ---- spawn_relay + ActorState::handle_event (author_for's next_turn), the desktop ---- *)

\* On Exited the relay drops the driver and ends; the desktop clears its working state and its
\* cards and hands back its own unechoed messages, and the relay reports an agent's
\* (held::report_undelivered).
RelayExited ==
  /\ bus /= <<>> /\ Head(bus) = <<"exited">> /\ resendDue = {}
  /\ bus' = <<>>
  /\ live' = FALSE /\ vLive' = FALSE
  /\ inTurn' = FALSE /\ nextTurn' = FALSE /\ streaming' = FALSE /\ vOpen' = {}
  /\ chip' = [m \in Composer |-> IF chip[m] = "unechoed"
                                   THEN IF stopped THEN "returned" ELSE "queued"
                                   ELSE chip[m]]
  /\ failed' = failed \cup held /\ held' = {} /\ dropped' = {}
  /\ UNCHANGED <<ocVars, open, deliv, executing, stopping, foreign, undel, heldEcho,
                 pending, closed, pipe, older, doneOwed, stopCancels, woken, posted, stopTargets, rb, replayed, covered, over, owesWake, readIn, stored, accepted, resendDue, clicked, sends, stopped,
                 ruleVars>>

Relay ==
  /\ bus /= <<>> /\ Head(bus) /= <<"exited">> /\ resendDue = {}
  /\ LET ev == Head(bus)
         back == IF stopped THEN "returned" ELSE "queued"
     IN
     /\ bus' = Tail(bus)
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
     /\ chip' = CASE ev[1] = "echo" /\ ev[2] \in Composer -> [chip EXCEPT ![ev[2]] = "none"]
                 [] ev[1] = "declined" /\ ev[2] \in Composer /\ chip[ev[2]] = "unechoed" ->
                      [chip EXCEPT ![ev[2]] = back]
                 [] OTHER -> chip
     /\ held' = IF ev[1] = "echo" THEN held \ {ev[2]} ELSE held
     /\ dropped' = CASE ev[1] = "declined" -> dropped \cup {ev[2]}
                    [] ev[1] = "turnDone" -> {}
                    [] OTHER -> dropped
     /\ resendDue' = IF ev[1] = "turnDone" THEN dropped \cap held ELSE {}
  /\ UNCHANGED <<ocVars, open, deliv, executing, stopping, foreign, undel, heldEcho,
                 pending, closed, pipe, older, doneOwed, stopCancels, woken, posted, stopTargets, rb, replayed, covered, over, owesWake, readIn, live, accepted, failed, vLive, clicked, sends, stopped,
                 ruleVars>>

\* held::send_again: OpenCode's send never fails.
RelayResend ==
  \E m \in resendDue :
    /\ resendDue' = resendDue \ {m}
    /\ SendServer(m)
    /\ UNCHANGED <<alive, inbox, running, parkedInbox, runMsgs, cOpen, asked, drops, downs, wakes, fails,
                   delivered, answering, executing, foreign, pending, closed, older, doneOwed, stopCancels, replayed, covered, over, owesWake,
                   live, inTurn, nextTurn, stored, failed, held, dropped, viewVars, ruleVars>>

\* The attach's reply says whether the forwarder's turn is open (turn_started_at); the view
\* shows it working unless an ask parks it, as restored_view does.
ClientReload ==
  /\ vLive /\ live
  /\ vOpen' = pending \cap stored
  /\ streaming' = (inTurn /\ pending \cap stored = {})
  /\ UNCHANGED <<ocVars, drvVars, svcVars, vLive, clicked, sends, chip, stopped, ruleVars>>

(* ---- the rules ---- *)

Quiet ==
  /\ out = <<>> /\ ~rb.on /\ bus = <<>> /\ pipe = <<>> /\ resendDue = {} /\ (live => ~doneOwed)
  /\ alive => (~running /\ (inbox = <<>> \/ parkedInbox))
  /\ alive \/ ~live

Done == Quiet /\ UNCHANGED vars

Next ==
  \/ \E m \in Composer : ClientSend(m)
  \/ \E m \in Agent : AgentSend(m)
  \/ \E r \in Asks : ClientAnswer(r) \/ AgentAnswer(r) \/ OcAsk(r) \/ OcElsewhereReply(r)
  \/ Interrupt
  \/ OcPost \/ OcWake \/ OcDeliver \/ OcReply
  \/ \E outcome \in {"succeeded", "failed"} : OcFinish(outcome)
  \/ OcDown \/ ServerExited \/ SseDrop
  \/ DriverRead \/ RbStart \/ Resync
  \/ \E w \in {"inbox", "active", "messages"} : RbRead(w)
  \/ Relay \/ RelayExited \/ RelayResend \/ ClientReload \/ Done

Spec == Init /\ [][Next]_vars

\* A parked inbox runs again on a new prompt or a wake, which the driver sends on reading the end
\* of a run that never read its turn; a run going reads it too.
Unparks == out /= <<>> \/ rb.on \/ \E i \in 1..Len(pipe) : pipe[i][1] \in {"prompt", "wake"}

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

NoDoubleSend == \A m \in Msgs : delivered[m] <= 1

TurnProgress == Quiet => ~inTurn /\ ~streaming

AskResolution == Quiet => vOpen \subseteq cOpen

AskVisible == (out = <<>> /\ ~rb.on /\ bus = <<>> /\ pipe = <<>>) => cOpen \subseteq vOpen

InterruptSafe ==
  (Quiet /\ interrupts > 0 /\ alive) => ~inTurn /\ ~streaming /\ vOpen = {}

\* A stop OpenCode takes while a message sent before it waits to run keeps that message's run from
\* finishing.
InterruptHonored == ~droppedStop

\* A turn no stop asked to end ends after the reply to each message its run read.
ReplyBeforeEnd == ~early

TypeOK ==
  /\ alive \in BOOLEAN /\ running \in BOOLEAN /\ parkedInbox \in BOOLEAN
  /\ Range(inbox) \subseteq Msgs /\ runMsgs \subseteq Msgs
  /\ cOpen \subseteq Asks /\ asked \subseteq Asks /\ pending \subseteq Asks /\ closed \subseteq Asks
  /\ vOpen \subseteq Asks /\ stored \subseteq Msgs \cup Asks
  /\ accepted \subseteq Msgs /\ failed \subseteq Msgs
  /\ undel \subseteq Msgs /\ heldEcho \subseteq undel
  /\ held \subseteq Agent /\ chip \in [Composer -> {"none", "unechoed", "queued", "returned"}]
  /\ answering \subseteq Msgs /\ replayed \subseteq Msgs /\ covered \in Nat
  /\ over \subseteq Asks /\ readIn \subseteq Msgs /\ owesWake \in BOOLEAN
  /\ open \in BOOLEAN /\ deliv \in BOOLEAN /\ executing \in BOOLEAN /\ stopping \in BOOLEAN
  /\ doneOwed \in BOOLEAN /\ stopCancels \subseteq Msgs /\ woken \subseteq Msgs /\ posted \subseteq Msgs /\ stopTargets \subseteq Msgs /\ fails \in Nat
=============================================================================
