---------------------------- MODULE CodexTurns ----------------------------
(* One composer session on codex app-server: SessionService::send / respond_permission /
   interrupt, CodexDriver (send_user_turn, steer, interrupt, the Translator's
   active_turn / requested_turn / steering / pending_approvals, read_and_wait), codex
   itself as JSON-RPC requests in and responses and notifications out, the relay and
   the forwarder actor, and one desktop's session store. The service, relay, actor and
   desktop steps are SessionTurns' (claude); SKILL.md maps every action to the code. *)
EXTENDS Integers, Sequences, FiniteSets

CONSTANTS MaxRestarts,  \* desktop reloads
          Composer, Agent, Asks, MaxProcs, MaxExits, MaxInterrupts,
          MaxOtherTools,  \* results of tool calls that asked nothing, on the root thread
          Commands  \* messages that are `/compact`, which the driver sends as thread/compact/start

Msgs == Composer \cup Agent

VARIABLES
  \* codex app-server: the turn it runs, requests not yet read, accepted steers not yet
  \* committed, open approvals, the message of a turn it accepted and has not begun, whether
  \* that turn is a compaction (codex refuses a steer into one: NonSteerableTurnKind), lines out
  alive, busy, turn, pipe, queue, cOpen, asked, starting, otherTools, noSteer, out,
  \* CodexDriver: Translator.active_turn / requested_turn (0 = none), steering, pending_approvals,
  \* how many turn/starts have no response read (pending_turn_starts), a start answered without
  \* naming its turn and not yet begun (unnamed_turn_started), a stop waiting for turn/started
  \* (deferred_interrupt)
  dActive, dReq, waiting, pending, stdinOpen, bus, dStarts, dUnnamed, dIntr,
  live, procs, exits, inTurn, stored,
  \* the desktop; vSeq is the open permission cards, oldest first
  vLive, streaming, vSeq, clicked, chip, sends,
  held, resent, toldSet,
  accepted, failed, delivered, interrupts, droppedStop,
  \* the relay: messages a harness declined this turn, and held ones it is sending again;
  \* the desktop: set by its Stop until you send again
  dropped, resendDue, stopped,
  \* SessionService::send past require_live and not yet sent: the message and the process it saw
  checking, checkProc,
  restarts

vars == <<alive, busy, turn, pipe, queue, cOpen, asked, starting, otherTools, noSteer, out,
          dActive, dReq, waiting, pending, stdinOpen, bus, dStarts, dUnnamed, dIntr,
          live, procs, exits, inTurn, stored,
          vLive, streaming, vSeq, clicked, chip, sends,
          held, resent, toldSet,
          accepted, failed, delivered, interrupts, droppedStop,
          dropped, resendDue, stopped, checking, checkProc, restarts>>

codexVars == <<alive, busy, turn, pipe, queue, cOpen, asked, starting, otherTools, noSteer, out>>
driverVars == <<dActive, dReq, waiting, pending, stdinOpen, bus, dStarts, dUnnamed, dIntr>>
viewVars == <<vLive, streaming, vSeq, clicked, chip, sends>>
heldVars == <<held, resent, toldSet>>

InSeq(x, s) == \E i \in 1..Len(s) : s[i] = x
Range(s) == {s[i] : i \in 1..Len(s)}
Remove(s, x) == SelectSeq(s, LAMBDA y : y /= x)

RECURSIVE SetToSeq(_)
SetToSeq(S) == IF S = {} THEN <<>> ELSE LET x == CHOOSE y \in S : TRUE IN <<x>> \o SetToSeq(S \ {x})

vOpen == Range(vSeq)

Init ==
  /\ alive = TRUE /\ busy = FALSE /\ turn = 0 /\ pipe = <<>> /\ queue = <<>>
  /\ cOpen = {} /\ asked = {} /\ starting = {} /\ otherTools = 0 /\ noSteer = FALSE /\ out = <<>>
  /\ dActive = 0 /\ dReq = 0 /\ waiting = {} /\ pending = {} /\ stdinOpen = TRUE /\ bus = <<>>
  /\ dStarts = 0 /\ dUnnamed = FALSE /\ dIntr = FALSE
  /\ live = TRUE /\ procs = 1 /\ exits = 0 /\ inTurn = FALSE /\ stored = {}
  /\ vLive = TRUE /\ streaming = FALSE /\ vSeq = <<>> /\ clicked = {}
  /\ chip = [m \in Composer |-> "none"] /\ sends = [m \in Composer |-> 0]
  /\ held = {} /\ resent = {} /\ toldSet \in SUBSET Agent
  /\ accepted = {} /\ failed = {} /\ delivered = [m \in Msgs |-> 0]
  /\ interrupts = 0 /\ droppedStop = FALSE
  /\ dropped = {} /\ resendDue = {} /\ stopped = FALSE /\ checking = {} /\ checkProc = 0 /\ restarts = 0

(* ---- CodexDriver::send_user_turn, steer and write, under the op lock ---- *)

\* write: the line reaches codex while write_loop's receiver lives; a dead process loses it.
WriteOk(line) ==
  /\ stdinOpen
  /\ IF alive THEN pipe' = Append(pipe, line) /\ stdinOpen' = TRUE
              ELSE pipe' = pipe /\ stdinOpen' \in BOOLEAN

Running == IF dActive /= 0 THEN dActive ELSE dReq

\* A turn the driver knows of: steer into it, with the echo held in `steering` until codex
\* commits the message. None: echo now, then turn/start. A `/compact` the driver declines while
\* it knows of a turn (its sender resends it after); otherwise it is sent as a turn/start is.
SendServer(m, result) ==
  IF ~live
    THEN result = "gone" /\ UNCHANGED <<driverVars, pipe>>
  ELSE IF m \in Commands /\ Running /= 0
    THEN /\ result = "ok" /\ bus' = Append(bus, <<"declined", m>>)
         /\ UNCHANGED <<dActive, dReq, waiting, pending, stdinOpen, dStarts, dUnnamed, dIntr, pipe>>
  ELSE IF Running /= 0
    THEN IF stdinOpen
           THEN /\ result = "ok" /\ waiting' = waiting \cup {m}
                /\ WriteOk(<<"steer", m, Running>>)
                /\ UNCHANGED <<dActive, dReq, pending, bus, dStarts, dUnnamed, dIntr>>
           ELSE result = "err" /\ UNCHANGED <<driverVars, pipe>>
  ELSE /\ bus' = Append(bus, <<"echo", m>>)
       /\ dStarts' = dStarts + 1
       /\ IF stdinOpen
            THEN result = "ok" /\ WriteOk(<<"start", m>>)
            ELSE result = "err" /\ UNCHANGED <<pipe, stdinOpen>>
       /\ UNCHANGED <<dActive, dReq, waiting, pending, dUnnamed, dIntr>>

Outcome(m, result, kept) ==
  /\ accepted' = IF result = "ok" THEN accepted \cup {m} ELSE accepted
  /\ failed' = IF result = "err" \/ (result = "gone" /\ ~kept) THEN failed \cup {m} ELSE failed

(* ---- the desktop's sends: deliver_message (direct) and steer_message ---- *)

ClientSend(m) ==
  /\ m \in Composer /\ vLive /\ sends[m] < 2
  /\ \/ chip[m] = "none" /\ sends[m] = 0
     \/ chip[m] = "queued" /\ ~streaming
  /\ LET steer == streaming /\ chip[m] = "none" IN
     \E result \in {"ok", "err", "gone"} :
       /\ SendServer(m, result)
       \* a direct send is kept as unechoed until its echo; session_not_found queues either
       /\ chip' = [chip EXCEPT ![m] = IF result = "ok" /\ steer THEN "delivered"
                                     ELSE IF result = "ok" THEN "unechoed"
                                     ELSE IF result = "gone" THEN "queued"
                                     ELSE "none"]
       /\ Outcome(m, result, TRUE)
       /\ streaming' = (streaming \/ (~steer /\ result = "ok"))
  /\ sends' = [sends EXCEPT ![m] = @ + 1]
  /\ stopped' = FALSE /\ UNCHANGED <<dropped, resendDue, checking, checkProc, restarts>>
  /\ UNCHANGED <<heldVars, alive, busy, turn, queue, cOpen, asked, starting, otherTools, noSteer, out,
                 live, procs, exits, inTurn, stored, vLive, vSeq, clicked, delivered,
                 interrupts, droppedStop>>

\* SessionService::send under the op lock: require_live, then (after the reservation and the
\* archive flag) the held_messages row and send_user_turn on the driver it found. launch_driver
\* takes no op lock, so a resume can come between.
AgentCheck(m) ==
  /\ m \in Agent /\ m \notin accepted \cup failed \cup checking
  /\ IF live
       THEN checking' = checking \cup {m} /\ checkProc' = procs /\ UNCHANGED <<accepted, failed>>
       ELSE failed' = failed \cup {m} /\ UNCHANGED <<checking, checkProc, accepted>>
  /\ UNCHANGED <<codexVars, driverVars, live, procs, exits, inTurn, stored, viewVars,
                 held, resent, toldSet, delivered, interrupts, droppedStop,
                 dropped, resendDue, stopped, restarts>>

\* The driver it found has gone: codex's send_user_turn still returns Ok, and its echo reaches
\* no relay. The relay's report and any relaunch's resend ran before the row existed, so the
\* send settles its own row (recover_late_hold): to the relaunched driver if one is live, as
\* send_again does; else reported when its sender can be told, or kept for the next relaunch.
AgentHold(m) ==
  /\ m \in checking
  /\ checking' = checking \ {m} /\ checkProc' = 0
  /\ IF live /\ procs = checkProc
       THEN \E result \in {"ok", "err", "gone"} :
              /\ SendServer(m, result) /\ Outcome(m, result, FALSE)
              /\ held' = IF result = "ok" THEN held \cup {m} ELSE held
       ELSE IF live
       THEN \E result \in {"ok", "err", "gone"} :
              /\ SendServer(m, result)
              /\ accepted' = accepted \cup {m}
              /\ failed' = IF result /= "ok" /\ m \in toldSet THEN failed \cup {m} ELSE failed
              /\ held' = IF result /= "ok" /\ m \in toldSet THEN held ELSE held \cup {m}
       ELSE /\ accepted' = accepted \cup {m}
            /\ failed' = IF m \in toldSet THEN failed \cup {m} ELSE failed
            /\ held' = IF m \in toldSet THEN held ELSE held \cup {m}
            /\ UNCHANGED <<driverVars, pipe>>
  /\ UNCHANGED <<alive, busy, turn, queue, cOpen, asked, starting, otherTools, noSteer, out, live,
                 procs, exits, inTurn, stored, viewVars, resent, toldSet, delivered,
                 interrupts, droppedStop, dropped, resendDue, stopped, restarts>>

(* ---- respond_permission and interrupt ---- *)

\* respond_permission: an approval the Translator still holds is resolved and replied to;
\* any other id returns Ok and writes nothing.
ClientAnswer(r) ==
  /\ r \in vOpen \ clicked /\ live /\ stdinOpen
  /\ clicked' = clicked \cup {r}
  /\ IF r \in pending
       THEN /\ pending' = pending \ {r} /\ bus' = Append(bus, <<"resolved", r>>)
            /\ WriteOk(<<"answer", r>>)
       ELSE UNCHANGED <<pending, bus, pipe, stdinOpen>>
  /\ UNCHANGED <<heldVars, alive, busy, turn, queue, cOpen, asked, starting, otherTools, noSteer, out,
                 dActive, dReq, waiting, dStarts, dUnnamed, dIntr, live, procs, exits, inTurn, stored, vLive,
                 streaming, vSeq, chip, sends, accepted, failed, delivered, interrupts,
                 droppedStop>>

\* CodexDriver::reply_as: a spawner's answer_prompt / answer_question, or the server's answer to
\* a question relaying a child's ask. Only an approval the Translator still holds is taken,
\* resolved and replied to; any other id does nothing.
AgentAnswer(r) ==
  /\ r \in pending /\ live /\ stdinOpen
  /\ pending' = pending \ {r} /\ bus' = Append(bus, <<"resolved", r>>)
  /\ WriteOk(<<"answer", r>>)
  /\ UNCHANGED <<heldVars, alive, busy, turn, queue, cOpen, asked, starting, otherTools, noSteer, out,
                 dActive, dReq, waiting, dStarts, dUnnamed, dIntr, live, procs, exits, inTurn, stored, vLive,
                 streaming, clicked, vSeq, chip, sends, accepted, failed, delivered, interrupts,
                 droppedStop>>

\* codex runs, or is about to run, a turn.
CodexOwesTurn ==
  alive /\ (busy \/ starting /= {} \/ \E i \in 1..Len(pipe) : pipe[i][1] = "start")

\* CodexDriver::interrupt sends turn/interrupt only for the turn turn/started named. Before
\* that, while a start is unanswered, or answered (naming its turn or, as thread/compact/start's
\* `{}` does, not) and not yet begun, the stop waits (deferred_interrupt); with none of these it
\* returns Ok and sends nothing, though codex may already run (or be about to run) a turn.
Interrupt ==
  /\ interrupts < MaxInterrupts /\ live /\ stdinOpen
  /\ interrupts' = interrupts + 1
  /\ IF dActive /= 0
       THEN WriteOk(<<"interrupt", dActive>>) /\ UNCHANGED <<droppedStop, dIntr>>
     ELSE IF dReq /= 0 \/ dStarts > 0 \/ dUnnamed
       THEN dIntr' = TRUE /\ UNCHANGED <<pipe, stdinOpen, droppedStop>>
     ELSE /\ UNCHANGED <<pipe, stdinOpen, dIntr>>
          /\ droppedStop' = (droppedStop \/ CodexOwesTurn)
  \* the composer's Stop, or another's: an agent's stop_agent, a goal
  /\ stopped' \in {stopped, TRUE} /\ UNCHANGED <<dropped, resendDue, checking, checkProc, restarts>>
  /\ UNCHANGED <<heldVars, alive, busy, turn, queue, cOpen, asked, starting, otherTools, noSteer, out,
                 dActive, dReq, waiting, pending, bus, dStarts, dUnnamed, live, procs, exits,
                 inTurn, stored, viewVars, accepted, failed, delivered>>

(* ---- codex app-server ---- *)

Take(m) == delivered' = [delivered EXCEPT ![m] = @ + 1]

\* codex reads one request. turn/start is answered as codex accepts the turn, before it begins
\* it (turn/started); one read while a turn runs or is about to is refused. thread/compact/start
\* is taken the same way, and its answer names no turn. A steer is
\* accepted only into the running turn it names, and an interrupt only once the turn began:
\* before turn/started codex answers "no active turn to interrupt" and runs the turn.
CodexRead ==
  /\ alive /\ pipe /= <<>>
  /\ LET line == Head(pipe) IN
     /\ pipe' = Tail(pipe)
     /\ noSteer' = IF line[1] = "start" /\ ~busy /\ starting = {}
                   THEN line[2] \in Commands ELSE noSteer
     /\ CASE line[1] = "start" /\ ~busy /\ starting = {} ->
               /\ turn' = turn + 1 /\ Take(line[2]) /\ starting' = {line[2]}
               /\ out' = Append(out, <<"startOk", IF line[2] \in Commands THEN 0 ELSE turn + 1>>)
               /\ UNCHANGED <<busy, queue, cOpen, droppedStop>>
          [] line[1] = "start" ->
               /\ out' = Append(out, <<"startErr", line[2]>>)
               /\ UNCHANGED <<busy, turn, starting, queue, cOpen, delivered, droppedStop>>
          [] line[1] = "steer" /\ busy /\ line[3] = turn /\ ~noSteer ->
               /\ queue' = Append(queue, line[2])
               /\ UNCHANGED <<busy, turn, starting, out, cOpen, delivered, droppedStop>>
          [] line[1] = "steer" ->
               /\ out' = Append(out, <<"steerErr", line[2]>>)
               /\ UNCHANGED <<busy, turn, starting, queue, cOpen, delivered, droppedStop>>
          [] line[1] = "interrupt" /\ busy /\ line[2] = turn ->
               \* codex settles its open approvals itself: turn/completed, then
               \* serverRequest/resolved for each; whether each one's item completes
               \* first (a declined result) is left open
               /\ busy' = FALSE /\ cOpen' = {} /\ queue' = <<>>
               /\ \E settled \in SUBSET cOpen :
                    out' = out \o SetToSeq({<<"toolResult", r>> : r \in settled})
                               \o <<<<"turnCompleted">>>>
                               \o SetToSeq({<<"srvResolved", r>> : r \in cOpen})
               /\ UNCHANGED <<turn, starting, delivered, droppedStop>>
          [] line[1] = "interrupt" ->
               \* refused; a stop for the turn codex is about to begin is lost, and it runs
               /\ droppedStop' = (droppedStop \/ (starting /= {} /\ line[2] = turn))
               /\ UNCHANGED <<busy, turn, starting, queue, cOpen, out, delivered>>
          [] line[1] = "answer" /\ line[2] \in cOpen ->
               /\ cOpen' = cOpen \ {line[2]}
               /\ out' = Append(out, <<"toolResult", line[2]>>)
               /\ UNCHANGED <<busy, turn, starting, queue, delivered, droppedStop>>
          [] line[1] = "answer" ->
               UNCHANGED <<busy, turn, starting, queue, cOpen, out, delivered, droppedStop>>
  /\ UNCHANGED <<heldVars, alive, asked, otherTools, driverVars, live, procs, exits, inTurn,
                 stored, viewVars, accepted, failed, interrupts>>

\* codex begins the turn it accepted: turn/started, then the user message.
CodexBegin ==
  /\ alive /\ starting /= {}
  /\ busy' = TRUE /\ starting' = {}
  /\ out' = out \o <<<<"turnStarted", turn>>, <<"userMsg", CHOOSE m \in starting : TRUE>>>>
  /\ UNCHANGED <<heldVars, alive, turn, pipe, queue, cOpen, asked, otherTools, noSteer, driverVars,
                 live, procs, exits, inTurn, stored, viewVars, accepted, failed, delivered,
                 interrupts, droppedStop>>

CodexAsk(r) ==
  /\ alive /\ busy /\ r \notin asked
  /\ asked' = asked \cup {r} /\ cOpen' = cOpen \cup {r}
  /\ out' = Append(out, <<"ask", r>>)
  /\ UNCHANGED <<heldVars, alive, busy, turn, pipe, queue, starting, otherTools, noSteer, driverVars,
                 live, procs, exits, inTurn, stored, viewVars, accepted, failed, delivered,
                 interrupts, droppedStop>>

\* A Bash call that needed no approval completes while others wait on theirs.
CodexOtherTool ==
  /\ alive /\ busy /\ otherTools < MaxOtherTools
  /\ otherTools' = otherTools + 1
  /\ out' = Append(out, <<"toolResult", "none">>)
  /\ UNCHANGED <<heldVars, alive, busy, turn, pipe, queue, cOpen, asked, starting, noSteer, driverVars,
                 live, procs, exits, inTurn, stored, viewVars, accepted, failed, delivered,
                 interrupts, droppedStop>>

\* A steer is committed at codex's next step: item/completed userMessage with its clientId.
CodexCommitSteer ==
  /\ alive /\ busy /\ queue /= <<>> /\ cOpen = {}
  /\ Take(Head(queue)) /\ queue' = Tail(queue)
  /\ out' = Append(out, <<"userMsg", Head(queue)>>)
  /\ UNCHANGED <<heldVars, alive, busy, turn, pipe, cOpen, asked, starting, otherTools, noSteer,
                 driverVars, live, procs, exits, inTurn, stored, viewVars, accepted, failed,
                 interrupts, droppedStop>>

\* The turn ends; codex drops steers it never committed (the driver's own assumption).
CodexFinish ==
  /\ alive /\ busy /\ cOpen = {}
  /\ busy' = FALSE /\ queue' = <<>> /\ out' = Append(out, <<"turnCompleted">>)
  /\ UNCHANGED <<heldVars, alive, turn, pipe, cOpen, asked, starting, otherTools, noSteer, driverVars,
                 live, procs, exits, inTurn, stored, viewVars, accepted, failed, delivered,
                 interrupts, droppedStop>>

CodexExit ==
  /\ alive /\ exits < MaxExits
  /\ alive' = FALSE /\ busy' = FALSE /\ cOpen' = {} /\ pipe' = <<>> /\ queue' = <<>>
  /\ starting' = {}
  /\ out' = Append(out, <<"eof">>)
  /\ exits' = exits + 1
  /\ UNCHANGED <<heldVars, turn, asked, otherTools, noSteer, driverVars, live, procs, inTurn, stored,
                 viewVars, accepted, failed, delivered, interrupts, droppedStop>>

(* ---- read_and_wait -> route_incoming -> Translator ---- *)

Notices == {"turnStarted", "userMsg", "turnCompleted", "toolResult", "srvResolved"}

DriverRead ==
  /\ out /= <<>>
  /\ LET line == Head(out) IN
     /\ out' = Tail(out)
     /\ CASE line[1] = "startOk" ->
               \* observe_response sets requested_turn from a response that names a turn, in
               \* the order codex wrote the lines
               /\ dReq' = IF line[2] /= 0 THEN line[2] ELSE dReq
               /\ UNCHANGED <<dActive, waiting, pending, bus>>
          [] line[1] = "turnStarted" ->
               dActive' = line[2] /\ UNCHANGED <<dReq, waiting, pending, bus>>
          [] line[1] = "userMsg" ->
               \* item_completed: a steer's echo waits for this commit
               /\ IF line[2] \in waiting
                    THEN waiting' = waiting \ {line[2]} /\ bus' = Append(bus, <<"echo", line[2]>>)
                    ELSE UNCHANGED <<waiting, bus>>
               /\ UNCHANGED <<dActive, dReq, pending>>
          [] line[1] = "steerErr" ->
               \* the steer task: take_steer, then declined_message
               /\ IF line[2] \in waiting
                    THEN waiting' = waiting \ {line[2]} /\ bus' = Append(bus, <<"declined", line[2]>>)
                    ELSE UNCHANGED <<waiting, bus>>
               /\ UNCHANGED <<dActive, dReq, pending>>
          [] line[1] = "startErr" ->
               \* the turn/start task: "Codex request failed", then a failed TurnDone
               bus' = Append(bus, <<"turnDone">>) /\ UNCHANGED <<dActive, dReq, waiting, pending>>
          [] line[1] = "turnCompleted" ->
               \* decline_steers, then TurnDone; both turn ids cleared
               /\ dActive' = 0 /\ dReq' = 0 /\ waiting' = {}
               /\ bus' = bus \o SetToSeq({<<"declined", w>> : w \in waiting}) \o <<<<"turnDone">>>>
               /\ UNCHANGED pending
          [] line[1] = "ask" ->
               pending' = pending \cup {line[2]} /\ bus' = Append(bus, <<"ask", line[2]>>)
               /\ UNCHANGED <<dActive, dReq, waiting>>
          [] line[1] = "srvResolved" ->
               \* settle: an approval still pending closes as declined; an answered one is gone
               /\ IF line[2] \in pending
                    THEN pending' = pending \ {line[2]} /\ bus' = Append(bus, <<"resolved", line[2]>>)
                    ELSE UNCHANGED <<pending, bus>>
               /\ UNCHANGED <<dActive, dReq, waiting>>
          [] line[1] = "toolResult" ->
               bus' = Append(bus, <<"toolResult", line[2]>>) /\ UNCHANGED <<dActive, dReq, waiting, pending>>
          [] line[1] = "eof" ->
               \* replies still pending fail; their tasks' events trail Exited, which ends the relay
               bus' = Append(bus, <<"exited">>) /\ UNCHANGED <<dActive, dReq, waiting, pending>>
     \* observe_response -> turn_start_answered
     /\ dStarts' = IF line[1] \in {"startOk", "startErr"} THEN dStarts - 1 ELSE dStarts
     \* an accepted start that names no turn still begins one: turn/started names it
     /\ dUnnamed' = CASE line[1] = "startOk" /\ line[2] = 0 -> TRUE
                       [] line[1] \in {"turnStarted", "turnCompleted"} -> FALSE
                       [] OTHER -> dUnnamed
     /\ CASE line[1] \in Notices /\ dIntr /\ dActive' /= 0 ->
               \* route_incoming, after a notification: the stop that waited for turn/started
               /\ dIntr' = FALSE
               /\ IF stdinOpen THEN WriteOk(<<"interrupt", dActive'>>) ELSE UNCHANGED <<pipe, stdinOpen>>
          [] line[1] \in {"startOk", "startErr"} /\ dStarts' = 0 /\ dActive = 0 /\ dReq' = 0
                /\ ~dUnnamed' ->
               \* the last answer leaves no turn the driver knows of: the waiting stop is dropped
               dIntr' = FALSE /\ UNCHANGED <<pipe, stdinOpen>>
          [] OTHER -> UNCHANGED <<dIntr, pipe, stdinOpen>>
     /\ droppedStop' = (droppedStop \/ (dIntr /\ ~dIntr' /\ dActive' = 0 /\ CodexOwesTurn))
  /\ UNCHANGED <<heldVars, alive, busy, turn, queue, cOpen, asked, starting, otherTools, noSteer,
                 live, procs, exits, inTurn, stored, viewVars, accepted, failed,
                 delivered, interrupts>>

(* ---- spawn_relay + ActorState::handle_event, and the desktop's applyEvent ---- *)

Relay ==
  /\ bus /= <<>> /\ resendDue = {}
  /\ LET ev == Head(bus)
         back == IF stopped THEN "returned" ELSE "queued"
         handBack(which) == [m \in Composer |-> IF chip[m] \in which THEN back ELSE chip[m]]
     IN
     /\ inTurn' = CASE ev[1] = "echo" -> TRUE
                   [] ev[1] \in {"turnDone", "exited"} -> FALSE
                   [] OTHER -> inTurn
     /\ stored' = IF ev[1] \in {"echo", "ask"} THEN stored \cup {ev[2]} ELSE stored
     /\ live' = IF ev[1] = "exited" THEN FALSE ELSE live
     /\ bus' = IF ev[1] = "exited" THEN <<>> ELSE Tail(bus)
     \* each ask names the call it gates (tool_use_id), so settle_answered_prompt decides
     \* only that call's card; a result for a call that asked nothing decides none
     /\ streaming' = CASE ev[1] \in {"echo", "ask"} -> TRUE
                      [] ev[1] = "toolResult" /\ InSeq(ev[2], vSeq) -> TRUE
                      [] ev[1] \in {"turnDone", "exited"} -> FALSE
                      [] OTHER -> streaming
     /\ vSeq' = CASE ev[1] = "ask" -> Append(vSeq, ev[2])
                 [] ev[1] = "resolved" -> Remove(vSeq, ev[2])
                 [] ev[1] = "toolResult" -> Remove(vSeq, ev[2])
                 [] ev[1] = "exited" -> <<>>
                 [] OTHER -> vSeq
     /\ vLive' = IF ev[1] = "exited" THEN FALSE ELSE vLive
     /\ chip' = CASE ev[1] = "echo" /\ ev[2] \in Composer -> [chip EXCEPT ![ev[2]] = "none"]
                 [] ev[1] = "declined" /\ ev[2] \in Composer /\ chip[ev[2]] \in {"delivered", "unechoed"} ->
                      [chip EXCEPT ![ev[2]] = back]
                 [] ev[1] = "exited" -> handBack({"delivered", "unechoed"})
                 \* a live relaunch follows its exit; a direct send after it may be the resume's own
                 [] ev[1] = "relaunched" -> handBack({"delivered"})
                 [] OTHER -> chip
     /\ held' = CASE ev[1] = "echo" -> held \ {ev[2]}
                 [] ev[1] = "exited" -> held \ toldSet
                 [] OTHER -> held
     /\ failed' = IF ev[1] = "exited" THEN failed \cup (held \cap toldSet) ELSE failed
     \* send_dropped: after the turn's TurnDone reaches the actor, before the next event
     /\ dropped' = CASE ev[1] = "declined" -> dropped \cup {ev[2]}
                    [] ev[1] \in {"turnDone", "exited"} -> {}
                    [] OTHER -> dropped
     /\ resendDue' = IF ev[1] = "turnDone" THEN dropped \cap held ELSE {}
  /\ UNCHANGED <<codexVars, dActive, dReq, waiting, pending, stdinOpen, dStarts, dUnnamed, dIntr,
                 procs, exits, clicked, sends, resent, toldSet, accepted, delivered, interrupts,
                 droppedStop, stopped, checking, checkProc, restarts>>

\* held::send_again: a held message the harness dropped goes out again, to the live driver; one
\* it refuses is reported to a sender who can be told, and otherwise kept for the next relaunch.
RelayResend ==
  \E m \in resendDue :
    /\ resendDue' = resendDue \ {m}
    /\ \E result \in {"ok", "err", "gone"} :
         /\ SendServer(m, result)
         /\ held' = IF result /= "ok" /\ m \in toldSet THEN held \ {m} ELSE held
         /\ failed' = IF result /= "ok" /\ m \in toldSet THEN failed \cup {m} ELSE failed
    /\ UNCHANGED <<alive, busy, turn, queue, cOpen, asked, starting, otherTools, noSteer, out, live, procs,
                   exits, inTurn, stored, viewVars, resent, toldSet, accepted, delivered,
                   interrupts, droppedStop, dropped, stopped, checking, checkProc, restarts>>

\* A tail read: list_turns re-sends the stored asks pending_requests names; settle_unwaited_asks
\* closes the rest.
\* The attach's reply says whether the forwarder's turn is open (turn_started_at); the view
\* shows it working unless an ask parks it, as restored_view does.
ClientReload ==
  /\ vLive /\ live
  /\ vSeq' = SetToSeq(pending \cap stored)
  /\ streaming' = (inTurn /\ pending \cap stored = {})
  /\ UNCHANGED <<heldVars, codexVars, driverVars, live, procs, exits, inTurn, stored,
                 vLive, clicked, chip, sends, accepted, failed, delivered,
                 interrupts, droppedStop>>

\* The app relaunches or the tab reopens, as in SessionTurns: the view refolds and the kept sends come back.
ClientRestart ==
  /\ restarts < MaxRestarts
  /\ restarts' = restarts + 1
  /\ vLive' = live /\ streaming' = (live /\ inTurn)
  /\ vSeq' = IF live THEN SetToSeq(pending \cap stored) ELSE <<>>
  /\ UNCHANGED <<heldVars, codexVars, driverVars, live, procs, exits, inTurn, stored,
                 clicked, chip, sends, accepted, failed, delivered, interrupts, droppedStop,
                 dropped, resendDue, stopped, checking, checkProc>>

\* ResumeSession: thread/resume in a fresh app-server and driver, Relaunched; held::resend
\* sends each held message once to the idle driver, which echoes it and starts a turn.
ClientResume ==
  LET again == held \ resent
      lost == held \cap resent
  IN
  /\ ~vLive /\ ~live /\ procs < MaxProcs
  /\ alive' = TRUE /\ busy' = FALSE /\ queue' = <<>> /\ cOpen' = {} /\ starting' = {}
  /\ pipe' = SetToSeq({<<"start", m>> : m \in again})
  /\ out' = <<>>
  /\ dActive' = 0 /\ dReq' = 0 /\ waiting' = {} /\ pending' = {} /\ stdinOpen' = TRUE
  /\ dStarts' = Cardinality(again) /\ dUnnamed' = FALSE /\ dIntr' = FALSE
  /\ bus' = <<<<"relaunched">>>> \o SetToSeq({<<"echo", m>> : m \in again})
  /\ live' = TRUE /\ procs' = procs + 1 /\ vLive' = TRUE
  /\ held' = again /\ resent' = resent \cup again
  /\ failed' = failed \cup (lost \cap toldSet)
  /\ UNCHANGED <<turn, asked, otherTools, noSteer, exits, inTurn, stored, streaming, vSeq, clicked,
                 chip, sends, toldSet, accepted, delivered, interrupts, droppedStop>>

(* ---- the rules ---- *)

Quiet ==
  /\ out = <<>> /\ bus = <<>> /\ resendDue = {} /\ checking = {}
  /\ alive => (~busy /\ pipe = <<>> /\ queue = <<>> /\ starting = {})

Done == Quiet /\ UNCHANGED vars

\* The steps that leave the relay's resends and the desktop's Stop as they are.
Frame(A) == A /\ UNCHANGED <<dropped, resendDue, stopped, checking, checkProc, restarts>>

Next ==
  \/ \E m \in Composer : ClientSend(m)
  \/ \E m \in Agent : AgentCheck(m) \/ AgentHold(m)
  \/ \E r \in Asks : Frame(ClientAnswer(r) \/ AgentAnswer(r) \/ CodexAsk(r))
  \/ Interrupt
  \/ Frame(CodexRead \/ CodexBegin \/ CodexOtherTool \/ CodexCommitSteer \/ CodexFinish \/ CodexExit)
  \/ Frame(DriverRead \/ ClientReload \/ ClientResume)
  \/ Relay \/ RelayResend \/ ClientRestart \/ Done

Spec == Init /\ [][Next]_vars

OnItsWay(m) ==
  \/ alive /\ (\E i \in 1..Len(pipe) : pipe[i][1] \in {"start", "steer"} /\ pipe[i][2] = m)
  \/ alive /\ InSeq(m, queue)
  \/ InSeq(<<"echo", m>>, bus)

Kept(m) ==
  \/ m \notin accepted
  \/ delivered[m] > 0
  \/ OnItsWay(m)
  \/ m \in Composer /\ chip[m] /= "none"
  \/ m \in failed
  \/ m \in stored
  \/ m \in held /\ ~(Quiet /\ live)

NoLostUserMessage == \A m \in Composer : Kept(m)
NoLostAgentMessage == \A m \in Agent : Kept(m)

NoDoubleSend == \A m \in Msgs : delivered[m] <= 1

\* Once an exited session is quiet, no message whose sender can be told is still held untold.
SenderTold == (Quiet /\ ~live) => held \cap toldSet = {}

TurnProgress ==
  Quiet => /\ ~inTurn /\ ~streaming
           /\ alive => (Running = 0 /\ waiting = {})

AskResolution == Quiet => vOpen \subseteq cOpen

\* While codex waits on an approval and nothing is in flight, the desktop shows it.
AskVisible == (out = <<>> /\ bus = <<>> /\ pipe = <<>>) => cOpen \subseteq vOpen

InterruptSafe ==
  (Quiet /\ interrupts > 0 /\ alive) =>
    /\ ~inTurn /\ ~streaming /\ Running = 0 /\ waiting = {} /\ vOpen = {}

\* An interrupt is never dropped while codex runs, or is about to run, a turn.
InterruptHonored == ~droppedStop

TypeOK ==
  /\ alive \in BOOLEAN /\ busy \in BOOLEAN /\ turn \in Nat /\ noSteer \in BOOLEAN
  /\ cOpen \subseteq Asks /\ asked \subseteq Asks /\ pending \subseteq Asks
  /\ starting \subseteq Msgs /\ dStarts \in Nat /\ dUnnamed \in BOOLEAN /\ dIntr \in BOOLEAN
  /\ waiting \subseteq Msgs /\ vOpen \subseteq Asks /\ stored \subseteq Msgs \cup Asks
  /\ chip \in [Composer -> {"none", "delivered", "unechoed", "queued", "returned"}]
  /\ accepted \subseteq Msgs /\ failed \subseteq Msgs
  /\ held \subseteq Agent /\ resent \subseteq Agent /\ toldSet \subseteq Agent /\ checking \subseteq Agent
=============================================================================
