---------------------------- MODULE SessionTurns ----------------------------
(* One composer session on claude: SessionService::send / respond_permission /
   interrupt, ClaudeDriver's inbox, write_loop and read_and_wait, the relay and
   the forwarder actor, and one desktop's session store. SKILL.md maps every
   action to the code. *)
EXTENDS Integers, Sequences, FiniteSets

CONSTANTS Composer,   \* messages the desktop's composer sends
          Agent,      \* messages an agent (message_agent, a wake) sends
          Asks,       \* permission request ids claude may ask
          MaxProcs,   \* claude processes: the launch plus resumes
          MaxExits,
          MaxInterrupts,
          MaxNows,    \* messages sent now, or waiting ones asked for now
          MaxRestarts, \* desktop reloads
          SelfOpens,   \* claude may open the first turn itself
          MaxMarks,    \* changes to claude's context: calls, growth between them, compactions
          MaxTimeouts  \* get_context_usage requests that time out

Msgs == Composer \cup Agent

VARIABLES
  \* the claude process
  alive, busy, turn, pipe, queue, cOpen, cRun, asked, out,
  \* ClaudeDriver; gone: asks claude withdrew whose tool result has not been read
  dBusy, lifecycle, waiting, pending, stdinOpen, bus, eofSeen, gone,
  \* the waiting message a send now is for, while a command moves to the background
  armed,
  \* SessionRegistry, the relay and the actor
  live, procs, exits, inTurn, stored,
  \* the desktop
  vLive, streaming, vOpen, clicked, chip, sends,
  \* held_messages: agent messages recorded until claude has read them, resent once, and those whose sender is told
  held, resent, toldSet,
  \* bookkeeping
  accepted, failed, delivered, interrupts, droppedStop,
  \* the relay: messages a harness declined this turn, and held ones it is sending again;
  \* the desktop: set by its Stop until you send again
  dropped, resendDue, stopped,
  \* how many times each ask's resolution reached the log
  resolves,
  \* SessionService::send past require_live and not yet sent: the message and the process it saw
  checking, checkProc,
  restarts,
  \* sends now, and whether one cut the turn that was already answering its own message
  nows, cutOwn,
  \* claude's context, as a count of its changes; the actor's ContextMeter: the request in flight
  \* (0 for none), its reply once the driver routed it, outdated, again, whether this process has
  \* made a call, the answer held (0 for none); and the last compaction and call the actor heard
  mark, ctxAsk, ctxReply, ctxOutdated, ctxAgain, ctxCalled, ctxHeld, ctxFloor, ctxHeard, ctxTimeouts

vars == <<alive, busy, turn, pipe, queue, cOpen, cRun, asked, out,
          dBusy, lifecycle, waiting, pending, stdinOpen, bus, eofSeen, gone, armed,
          live, procs, exits, inTurn, stored,
          vLive, streaming, vOpen, clicked, chip, sends,
          held, resent, toldSet,
          accepted, failed, delivered, interrupts, droppedStop,
          dropped, resendDue, stopped, resolves, checking, checkProc, restarts, nows, cutOwn,
          mark, ctxAsk, ctxReply, ctxOutdated, ctxAgain, ctxCalled, ctxHeld, ctxFloor, ctxHeard, ctxTimeouts>>

claudeVars == <<alive, busy, turn, pipe, queue, cOpen, cRun, asked, out>>
driverVars == <<dBusy, lifecycle, waiting, pending, stdinOpen, bus, eofSeen, gone>>
viewVars == <<vLive, streaming, vOpen, clicked, chip, sends>>
heldVars == <<held, resent, toldSet>>
meterVars == <<ctxAsk, ctxReply, ctxOutdated, ctxAgain, ctxCalled, ctxHeld, ctxFloor, ctxHeard, ctxTimeouts>>

InSeq(x, s) == \E i \in 1..Len(s) : s[i] = x

RECURSIVE SetToSeq(_)
SetToSeq(S) == IF S = {} THEN <<>> ELSE LET x == CHOOSE y \in S : TRUE IN <<x>> \o SetToSeq(S \ {x})

Init ==
  /\ alive = TRUE /\ busy = FALSE /\ turn = 0 /\ pipe = <<>> /\ queue = <<>>
  /\ cOpen = {} /\ cRun = {} /\ asked = {} /\ out = <<>>
  /\ dBusy = FALSE /\ lifecycle = "boot" /\ waiting = {} /\ pending = {} /\ stdinOpen = TRUE /\ bus = <<>>
  /\ eofSeen = FALSE /\ gone = {} /\ armed = {} /\ nows = 0 /\ cutOwn = FALSE
  /\ live = TRUE /\ procs = 1 /\ exits = 0 /\ inTurn = FALSE /\ stored = {}
  /\ vLive = TRUE /\ streaming = FALSE /\ vOpen = {} /\ clicked = {}
  /\ chip = [m \in Composer |-> "none"] /\ sends = [m \in Composer |-> 0]
  /\ held = {} /\ resent = {} /\ toldSet \in SUBSET Agent
  /\ accepted = {} /\ failed = {} /\ delivered = [m \in Msgs |-> 0]
  /\ interrupts = 0 /\ droppedStop = FALSE
  /\ dropped = {} /\ resendDue = {} /\ stopped = FALSE /\ resolves = [r \in Asks |-> 0]
  /\ checking = {} /\ checkProc = 0 /\ restarts = 0
  /\ mark = 1 /\ ctxAsk = 0 /\ ctxReply = 0 /\ ctxOutdated = FALSE /\ ctxAgain = FALSE
  /\ ctxCalled = FALSE /\ ctxHeld = 0 /\ ctxFloor = 0 /\ ctxHeard = 0 /\ ctxTimeouts = 0

(* ---- ClaudeDriver::send_user_turn plus write_line, under the op lock ---- *)

\* The inbox holds the echo when it is not idle(). lifecycle is "boot" until claude's first line, and
\* the inbox holds the line too: every waiting message is unwritten then, and none after. It is "yes"
\* from the first lifecycle frame of a message of ours, and "no" while claude has only opened a turn of
\* its own: whether it sends frames is not known yet, so a message goes out and echoes at once.
Idle == ~dBusy /\ waiting = {}

EchoOrHold(m) ==
  IF Idle \/ lifecycle = "no"
    THEN /\ dBusy' = TRUE /\ waiting' = waiting /\ bus' = Append(bus, <<"echo", m>>)
    ELSE /\ dBusy' = dBusy /\ waiting' = waiting \cup {m} /\ bus' = bus

\* Inbox.shown_unread, for the messages the server holds: echoed as they were written, and not read.
ShownUnread == {m \in held \ (waiting \cup dropped) : ~InSeq(<<"read", m>>, bus)}
Reads(S) == SetToSeq({<<"read", m>> : m \in S})

\* write_line succeeds while write_loop's receiver lives; a dead process loses the line.
WriteOk(line) ==
  /\ stdinOpen
  /\ IF alive THEN pipe' = Append(pipe, line) /\ stdinOpen' = TRUE
              ELSE pipe' = pipe /\ stdinOpen' \in BOOLEAN

\* Returns "ok", "err" (stdin closed) or "gone" (no live driver, or its stdout already ended).
SendServer(m, result) ==
  IF ~live \/ eofSeen
    THEN result = "gone" /\ UNCHANGED <<driverVars, pipe>>
  ELSE IF ~Idle /\ lifecycle = "boot"
    THEN result = "ok" /\ EchoOrHold(m)
         /\ UNCHANGED <<pipe, stdinOpen, pending, lifecycle, eofSeen, gone>>
  ELSE IF stdinOpen
    THEN result = "ok" /\ EchoOrHold(m) /\ WriteOk(<<"msg", m>>)
         /\ pending' = pending /\ lifecycle' = lifecycle /\ eofSeen' = eofSeen /\ gone' = gone
  ELSE \* the echo decision runs before the write; Err takes a held echo back
    /\ result = "err"
    /\ IF Idle \/ lifecycle = "no"
         THEN dBusy' = TRUE /\ bus' = Append(bus, <<"echo", m>>)
         ELSE dBusy' = dBusy /\ bus' = bus
    /\ waiting' = waiting /\ pending' = pending /\ stdinOpen' = stdinOpen /\ pipe' = pipe
    /\ lifecycle' = lifecycle /\ eofSeen' = eofSeen /\ gone' = gone

\* ContextMeter::measure, given what the step made of `called`, `asking`, `again` and `held`. The
\* request's line goes behind whatever stdin already holds; a closed stdin asks nothing, and the
\* answer held is let go.
AskContext(called, asking, again, held0) ==
  IF ~called \/ asking /= 0 \/ ~stdinOpen
    THEN /\ UNCHANGED <<pipe, stdinOpen>>
         /\ ctxAsk' = asking /\ ctxAgain' = (again \/ (called /\ asking /= 0))
         /\ ctxHeld' = IF called /\ asking = 0 THEN 0 ELSE held0
    ELSE /\ ctxHeld' = held0
         /\ WriteOk(<<"context", ctxTimeouts' + 1>>)
         /\ ctxAsk' = ctxTimeouts' + 1 /\ ctxAgain' = FALSE

Outcome(m, result, kept) ==
  /\ accepted' = IF result = "ok" THEN accepted \cup {m} ELSE accepted
  /\ failed' = IF result = "err" \/ (result = "gone" /\ ~kept) THEN failed \cup {m} ELSE failed

(* ---- the desktop's sends: deliver_message (direct), hand_over, and send now ---- *)

\* A first send, or a chip handed back on an exit or relaunch, flushed once the view is idle.
\* Both keep a chip until the echo (a direct send's is unechoed, with its optimistic row);
\* session_not_found puts the message back in the queue. Enter waits for an open ask.
ClientSend(m) ==
  /\ m \in Composer /\ vLive /\ sends[m] < 2 /\ vOpen = {}
  /\ \/ chip[m] = "none" /\ sends[m] = 0
     \/ chip[m] = "queued" /\ ~streaming
  /\ LET steer == streaming /\ chip[m] = "none" IN
     \E result \in {"ok", "err", "gone"} :
       /\ SendServer(m, result)
       /\ chip' = [chip EXCEPT ![m] = IF result = "ok" /\ steer THEN "delivered"
                                     ELSE IF result = "ok" THEN "unechoed"
                                     ELSE IF result = "gone" THEN "queued"
                                     ELSE "none"]
       /\ Outcome(m, result, TRUE)
       \* direct: an optimistic row, and the view shows the turn running
       /\ streaming' = (streaming \/ (~steer /\ result = "ok"))
  /\ sends' = [sends EXCEPT ![m] = @ + 1]
  /\ stopped' = FALSE /\ UNCHANGED <<dropped, resendDue, resolves, checking, checkProc, restarts>>
  /\ UNCHANGED <<heldVars, alive, busy, turn, queue, cOpen, cRun, asked, out, live, procs, exits,
                 inTurn, stored, vLive, vOpen, clicked, delivered,
                 interrupts, droppedStop>>

\* Send now: a message claude holds is written first, and then, once no command it would kill is in
\* the foreground, the interrupt naming it (DriverNow). One that opens its own turn needs none.
ClientNow(m) ==
  /\ m \in Composer /\ vLive /\ sends[m] = 0 /\ chip[m] = "none" /\ (streaming \/ vOpen /= {})
  /\ nows < MaxNows /\ nows' = nows + 1
  /\ \E result \in {"ok", "err", "gone"} :
       /\ SendServer(m, result) /\ Outcome(m, result, TRUE)
       /\ chip' = [chip EXCEPT ![m] = CASE result = "ok" -> "delivered" [] result = "gone" -> "queued"
                                        [] OTHER -> "none"]
  /\ armed' = IF m \in accepted' /\ ~Idle THEN {m} ELSE armed
  /\ sends' = [sends EXCEPT ![m] = @ + 1] /\ streaming' = streaming
  /\ stopped' = FALSE /\ UNCHANGED <<dropped, resendDue, resolves, checking, checkProc, restarts, cutOwn>>
  /\ UNCHANGED <<heldVars, alive, busy, turn, queue, cOpen, cRun, asked, out, live, procs, exits,
                 inTurn, stored, vLive, vOpen, clicked, delivered,
                 interrupts, droppedStop>>

\* Send now with an empty box, for one of the messages claude holds.
ClientNowWaiting ==
  /\ vLive /\ live /\ nows < MaxNows /\ nows' = nows + 1
  /\ \E m \in waiting \cap Composer : armed' = {m}
  /\ UNCHANGED <<dropped, resendDue, stopped, resolves, checking, checkProc, restarts, cutOwn>>
  /\ UNCHANGED <<heldVars, claudeVars, driverVars, live, procs, exits, inTurn, stored, viewVars,
                 accepted, failed, delivered, interrupts, droppedStop>>

\* The chip's cancel, or Stop's first step, for a message not yet written: it comes back at once.
ClientWithdraw(m) ==
  /\ m \in waiting \cap Composer /\ lifecycle = "boot" /\ vLive /\ live /\ chip[m] = "delivered"
  /\ waiting' = waiting \ {m} /\ armed' = armed \ {m}
  /\ chip' = [chip EXCEPT ![m] = "returned"]
  /\ UNCHANGED <<heldVars, claudeVars, dBusy, lifecycle, pending, stdinOpen, bus, eofSeen, gone, live,
                 procs, exits, inTurn, stored, vLive, streaming, vOpen, clicked, sends, accepted, failed,
                 delivered, interrupts, droppedStop>>

\* interrupt {send_now, message_uuid}: claude does nothing if it already took the message in.
DriverNow ==
  /\ armed /= {} /\ live /\ lifecycle /= "boot"
  /\ \E m \in armed : WriteOk(<<"now", m>>)
  /\ armed' = {}
  /\ UNCHANGED <<heldVars, alive, busy, turn, queue, cOpen, cRun, asked, out, dBusy, lifecycle, waiting,
                 pending, bus, eofSeen, gone, live, procs, exits, inTurn, stored, viewVars, accepted,
                 failed, delivered, interrupts, droppedStop>>

\* SessionService::send under the op lock: require_live, then the held_messages row and
\* send_user_turn on the driver it found, which it removes again on Err. launch_driver takes no
\* op lock, so a resume can come between; the driver it found then refuses (Inbox.ended).
AgentCheck(m) ==
  /\ m \in Agent /\ m \notin accepted \cup failed \cup checking
  /\ IF live
       THEN checking' = checking \cup {m} /\ checkProc' = procs /\ UNCHANGED <<failed>>
       ELSE failed' = failed \cup {m} /\ UNCHANGED <<checking, checkProc>>
  /\ UNCHANGED <<claudeVars, driverVars, live, procs, exits, inTurn, stored, viewVars,
                 held, resent, toldSet, accepted, delivered, interrupts, droppedStop,
                 dropped, resendDue, stopped, resolves, restarts>>

AgentHold(m) ==
  /\ m \in checking
  /\ checking' = checking \ {m} /\ checkProc' = 0
  /\ IF procs = checkProc
       THEN \E result \in {"ok", "err", "gone"} :
              /\ SendServer(m, result) /\ Outcome(m, result, FALSE)
              /\ held' = IF result = "ok" THEN held \cup {m} ELSE held
       ELSE /\ Outcome(m, "gone", FALSE) /\ UNCHANGED <<driverVars, pipe, held>>
  /\ UNCHANGED <<alive, busy, turn, queue, cOpen, cRun, asked, out, live, procs, exits,
                 inTurn, stored, viewVars, resent, toldSet, delivered, interrupts, droppedStop,
                 dropped, resendDue, stopped, resolves, restarts>>

(* ---- respond_permission and interrupt ---- *)

\* You answer an ask once.
ClientAnswer(r) ==
  /\ r \in vOpen \ clicked /\ live /\ stdinOpen
  /\ clicked' = clicked \cup {r}
  /\ WriteOk(<<"answer", r>>)
  /\ IF r \in pending
       THEN pending' = pending \ {r} /\ bus' = Append(bus, <<"resolved", r>>)
       ELSE pending' = pending /\ bus' = bus
  /\ UNCHANGED <<heldVars, alive, busy, turn, queue, cOpen, cRun, asked, out, dBusy, lifecycle, waiting,
                 eofSeen, gone, live, procs, exits, inTurn, stored, vLive, streaming, vOpen, chip,
                 sends, accepted, failed, delivered, interrupts, droppedStop>>

\* ClaudeDriver::reply_as: a spawner answering this session's ask (answer_prompt,
\* answer_question: prompts.rs) or the server answering the question that relays a child's
\* ask once the child's is settled (notices.rs). It takes the ask only while
\* pending_permissions holds it, emits the resolution, then writes; else it does nothing.
AgentAnswer(r) ==
  /\ r \in pending /\ live /\ stdinOpen
  /\ pending' = pending \ {r} /\ bus' = Append(bus, <<"resolved", r>>)
  /\ WriteOk(<<"answer", r>>)
  /\ UNCHANGED <<heldVars, alive, busy, turn, queue, cOpen, cRun, asked, out, dBusy, lifecycle, waiting,
                 eofSeen, gone, live, procs, exits, inTurn, stored, vLive, streaming, vOpen, clicked,
                 chip, sends, accepted, failed, delivered, interrupts, droppedStop>>

\* SessionService::interrupt from anyone: the composer's stop (which declines a parked ask
\* first), an agent's stop_agent, a goal.
Interrupt ==
  /\ interrupts < MaxInterrupts /\ live /\ stdinOpen
  \* the line carries the messages written before it, which the stop is for
  /\ WriteOk(<<"interrupt", {pipe[i][2] : i \in {j \in 1..Len(pipe) : pipe[j][1] = "msg"}}>>)
  /\ interrupts' = interrupts + 1
  \* Inbox::read_by_stop: a message on show is the turn the stop cuts, read or not. `failed` only
  \* settles it for `Kept`: its sender hears no more than of any cut turn. A notice of hyprlayer's
  \* own has no sender and stays held.
  /\ bus' = bus \o Reads(ShownUnread \cap toldSet) /\ failed' = failed \cup (ShownUnread \cap toldSet)
  \* the composer's Stop, or another's
  /\ stopped' \in {stopped, TRUE} /\ UNCHANGED <<dropped, resendDue, resolves, checking, checkProc, restarts>>
  /\ UNCHANGED <<heldVars, alive, busy, turn, queue, cOpen, cRun, asked, out, dBusy, lifecycle, waiting, eofSeen,
                 gone, pending, live, procs, exits, inTurn, stored, viewVars,
                 accepted, delivered, droppedStop>>

(* ---- claude ---- *)

Take(m) == delivered' = [delivered EXCEPT ![m] = @ + 1]

\* Claude settles an ask without us: control_cancel_request, then the tool's result (an error
\* when it was interrupted or denied), as real claude 2.1.330 writes them.
RECURSIVE Withdraw(_)
Withdraw(S) ==
  IF S = {} THEN <<>>
  ELSE LET r == CHOOSE x \in S : TRUE
       IN <<<<"cancel", r>>, <<"toolResult", r>>>> \o Withdraw(S \ {r})

\* An allowed tool's result, written once the tool has run.
RECURSIVE Results(_)
Results(S) ==
  IF S = {} THEN <<>>
  ELSE LET r == CHOOSE x \in S : TRUE IN <<<<"toolResult", r>>>> \o Results(S \ {r})

ClaudeRead ==
  /\ alive /\ pipe /= <<>> /\ Head(pipe)[1] /= "context"
  /\ LET line == Head(pipe)
         stops == line[1] = "interrupt" \/ (line[1] = "now" /\ InSeq(line[2], queue))
     IN
     /\ pipe' = Tail(pipe)
     /\ cutOwn' = (cutOwn \/ (line[1] = "now" /\ busy /\ stops /\ delivered[line[2]] > 0))
     /\ droppedStop' = (droppedStop \/ (line[1] = "interrupt" /\ ~busy
                          /\ \E j \in 2..Len(pipe) : pipe[j][1] = "msg" /\ pipe[j][2] \in line[2]))
     /\ CASE line[1] = "msg" /\ ~busy ->
               /\ busy' = TRUE /\ turn' = turn + 1 /\ Take(line[2])
               /\ out' = out \o <<<<"started", line[2]>>, <<"init">>>>
               /\ UNCHANGED <<queue, cOpen, cRun>>
          [] line[1] = "msg" ->
               /\ queue' = Append(queue, line[2])
               /\ UNCHANGED <<busy, turn, out, cOpen, cRun, delivered>>
          [] stops /\ busy ->
               \* claude cancels its open asks (control_cancel_request), stops running tools, ends the turn
               /\ busy' = FALSE /\ cOpen' = {} /\ cRun' = {}
               /\ out' = out \o Withdraw(cOpen) \o Results(cRun) \o <<<<"result">>>>
               /\ UNCHANGED <<turn, queue, delivered>>
          [] line[1] \in {"interrupt", "now"} ->
               UNCHANGED <<busy, turn, queue, cOpen, cRun, out, delivered>>
          [] line[1] = "answer" /\ line[2] \in cOpen ->
               \* the tool runs, or is denied: either way its result follows
               /\ cOpen' = cOpen \ {line[2]}
               /\ out' = Append(out, <<"toolResult", line[2]>>)
               /\ UNCHANGED <<busy, turn, queue, cRun, delivered>>
          [] line[1] = "answer" ->
               UNCHANGED <<busy, turn, queue, cOpen, cRun, out, delivered>>
  /\ UNCHANGED <<heldVars, alive, asked, driverVars, live, procs, exits, inTurn, stored,
                 viewVars, accepted, failed, interrupts>>

\* claude answers get_context_usage as it reads it: idle, mid-turn, or while an ask is open.
ClaudeReadContext ==
  /\ alive /\ pipe /= <<>> /\ Head(pipe)[1] = "context"
  /\ pipe' = Tail(pipe) /\ out' = Append(out, <<"context", Head(pipe)[2], mark>>)
  /\ UNCHANGED <<heldVars, alive, busy, turn, queue, cOpen, cRun, asked, driverVars, live, procs,
                 exits, inTurn, stored, viewVars, accepted, failed, delivered,
                 interrupts, droppedStop, mark, meterVars>>

\* claude's context changes mid-turn: a call it reports the usage of, a tool's result or a
\* message it says nothing about, or a compaction.
ClaudeContext(kind) ==
  /\ alive /\ busy /\ mark <= MaxMarks
  /\ mark' = mark + 1
  /\ out' = CASE kind = "usage" -> Append(out, <<"usage", mark + 1>>)
              [] kind = "compact" -> Append(out, <<"compact", mark + 1>>)
              [] OTHER -> out
  /\ UNCHANGED <<heldVars, alive, busy, turn, pipe, queue, cOpen, cRun, asked, driverVars, live,
                 procs, exits, inTurn, stored, viewVars, accepted, failed, delivered,
                 interrupts, droppedStop, meterVars>>

ClaudeAsk(r) ==
  /\ alive /\ busy /\ r \notin asked
  /\ asked' = asked \cup {r} /\ cOpen' = cOpen \cup {r}
  /\ out' = Append(out, <<"ask", r>>)
  /\ UNCHANGED <<heldVars, alive, busy, turn, pipe, queue, cRun, driverVars, live, procs, exits,
                 inTurn, stored, viewVars, accepted, failed, delivered,
                 interrupts, droppedStop>>

\* A message sent mid-turn joins the turn at claude's next step.
ClaudeTakeQueued ==
  /\ alive /\ busy /\ queue /= <<>> /\ cOpen = {} /\ cRun = {}
  /\ Take(Head(queue)) /\ queue' = Tail(queue)
  /\ out' = Append(out, <<"started", Head(queue)>>)
  /\ UNCHANGED <<heldVars, alive, busy, turn, pipe, cOpen, cRun, asked, driverVars, live, procs,
                 exits, inTurn, stored, viewVars, accepted, failed,
                 interrupts, droppedStop>>

\* Remote Control (or a PermissionRequest hook): the ask is answered elsewhere and claude withdraws
\* its can_use_tool. A deny writes the error result with the cancel; an allowed tool runs first.
ClaudeRemoteAnswer(r) ==
  /\ alive /\ r \in cOpen
  /\ cOpen' = cOpen \ {r}
  /\ \/ out' = out \o Withdraw({r}) /\ cRun' = cRun
     \/ out' = Append(out, <<"cancel", r>>) /\ cRun' = cRun \cup {r}
  /\ UNCHANGED <<heldVars, alive, busy, turn, pipe, queue, asked, driverVars, live, procs,
                 exits, inTurn, stored, viewVars, accepted, failed, delivered,
                 interrupts, droppedStop>>

ClaudeToolDone(r) ==
  /\ alive /\ r \in cRun
  /\ cRun' = cRun \ {r}
  /\ out' = Append(out, <<"toolResult", r>>)
  /\ UNCHANGED <<heldVars, alive, busy, turn, pipe, queue, cOpen, asked, driverVars, live, procs,
                 exits, inTurn, stored, viewVars, accepted, failed, delivered,
                 interrupts, droppedStop>>

ClaudeFinish ==
  /\ alive /\ busy /\ cOpen = {} /\ cRun = {}
  /\ busy' = FALSE /\ out' = Append(out, <<"result">>)
  /\ UNCHANGED <<heldVars, alive, turn, pipe, queue, cOpen, cRun, asked, driverVars, live, procs,
                 exits, inTurn, stored, viewVars, accepted, failed, delivered,
                 interrupts, droppedStop>>

\* claude starts a waiting message right after a result.
ClaudeStartQueued ==
  /\ alive /\ ~busy /\ queue /= <<>>
  /\ busy' = TRUE /\ turn' = turn + 1
  /\ Take(Head(queue)) /\ queue' = Tail(queue)
  /\ out' = out \o <<<<"started", Head(queue)>>, <<"init">>>>
  /\ UNCHANGED <<heldVars, alive, pipe, cOpen, cRun, asked, driverVars, live, procs, exits, inTurn,
                 stored, viewVars, accepted, failed, interrupts, droppedStop>>

\* claude opens a turn itself, before it reads anything of ours: background work that ended while no
\* claude ran, or a CLI that greets when it starts. Only as the first turn of all, so a relaunch
\* after an earlier turn that opens with one is not covered.
ClaudeOpensOwn ==
  /\ SelfOpens /\ alive /\ ~busy /\ turn = 0
  /\ busy' = TRUE /\ turn' = 1 /\ out' = Append(out, <<"init">>)
  /\ UNCHANGED <<heldVars, alive, pipe, queue, cOpen, cRun, asked, driverVars, live, procs, exits, inTurn,
                 stored, viewVars, accepted, failed, delivered, interrupts, droppedStop>>

\* A crash, a kill, or the process ending: unread lines and claude's queue die with it.
ClaudeExit ==
  /\ alive /\ exits < MaxExits
  /\ alive' = FALSE /\ busy' = FALSE /\ cOpen' = {} /\ cRun' = {} /\ pipe' = <<>> /\ queue' = <<>>
  /\ out' = Append(out, <<"eof">>)
  /\ exits' = exits + 1
  /\ UNCHANGED <<heldVars, turn, asked, driverVars, live, procs, inTurn, stored, viewVars,
                 accepted, failed, delivered, interrupts, droppedStop>>

(* ---- read_and_wait ---- *)

DriverRead ==
  /\ out /= <<>> /\ Head(out)[1] /= "context"
  /\ LET line == Head(out)
         \* Inbox::read_by: with no frame of ours yet, claude's next output says it read what it was given
         guessed == IF lifecycle = "no" THEN Reads(ShownUnread) ELSE <<>>
     IN
     /\ out' = Tail(out)
     /\ CASE line[1] = "init" ->
               \* a first line that is no frame of ours: claude is up, in a turn it opened itself
               /\ dBusy' = TRUE /\ pending' = pending
               /\ IF lifecycle = "boot"
                    THEN /\ lifecycle' = "no" /\ waiting' = {}
                         /\ bus' = bus \o SetToSeq({<<"echo", w>> : w \in waiting}) \o <<<<"init">>>>
                    ELSE lifecycle' = lifecycle /\ waiting' = waiting
                         /\ bus' = bus \o guessed \o <<<<"init">>>>
          [] line[1] = "started" ->
               \* Inbox::frame: our own message's frame. If claude's first line, Inbox::answers
               \* writes what waited for it.
               /\ dBusy' = TRUE /\ lifecycle' = "yes"
               /\ waiting' = waiting \ {line[2]}
               /\ bus' = bus \o (IF line[2] \in waiting THEN <<<<"echo", line[2]>>>> ELSE <<>>)
                             \o Reads({line[2]} \cap Agent)
               /\ pending' = pending
          [] line[1] = "result" ->
               dBusy' = FALSE /\ bus' = bus \o guessed \o <<<<"turnDone">>>> /\ gone' = {}
               /\ UNCHANGED <<waiting, pending>>
          [] line[1] \in {"usage", "compact"} ->
               bus' = bus \o (IF line[1] = "usage" THEN guessed ELSE <<>>) \o <<line>>
               /\ UNCHANGED <<dBusy, waiting, pending>>
          [] line[1] = "ask" ->
               pending' = pending \cup {line[2]} /\ bus' = bus \o guessed \o <<<<"ask", line[2]>>>>
               /\ UNCHANGED <<dBusy, waiting>>
          [] line[1] = "cancel" ->
               \* ParsedLine::ControlCancel: an ask still in pending_permissions leaves it, resolved
               \* as withdrawn, with no outcome
               /\ pending' = pending \ {line[2]}
               /\ IF line[2] \in pending
                    THEN bus' = Append(bus, <<"resolved", line[2]>>) /\ gone' = gone \cup {line[2]}
                    ELSE bus' = bus /\ gone' = gone
               /\ UNCHANGED <<dBusy, waiting>>
          [] line[1] = "toolResult" ->
               \* withdrawn_outcome: a withdrawn ask's result that shows it ran or was denied is
               \* logged as that outcome after it; a result that shows neither adds no row
               /\ gone' = gone \ {line[2]}
               /\ bus' = IF line[2] \in gone
                          THEN bus \o <<<<"toolResult", line[2]>>, <<"outcome", line[2]>>>>
                          ELSE Append(bus, <<"toolResult", line[2]>>)
               /\ UNCHANGED <<dBusy, waiting, pending>>
          [] line[1] = "eof" ->
               \* read_and_wait marks the inbox ended (send_user_turn refuses from here),
               \* declines every echo still waiting, then broadcasts Exited
               /\ bus' = bus \o SetToSeq({<<"declined", w>> : w \in waiting}) \o <<<<"exited">>>>
               /\ waiting' = {} /\ gone' = {}
               /\ UNCHANGED <<dBusy, pending>>
  /\ Head(out)[1] \notin {"init", "started"} => lifecycle' = lifecycle
  /\ IF Head(out)[1] \in {"init", "started"} /\ lifecycle = "boot" /\ alive
       THEN pipe' = pipe \o SetToSeq({<<"msg", m>> : m \in waiting \ {Head(out)[Len(Head(out))]}})
       ELSE pipe' = pipe
  /\ Head(out)[1] \notin {"cancel", "toolResult", "result", "eof"} => gone' = gone
  /\ eofSeen' = (eofSeen \/ Head(out)[1] = "eof")
  /\ armed' = CASE Head(out)[1] = "started" -> armed \ {Head(out)[2]}
                [] Head(out)[1] \in {"result", "eof"} -> {}
                [] OTHER -> armed
  /\ UNCHANGED <<heldVars, alive, busy, turn, queue, cOpen, cRun, asked, stdinOpen, live,
                 procs, exits, inTurn, stored, viewVars, accepted, failed,
                 delivered, interrupts, droppedStop>>

\* ParsedLine::ControlResponse: the reply goes to its waiter in pending_controls, past the bus;
\* one whose waiter gave up goes nowhere.
DriverReadContext ==
  /\ out /= <<>> /\ Head(out)[1] = "context"
  /\ out' = Tail(out)
  /\ ctxReply' = IF Head(out)[2] = ctxAsk THEN Head(out)[3] ELSE ctxReply
  /\ UNCHANGED <<heldVars, alive, busy, turn, pipe, queue, cOpen, cRun, asked, driverVars, live,
                 procs, exits, inTurn, stored, viewVars, accepted, failed, delivered,
                 interrupts, droppedStop, mark, ctxAsk, ctxOutdated, ctxAgain, ctxCalled, ctxHeld,
                 ctxFloor, ctxHeard, ctxTimeouts>>

(* ---- ContextMeter::settle, in the actor's loop beside its events ---- *)

Settle(held0) ==
  /\ ctxReply' = 0 /\ ctxOutdated' = FALSE
  /\ IF ctxAgain \/ ctxOutdated
       THEN AskContext(ctxCalled, 0, FALSE, held0)
       ELSE ctxHeld' = held0 /\ ctxAsk' = 0 /\ ctxAgain' = FALSE /\ UNCHANGED <<pipe, stdinOpen>>
  /\ UNCHANGED <<heldVars, alive, busy, turn, queue, cOpen, cRun, asked, out, dBusy, lifecycle,
                 waiting, pending, bus, eofSeen, gone, live, procs, exits, inTurn, stored, viewVars,
                 accepted, failed, delivered, interrupts, droppedStop, mark, ctxCalled, ctxFloor,
                 ctxHeard>>

ContextAnswered ==
  /\ ctxReply /= 0
  /\ ctxTimeouts' = ctxTimeouts
  /\ Settle(IF ctxOutdated THEN 0 ELSE ctxReply)

\* An unreadable answer ends the same way.
ContextTimesOut ==
  /\ ctxAsk /= 0 /\ ctxReply = 0 /\ ctxTimeouts < MaxTimeouts
  /\ ctxTimeouts' = ctxTimeouts + 1
  /\ Settle(0)

(* ---- spawn_relay + ActorState::handle_event, and the desktop's applyEvent ----
   One step: the actor's fan-out reaches the desktop in order, and no rule needs the
   desktop to lag the actor (it lags the harness through `out` and `bus`). *)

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
     \* on Exited the relay removes the driver from the registry and ends: later broadcasts reach no one
     /\ live' = IF ev[1] = "exited" THEN FALSE ELSE live
     /\ bus' = IF ev[1] = "exited" THEN <<>> ELSE Tail(bus)
     \* apply_event; on exited, expire_pending_prompts and end_stream; handed_back_by on exited
     \* settle_answered_prompt: a tool's result decides its open card and resumes the turn
     /\ streaming' = CASE ev[1] \in {"echo", "ask"} -> TRUE
                      [] ev[1] = "toolResult" /\ ev[2] \in vOpen -> TRUE
                      [] ev[1] \in {"turnDone", "exited"} -> FALSE
                      [] OTHER -> streaming
     /\ vOpen' = CASE ev[1] = "ask" -> vOpen \cup {ev[2]}
                  [] ev[1] \in {"resolved", "toolResult", "outcome"} -> vOpen \ {ev[2]}
                  [] ev[1] = "exited" -> {}
                  [] OTHER -> vOpen
     /\ vLive' = IF ev[1] = "exited" THEN FALSE ELSE vLive
     /\ chip' = CASE ev[1] = "echo" /\ ev[2] \in Composer -> [chip EXCEPT ![ev[2]] = "none"]
                 [] ev[1] = "declined" /\ ev[2] \in Composer /\ chip[ev[2]] \in {"delivered", "unechoed"} ->
                      [chip EXCEPT ![ev[2]] = back]
                 [] ev[1] = "exited" -> handBack({"delivered", "unechoed"})
                 \* a relaunch hands nothing back: its exit did, and what was sent since is the new process's
                 [] OTHER -> chip
     \* the relay releases a held message once claude has read it; after an exit it tells the senders it
     \* can (the model's exits are all crashes, never a detach) and keeps the rest for the next relaunch
     /\ held' = CASE ev[1] = "read" -> held \ {ev[2]}
                 [] ev[1] = "exited" -> held \ toldSet
                 [] OTHER -> held
     /\ failed' = IF ev[1] = "exited" THEN failed \cup (held \cap toldSet) ELSE failed
     \* send_dropped: after the turn's TurnDone reaches the actor, before the next event
     /\ dropped' = CASE ev[1] = "declined" -> dropped \cup {ev[2]}
                    [] ev[1] \in {"turnDone", "exited"} -> {}
                    [] OTHER -> dropped
     /\ resendDue' = IF ev[1] = "turnDone" THEN dropped \cap held ELSE {}
     /\ resolves' = IF ev[1] = "resolved" THEN [resolves EXCEPT ![ev[2]] = @ + 1] ELSE resolves
     \* ContextMeter: a call and a turn's end ask, a compaction forgets, an exit lets go, of the
     \* answer held too when it owes the next one
     /\ ctxTimeouts' = ctxTimeouts
     /\ ctxCalled' = CASE ev[1] = "usage" -> TRUE
                      [] ev[1] \in {"compact", "exited"} -> FALSE
                      [] OTHER -> ctxCalled
     /\ ctxHeard' = IF ev[1] \in {"usage", "compact"} THEN ev[2] ELSE ctxHeard
     /\ ctxFloor' = IF ev[1] = "compact" THEN ev[2] ELSE ctxFloor
     /\ ctxOutdated' = CASE ev[1] = "compact" -> ctxAsk /= 0
                        [] ev[1] = "exited" -> FALSE
                        [] OTHER -> ctxOutdated
     /\ ctxReply' = IF ev[1] = "exited" THEN 0 ELSE ctxReply
     /\ CASE ev[1] \in {"usage", "turnDone"} -> AskContext(ctxCalled', ctxAsk, ctxAgain, ctxHeld)
          [] ev[1] = "exited" ->
               /\ ctxAsk' = 0 /\ ctxAgain' = FALSE /\ UNCHANGED <<pipe, stdinOpen>>
               /\ ctxHeld' = IF ctxAsk /= 0 THEN 0 ELSE ctxHeld
          [] OTHER ->
               /\ UNCHANGED <<ctxAsk, ctxAgain, pipe, stdinOpen>>
               /\ ctxHeld' = IF ev[1] = "compact" THEN 0 ELSE ctxHeld
  /\ UNCHANGED <<alive, busy, turn, queue, cOpen, cRun, asked, out, mark,
                 dBusy, lifecycle, waiting, pending, eofSeen, gone, procs, exits,
                 clicked, sends, resent, toldSet, accepted, delivered, interrupts, droppedStop,
                 stopped, checking, checkProc, restarts>>

\* held::send_again: a held message the harness dropped goes out again, to the live driver; one
\* it refuses is reported to a sender who can be told, and otherwise kept for the next relaunch.
RelayResend ==
  \E m \in resendDue :
    /\ resendDue' = resendDue \ {m}
    /\ \E result \in {"ok", "err", "gone"} :
         /\ SendServer(m, result)
         /\ held' = IF result /= "ok" /\ m \in toldSet THEN held \ {m} ELSE held
         /\ failed' = IF result /= "ok" /\ m \in toldSet THEN failed \cup {m} ELSE failed
    /\ UNCHANGED <<alive, busy, turn, queue, cOpen, cRun, asked, out, live, procs, exits, inTurn,
                   stored, viewVars, resent, toldSet, accepted, delivered, interrupts,
                   droppedStop, dropped, stopped, resolves, checking, checkProc, restarts>>

\* A tail read refolds the log: list_turns re-sends the stored asks open_request_ids
\* (pending_requests) names, even when their results lie outside the page, and
\* settle_unwaited_asks closes every other one.
\* The attach's reply says whether the forwarder's turn is open (turn_started_at); the view
\* shows it working unless an ask parks it, as restored_view does.
ClientReload ==
  /\ vLive /\ live
  /\ vOpen' = pending \cap stored
  /\ streaming' = (inTurn /\ pending \cap stored = {})
  /\ UNCHANGED <<heldVars, claudeVars, driverVars, live, procs, exits, inTurn, stored,
                 vLive, clicked, chip, sends, accepted, failed, delivered,
                 interrupts, droppedStop>>

\* The app relaunches, or the tab closes and reopens: its view refolds from the log (open asks as
\* in ClientReload; an ended session expires its asks) and reattaches if the session is live.
\* Queued, steered and unechoed sends were kept in native-unsent.json (kept.rs), come back with
\* the fold, and settle_folded hands back those an exit it missed dropped (the Relay's exited
\* step does the same when the exit reaches the reloaded view).
ClientRestart ==
  /\ restarts < MaxRestarts
  /\ restarts' = restarts + 1
  /\ vLive' = live /\ streaming' = (live /\ inTurn)
  /\ vOpen' = IF live THEN pending \cap stored ELSE {}
  /\ UNCHANGED <<heldVars, claudeVars, driverVars, live, procs, exits, inTurn, stored,
                 clicked, chip, sends, accepted, failed, delivered, interrupts, droppedStop,
                 dropped, resendDue, stopped, resolves, checking, checkProc>>

\* ResumeSession on a session with no live harness: launch_driver, a fresh driver, Relaunched.
\* held::resend then sends each held message once to the fresh driver, which is idle: it writes and
\* echoes the first, and holds the rest until claude answers. One already resent is reported lost.
ClientResume ==
  LET again == held \ resent
      lost == held \cap resent
      first == IF again = {} THEN {} ELSE {CHOOSE m \in again : TRUE}
  IN
  /\ ~vLive /\ ~live /\ procs < MaxProcs
  /\ alive' = TRUE /\ busy' = FALSE /\ queue' = <<>> /\ cOpen' = {} /\ cRun' = {}
  /\ pipe' = SetToSeq({<<"msg", m>> : m \in first})
  /\ out' = <<>>
  /\ dBusy' = (again /= {}) /\ lifecycle' = "boot" /\ waiting' = again \ first
  /\ pending' = {} /\ stdinOpen' = TRUE
  /\ eofSeen' = FALSE /\ gone' = {} /\ armed' = {}
  /\ bus' = <<<<"relaunched">>>> \o SetToSeq({<<"echo", m>> : m \in first})
  /\ live' = TRUE /\ procs' = procs + 1 /\ vLive' = TRUE
  /\ held' = again /\ resent' = resent \cup again
  /\ failed' = failed \cup (lost \cap toldSet)
  \* ContextMeter::launched: the answer held stays until the new process's first call
  /\ ctxAsk' = 0 /\ ctxReply' = 0 /\ ctxOutdated' = FALSE /\ ctxAgain' = FALSE /\ ctxCalled' = FALSE
  /\ UNCHANGED <<mark, ctxHeld, ctxFloor, ctxHeard, ctxTimeouts>>
  /\ UNCHANGED <<turn, asked, exits, inTurn, stored, streaming, vOpen, clicked, chip,
                 sends, toldSet, accepted, delivered, interrupts, droppedStop>>

(* ---- the rules ---- *)

\* Nothing left that could still move: no line or event in flight, claude idle or dead.
Quiet ==
  /\ out = <<>> /\ bus = <<>> /\ resendDue = {} /\ checking = {}
  /\ alive => (~busy /\ pipe = <<>> /\ queue = <<>>)

Done == Quiet /\ UNCHANGED vars

\* The steps that send nothing now.
Same(A) == A /\ UNCHANGED <<nows, cutOwn>>
Calm(A) == Same(A /\ UNCHANGED armed)

\* The steps that leave the relay's resends and the desktop's Stop as they are.
Frame(A) == A /\ UNCHANGED <<dropped, resendDue, stopped, resolves, checking, checkProc, restarts>>

\* The steps that leave claude's context and the meter as they are.
Still(A) == A /\ UNCHANGED <<mark, meterVars>>

Next ==
  \/ \E m \in Composer : Still(Calm(ClientSend(m)) \/ ClientNow(m) \/ Same(Frame(ClientWithdraw(m))))
  \/ Still(ClientNowWaiting \/ Same(Frame(DriverNow)))
  \/ \E m \in Agent : Still(Calm(AgentCheck(m) \/ AgentHold(m)))
  \/ \E r \in Asks : Still(Calm(Frame(ClientAnswer(r) \/ AgentAnswer(r) \/ ClaudeAsk(r) \/ ClaudeRemoteAnswer(r) \/ ClaudeToolDone(r))))
  \/ Still(Calm(Interrupt))
  \/ Still(Frame(ClaudeRead) /\ UNCHANGED <<armed, nows>>)
  \/ Still(Calm(Frame(ClaudeTakeQueued \/ ClaudeFinish \/ ClaudeStartQueued \/ ClaudeOpensOwn \/ ClaudeExit)))
  \/ Still(Same(Frame(DriverRead)) \/ Calm(Frame(ClientReload))) \/ Same(Frame(ClientResume))
  \/ \E kind \in {"usage", "grow", "compact"} : Calm(Frame(ClaudeContext(kind)))
  \/ Calm(Frame(ClaudeReadContext \/ DriverReadContext \/ ContextAnswered \/ ContextTimesOut))
  \/ Calm(Relay) \/ Still(Calm(RelayResend \/ ClientRestart)) \/ Done

Spec == Init /\ [][Next]_vars

OnItsWay(m) ==
  \/ alive /\ (InSeq(<<"msg", m>>, pipe) \/ InSeq(m, queue))
  \/ InSeq(<<"echo", m>>, bus)

\* Accepted (send returned Ok) and then: taken in by claude, still on its way, back in the
\* composer's queue, reported failed, or, for the composer's, at least in the transcript. An agent's
\* message counts by its transcript row only where claude opens a turn itself before its first frame of
\* ours, whose output `read_by` takes for a reading.
Kept(m) ==
  \/ m \notin accepted
  \/ delivered[m] > 0
  \/ OnItsWay(m)
  \/ m \in Composer /\ chip[m] /= "none"
  \/ m \in failed
  \/ m \in stored /\ (m \in Composer \/ SelfOpens)
  \* recorded in held_messages for the next relaunch: a live, quiet session has already taken it in
  \/ m \in held /\ ~(Quiet /\ live)

NoLostUserMessage == \A m \in Composer : Kept(m)
NoLostAgentMessage == \A m \in Agent : Kept(m)

NoDoubleSend == \A m \in Msgs : delivered[m] <= 1

\* Once an exited session is quiet, no message whose sender can be told is still held untold.
SenderTold == (Quiet /\ ~live) => held \cap toldSet = {}

TurnProgress ==
  Quiet => /\ ~inTurn /\ ~streaming
           /\ alive => (~dBusy /\ waiting = {})

\* Every ask the desktop shows open is one claude still waits on.
AskResolution == Quiet => vOpen \subseteq cOpen

\* While claude waits on an ask and nothing is in flight, the desktop shows it.
AskVisible == (out = <<>> /\ bus = <<>> /\ pipe = <<>>) => cOpen \subseteq vOpen

\* Once the driver and the relay have caught up, no ask claude stopped waiting on shows open,
\* even while the tool it allowed still runs.
AskClosesOnAnswer == (out = <<>> /\ bus = <<>>) => vOpen \subseteq cOpen

\* An ask's resolution reaches the log once, whoever answered it.
ResolvedOnce == \A r \in Asks : resolves[r] <= 1

\* An interrupt is never handled while idle ahead of a message written before it.
InterruptHonored == ~droppedStop

\* After an interrupt, a live session settles idle: no turn, no held echo, and no ask that would
\* make the composer queue your next message instead of sending it (is_busy).
InterruptSafe ==
  (Quiet /\ interrupts > 0 /\ alive) =>
    /\ ~inTurn /\ ~streaming /\ ~dBusy /\ waiting = {} /\ vOpen = {}

\* A send now never cuts the turn already answering its message: claude would not run it again.
NowAnswered == ~cutOwn

\* While claude boots, only the message it boots for shows as sent before it is read, so claude dying
\* then can lose no other.
OneUnread ==
  lifecycle = "boot" => Cardinality({m \in Msgs : InSeq(<<"msg", m>>, pipe) /\ (m \in stored \/ InSeq(<<"echo", m>>, bus))}) <= 1

\* At most one get_context_usage is on its way, but for one that timed out.
OneContextRead ==
  Cardinality({i \in 1..Len(pipe) : pipe[i][1] = "context"})
    + Cardinality({i \in 1..Len(out) : out[i][1] = "context"}) <= 1 + ctxTimeouts

\* No answer from before a compaction is held after it.
NoStaleContext == ctxHeld = 0 \/ ctxHeld >= ctxFloor

\* An answer older than the last call heard is held only while its replacement is on its way: once
\* that request times out, dies with claude or can't be sent, nothing is.
FailedAskLetsGo == ctxAsk = 0 /\ ctxHeld /= 0 => ctxHeld >= ctxHeard

\* Once nothing is in flight, the meter waits on no answer, and a process that has made a call
\* since it came up or compacted shows its context as it now is, however its last turn ended.
ContextFollows ==
  (Quiet /\ ctxReply = 0) =>
    /\ ctxAsk = 0
    /\ (alive /\ ctxCalled /\ ctxTimeouts = 0) => ctxHeld = mark

TypeOK ==
  /\ armed \subseteq Composer /\ nows \in Nat /\ cutOwn \in BOOLEAN
  /\ alive \in BOOLEAN /\ busy \in BOOLEAN /\ turn \in Nat
  /\ cOpen \subseteq Asks /\ cRun \subseteq Asks /\ asked \subseteq Asks /\ pending \subseteq Asks /\ gone \subseteq Asks
  /\ waiting \subseteq Msgs /\ vOpen \subseteq Asks /\ stored \subseteq Msgs \cup Asks
  /\ chip \in [Composer -> {"none", "delivered", "unechoed", "queued", "returned"}]
  /\ accepted \subseteq Msgs /\ failed \subseteq Msgs
  /\ held \subseteq Agent /\ resent \subseteq Agent /\ toldSet \subseteq Agent /\ checking \subseteq Agent
  /\ mark \in 1..MaxMarks + 1 /\ {ctxHeld, ctxReply, ctxFloor, ctxHeard} \subseteq 0..mark
  /\ ctxAsk \in 0..MaxTimeouts + 1 /\ {ctxOutdated, ctxAgain, ctxCalled} \subseteq BOOLEAN
=============================================================================
