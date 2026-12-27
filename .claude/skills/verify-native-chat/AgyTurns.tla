---------------------------- MODULE AgyTurns ----------------------------
(* One composer session on agy acp (ACP v1 over stdio JSON-RPC):
   SessionService::send / respond_permission / interrupt, AgyDriver
   (send_user_turn, active_prompts queue with per-slot stopped mark,
   held_back, pending_asks, read_and_wait, the owed STOP_NOTE), agy acp itself
   (session/prompt with immediate superseded end_turn replies, -32603 ask-open
   refusal vs generic internal prompt errors, out-of-order refusals after an
   answer or ahead of a cancel, asks, deny-ends-turn, session/cancel, a cut
   prompt left open in its history and carried out by a later one), the
   relay, forwarder actor and the debt stop_note.rs reads from the log and the
   stored Stops, one desktop's session store, and another client that ends or
   restarts the session. The service, relay, actor and desktop steps match
   CodexTurns / SessionTurns. *)
EXTENDS Integers, Sequences, FiniteSets

CONSTANTS MaxRestarts,  \* desktop reloads
          Composer, Agent, Asks,
          OwnCmds,      \* the Composer messages agy runs itself (/compact, /usage)
          MaxProcs, MaxExits, MaxInterrupts,
          MaxOtherTools, MaxPromptErrs

Msgs == Composer \cup Agent
MaxAskResends == 2

VARIABLES
  \* agy acp process: running turn state, current prompt rpc id, stdin pipe,
  \* open permission/question asks, asks already raised, non-asking tools,
  \* generic prompt error budget, stdout lines
  alive, busy, curId, pipe, cOpen, asked, otherTools, promptErrs, out,
  \* AgyDriver: next rpc id, ordered queue of in-flight prompts
  \* <<id, msg, echoed, resends, stopped, covered, carries, unread>>, messages waiting
  \* behind an open ask or an unread note,
  \* open asks the driver tracks, ended flag, stdin open, broadcast event bus,
  \* taken-in messages whose echo waits for the end of the reply agy was writing
  \* and the owed note: 0 none, 1 cut by the server's own stop, 2 stopped (`Debt`)
  dNextId, dActive, dBehind, pending, dEnded, stdinOpen, bus, dOwed, dDebt,
  \* server/relay/actor
  live, procs, exits, inTurn, stored,
  \* the note debt and open turn that stop_note.rs reads from the stored log and session_stops
  sLog,
  \* how agy last ended, and the queued messages whose send waits on the op lock another
  \* client's restart holds
  how, flight,
  \* desktop view
  vLive, streaming, vSeq, clicked, chip, sends,
  \* held agent messages
  held, resent, toldSet,
  \* proof bookkeeping
  accepted, failed, delivered, interrupts, droppedStop,
  \* the request a cut left open in agy's history (as dDebt), whether the running turn would
  \* leave one, notes agy read, and whether a prompt without its note carried one out
  cutOpen, hangs, notes, ranStopped,
  \* the desktop's queue went to an agy another client was ending
  lateFlush,
  \* relay resent-after-decline & desktop Stop
  dropped, resendDue, stopped,
  \* SessionService::send split across require_live
  checking, checkProc,
  restarts

vars == <<alive, busy, curId, pipe, cOpen, asked, otherTools, promptErrs, out,
          dNextId, dActive, dBehind, pending, dEnded, stdinOpen, bus, dOwed, dDebt,
          live, procs, exits, inTurn, stored, sLog, how, flight,
          vLive, streaming, vSeq, clicked, chip, sends,
          held, resent, toldSet,
          accepted, failed, delivered, interrupts, droppedStop,
          cutOpen, hangs, notes, ranStopped, lateFlush,
          dropped, resendDue, stopped, checking, checkProc, restarts>>

agyVars == <<alive, busy, curId, pipe, cOpen, asked, otherTools, promptErrs, out>>
driverVars == <<dNextId, dActive, dBehind, pending, dEnded, stdinOpen, bus, dDebt>>
cutVars == <<cutOpen, hangs, notes, ranStopped>>
otherVars == <<how, flight, lateFlush>>
viewVars == <<vLive, streaming, vSeq, clicked, chip, sends>>
heldVars == <<held, resent, toldSet>>

InSeq(x, s) == \E i \in 1..Len(s) : s[i] = x
Range(s) == {s[i] : i \in 1..Len(s)}
Remove(s, x) == SelectSeq(s, LAMBDA y : y /= x)
RemoveSlotById(s, id) == SelectSeq(s, LAMBDA slot : slot[1] /= id)
FindSlotById(s, id) == SelectSeq(s, LAMBDA slot : slot[1] = id)
UnechoedActive(s) == {s[i][2] : i \in {j \in 1..Len(s) : ~s[j][3]}}
ActiveIds(s) == {s[i][1] : i \in 1..Len(s)}
HasStopped(s) == \E i \in 1..Len(s) : s[i][5]
MarkAllStopped(s) == [i \in 1..Len(s) |-> [s[i] EXCEPT ![5] = TRUE]]
HasUnread(s) == \E i \in 1..Len(s) : s[i][8]
Cover(s) == [i \in 1..Len(s) |-> [s[i] EXCEPT ![6] = @ \/ s[i][5]]]
Max(a, b) == IF a > b THEN a ELSE b

\* Debt::notes: only a person's typed message says a turn the server itself cut was stopped.
Notes(debt, m) == debt = 2 \/ (debt = 1 /\ m \in Composer)

RECURSIVE SetToSeq(_)
SetToSeq(S) == IF S = {} THEN <<>> ELSE LET x == CHOOSE y \in S : TRUE IN <<x>> \o SetToSeq(S \ {x})

vOpen == Range(vSeq)

\* Another client's restart holds the op lock from the kill to the new process's launch.
Moving == ~alive /\ how = "moved"
\* Another client ended or restarts agy, whose exit has not reached the log.
Leaving == ~alive /\ live /\ how \in {"ended", "moved"}
\* route_incoming after kill or kill_detached.
Killed == ~alive /\ how \in {"detached", "ended", "moved"}

Init ==
  /\ alive = TRUE /\ busy = FALSE /\ curId = 0 /\ pipe = <<>>
  /\ cOpen = {} /\ asked = {} /\ otherTools = 0 /\ promptErrs = 0 /\ out = <<>>
  /\ dNextId = 1 /\ dActive = <<>> /\ dBehind = <<>> /\ pending = {}
  /\ dEnded = FALSE /\ stdinOpen = TRUE /\ bus = <<>> /\ dOwed = <<>> /\ dDebt = 0
  /\ sLog = [owed |-> 0, open |-> "none", stopped |-> FALSE, marks |-> {}]
  /\ how = "none" /\ flight = {} /\ lateFlush = FALSE
  /\ cutOpen = 0 /\ hangs = FALSE /\ notes = 0 /\ ranStopped = FALSE
  /\ live = TRUE /\ procs = 1 /\ exits = 0 /\ inTurn = FALSE /\ stored = {}
  /\ vLive = TRUE /\ streaming = FALSE /\ vSeq = <<>> /\ clicked = {}
  /\ chip = [m \in Composer |-> "none"] /\ sends = [m \in Composer |-> 0]
  /\ held = {} /\ resent = {} /\ toldSet \in SUBSET Agent
  /\ accepted = {} /\ failed = {} /\ delivered = [m \in Msgs |-> 0]
  /\ interrupts = 0 /\ droppedStop = FALSE
  /\ dropped = {} /\ resendDue = {} /\ stopped = FALSE /\ checking = {} /\ checkProc = 0 /\ restarts = 0

(* ---- AgyDriver::send_user_turn and write, under the op lock ---- *)

\* The translator's state and the lines one step writes.
St == [next |-> dNextId, active |-> dActive, debt |-> dDebt, bus |-> bus, lines |-> <<>>, left |-> dBehind]

\* Translator::send_prompt: the one place that puts the note ahead of a message.
SendPrompt(st, m, echoed, resends) ==
  LET own == m \in OwnCmds
      uncovered == \E i \in 1..Len(st.active) : st.active[i][5] /\ ~st.active[i][6]
      carries == IF own THEN 0 ELSE IF uncovered THEN 2 ELSE st.debt
      noted == Notes(carries, m)
      before == IF own THEN st.active ELSE Cover(st.active)
  IN [st EXCEPT !.next = @ + 1,
                !.debt = IF own THEN @ ELSE 0,
                !.active = Append(before, <<st.next, m, echoed, resends, FALSE, FALSE, carries, noted>>),
                !.lines = Append(@, <<"prompt", st.next, m, noted>>)]

\* flush_queued_prompts: a message behind an unread note goes on waiting.
RECURSIVE Flush(_)
Flush(st) ==
  IF st.left = <<>> \/ HasUnread(st.active) THEN st
  ELSE LET m == Head(st.left)
           echoed == st.active = <<>>
           base == [st EXCEPT !.left = Tail(@),
                              !.bus = IF echoed THEN Append(@, <<"echo", m>>) ELSE @]
       IN Flush(SendPrompt(base, m, echoed, 0))

FlushWhenClear(st, asks) == IF asks = {} /\ ~HasStopped(st.active) THEN Flush(st) ELSE st

Commit(st) ==
  /\ dNextId' = st.next /\ dActive' = st.active /\ dDebt' = st.debt
  /\ bus' = st.bus /\ dBehind' = st.left
  /\ IF st.lines = <<>> THEN UNCHANGED <<pipe, stdinOpen>>
     ELSE IF alive /\ stdinOpen THEN pipe' = pipe \o st.lines /\ stdinOpen' = TRUE
     ELSE pipe' = pipe /\ stdinOpen' \in (IF stdinOpen THEN BOOLEAN ELSE {FALSE})

\* When the driver already hit EOF (`dEnded`), it refuses with session_not_found ("gone").
\* When an ask is open (`pending /= {}`), hold `m` in `dBehind` (ACP refuses -32603); the same
\* while agy has not shown it read a note, since a refusal would let `m` run ahead of the note,
\* and while another message is held.
\* When idle (`dActive = <<>>`), echo now and send `session/prompt`.
\* When busy with no ask open, send `session/prompt` and hold the echo on the slot
\* until the prior prompt returns (proving agy accepted the steer without -32603).
SendServer(m, result) ==
  IF ~live \/ dEnded
    THEN result = "gone" /\ UNCHANGED <<driverVars, pipe>>
  ELSE IF pending /= {} \/ HasUnread(dActive) \/ dBehind /= <<>>
    THEN /\ result = "ok"
         /\ dBehind' = Append(dBehind, m)
         /\ UNCHANGED <<dNextId, dActive, pending, dEnded, stdinOpen, bus, dDebt, pipe>>
  ELSE IF stdinOpen
    THEN LET idle == dActive = <<>>
             st == [St EXCEPT !.bus = IF idle THEN Append(@, <<"echo", m>>) ELSE @]
         IN /\ result = "ok"
            /\ Commit(SendPrompt(st, m, idle, 0))
            /\ UNCHANGED <<pending, dEnded>>
    ELSE result = "err" /\ UNCHANGED <<driverVars, pipe>>

Outcome(m, result, kept) ==
  /\ accepted' = IF result = "ok" THEN accepted \cup {m} ELSE accepted
  /\ failed' = IF result = "err" \/ (result = "gone" /\ ~kept) THEN failed \cup {m} ELSE failed

(* ---- the desktop's sends: deliver_message (direct) and steer_message ---- *)

ClientSend(m) ==
  /\ m \in Composer /\ vLive /\ sends[m] < 2 /\ ~Moving
  /\ \/ chip[m] = "none" /\ sends[m] = 0
     \/ chip[m] = "queued" /\ ~streaming /\ vSeq = <<>>
  /\ LET steer == streaming /\ chip[m] = "none" IN
     \E result \in {"ok", "err", "gone"} :
       /\ SendServer(m, result)
       /\ chip' = [chip EXCEPT ![m] = IF result = "ok" /\ steer THEN "delivered"
                                     ELSE IF result = "ok" THEN "unechoed"
                                     ELSE IF result = "gone" THEN "queued"
                                     ELSE "none"]
       /\ Outcome(m, result, TRUE)
       /\ streaming' = (streaming \/ (~steer /\ result = "ok"))
       /\ lateFlush' = (lateFlush \/ (chip[m] = "queued" /\ sends[m] = 0 /\ result = "gone" /\ how = "ended"))
  /\ UNCHANGED <<how, flight>>
  /\ sends' = [sends EXCEPT ![m] = @ + 1]
  /\ stopped' = FALSE /\ UNCHANGED <<dropped, resendDue, checking, checkProc, restarts>>
  /\ UNCHANGED <<heldVars, alive, busy, curId, cOpen, asked, otherTools, promptErrs, out,
                 live, procs, exits, inTurn, stored, vLive, vSeq, clicked, delivered,
                 interrupts, droppedStop>>

\* send_message after a Stop agy has not answered: the message waits in the desktop's queue.
ClientQueue(m) ==
  /\ m \in Composer /\ vLive /\ chip[m] = "none" /\ sends[m] = 0
  /\ streaming /\ HasStopped(dActive)
  /\ chip' = [chip EXCEPT ![m] = "queued"] /\ stopped' = FALSE
  /\ UNCHANGED <<agyVars, driverVars, heldVars, otherVars, live, procs, exits, inTurn, stored,
                 vLive, streaming, vSeq, clicked, sends, accepted, failed, delivered,
                 interrupts, droppedStop, dropped, resendDue, checking, checkProc, restarts>>

\* flush_queued_message while another client's restart runs: the send waits on the op lock.
ClientFlushMoving(m) ==
  /\ m \in Composer /\ vLive /\ sends[m] < 2 /\ Moving
  /\ chip[m] = "queued" /\ ~streaming /\ vSeq = <<>>
  /\ chip' = [chip EXCEPT ![m] = "unechoed"] /\ streaming' = TRUE
  /\ sends' = [sends EXCEPT ![m] = @ + 1] /\ flight' = flight \cup {m} /\ stopped' = FALSE
  /\ UNCHANGED <<agyVars, driverVars, heldVars, how, lateFlush, live, procs, exits, inTurn, stored,
                 vLive, vSeq, clicked, accepted, failed, delivered,
                 interrupts, droppedStop, dropped, resendDue, checking, checkProc, restarts>>

\* The restart is over and the waiting send reaches whatever runs now.
Land(m) ==
  /\ m \in flight /\ ~Moving /\ flight' = flight \ {m}
  /\ \E result \in {"ok", "err", "gone"} :
       /\ SendServer(m, result) /\ Outcome(m, result, TRUE)
       /\ chip' = [chip EXCEPT ![m] = IF result = "ok" \/ @ /= "unechoed" THEN @
                                     ELSE IF result = "gone" THEN "queued" ELSE "none"]
  /\ UNCHANGED <<heldVars, alive, busy, curId, cOpen, asked, otherTools, promptErrs, out,
                 how, lateFlush, live, procs, exits, inTurn, stored, vLive, streaming, vSeq,
                 clicked, sends, delivered, interrupts, droppedStop,
                 dropped, resendDue, stopped, checking, checkProc, restarts>>

AgentCheck(m) ==
  /\ ~Moving
  /\ m \in Agent /\ m \notin accepted \cup failed \cup checking
  /\ IF live
       THEN checking' = checking \cup {m} /\ checkProc' = procs /\ UNCHANGED <<accepted, failed>>
       ELSE failed' = failed \cup {m} /\ UNCHANGED <<checking, checkProc, accepted>>
  /\ UNCHANGED <<agyVars, driverVars, live, procs, exits, inTurn, stored, viewVars,
                 held, resent, toldSet, delivered, interrupts, droppedStop,
                 dropped, resendDue, stopped, restarts>>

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
  /\ UNCHANGED <<alive, busy, curId, cOpen, asked, otherTools, promptErrs, out, live,
                 procs, exits, inTurn, stored, viewVars, resent, toldSet, delivered,
                 interrupts, droppedStop, dropped, resendDue, stopped, restarts>>

(* ---- respond_permission (allow or deny) and interrupt ---- *)

\* Flush queued-behind-ask messages once the last pending ask is answered.
\* Because pipe is FIFO, `answer(r, allow)` precedes these prompts, so agy closes `r`
\* before reading them. If `dActive` is empty we echo now; otherwise we hold echo on the slot.
AnswerAsk(r, allow) ==
  /\ r \in pending
  /\ pending' = pending \ {r}
  /\ Commit(FlushWhenClear([St EXCEPT !.bus = Append(@, <<"resolved", r>>),
                                      !.lines = <<<<"answer", r, allow>>>>],
                           pending \ {r}))

ClientAnswer(r) ==
  /\ r \in vOpen \ clicked /\ live /\ stdinOpen /\ ~dEnded
  /\ clicked' = clicked \cup {r}
  /\ \E allow \in {TRUE, FALSE} :
       IF r \in pending
         THEN AnswerAsk(r, allow)
         ELSE UNCHANGED <<dNextId, dActive, dBehind, pending, bus, dDebt, pipe, stdinOpen>>
  /\ UNCHANGED <<heldVars, alive, busy, curId, cOpen, asked, otherTools, promptErrs, out,
                 dEnded, live, procs, exits, inTurn, stored, vLive,
                 streaming, vSeq, chip, sends, accepted, failed, delivered, interrupts,
                 droppedStop>>

AgentAnswer(r) ==
  /\ r \in pending /\ live /\ stdinOpen /\ ~dEnded
  /\ \E allow \in {TRUE, FALSE} : AnswerAsk(r, allow)
  /\ UNCHANGED <<heldVars, alive, busy, curId, cOpen, asked, otherTools, promptErrs, out,
                 dEnded, live, procs, exits, inTurn, stored, vLive,
                 streaming, clicked, vSeq, chip, sends, accepted, failed, delivered, interrupts,
                 droppedStop>>

\* agy runs, or has a prompt in pipe about to start, a turn.
AgyOwesTurn ==
  alive /\ (busy \/ \E i \in 1..Len(pipe) : pipe[i][1] = "prompt")

\* AgyDriver::interrupt:
\* - declines any messages held in dBehind (not yet sent to agy) BEFORE TurnDone arrives
\* - if any prompt is active, marks every active slot stopped and writes session/cancel.
\* ActorState::cut stores the Stop first, with every prompt agy still holds.
Marked(log) ==
  IF dActive = <<>> THEN log
  ELSE [log EXCEPT !.stopped = @ \/ (log.open /= "none" /\ \E i \in 1..Len(dActive) : dActive[i][2] \in stored),
                   !.marks = @ \cup {m \in {dActive[i][2] : i \in 1..Len(dActive)} :
                                      log.open = "none" \/ m \notin stored}]

Interrupt ==
  /\ interrupts < MaxInterrupts /\ live /\ stdinOpen /\ ~dEnded
  /\ interrupts' = interrupts + 1 /\ sLog' = Marked(sLog)
  /\ LET behindDeclines == SetToSeq({<<"declined", m>> : m \in Range(dBehind)}) IN
     /\ dBehind' = <<>>
     /\ bus' = bus \o behindDeclines
     /\ IF dActive /= <<>>
          THEN /\ dActive' = MarkAllStopped(dActive)
               /\ IF alive THEN pipe' = Append(pipe, <<"cancel">>) /\ UNCHANGED stdinOpen
                           ELSE pipe' = pipe /\ stdinOpen' \in BOOLEAN
               /\ UNCHANGED droppedStop
          ELSE /\ UNCHANGED <<dActive, pipe, stdinOpen>>
               /\ droppedStop' = (droppedStop \/ AgyOwesTurn)
  /\ stopped' \in {stopped, TRUE} /\ UNCHANGED <<dropped, resendDue, checking, checkProc, restarts>>
  /\ UNCHANGED <<heldVars, alive, busy, curId, cOpen, asked, otherTools, promptErrs, out,
                 dNextId, pending, dEnded, dDebt, live, procs, exits,
                 inTurn, stored, viewVars, accepted, failed, delivered>>

(* ---- agy acp process ---- *)

\* Measured on agy 1.6.4: a cut request stays open, and the next prompt that reaches the model carries
\* it out unless the note goes ahead. agy's own commands never reach the model.
Take(m, noted) ==
  /\ delivered' = [delivered EXCEPT ![m] = @ + 1]
  /\ IF m \in OwnCmds THEN UNCHANGED cutVars
     ELSE /\ ranStopped' = (ranStopped \/ (~noted /\ Notes(cutOpen, m)))
          /\ cutOpen' = 0 /\ hangs' = TRUE
          /\ notes' = IF noted THEN notes + 1 ELSE notes

\* The running turn ends, leaving its request open as `left` says.
TurnOver(left) ==
  /\ hangs' = FALSE /\ cutOpen' = IF hangs THEN Max(cutOpen, left) ELSE cutOpen
  /\ UNCHANGED <<notes, ranStopped>>

\* agy reads JSON-RPC lines from stdin mostly in order, except for the two
\* out-of-order refusals measured on agy 1.6.4 (AgyRefuseAfterAnswer and
\* AgyRefuseCancelling below):
\* - `prompt(id, m)` while idle: starts turn and takes m, OR fails immediately with a generic
\*   internal error (`promptErr`) without taking m (bounded by MaxPromptErrs).
\* - `prompt(id, m)` while busy and cOpen /= {}: refuses with ask-open -32603 (`promptAskErr`),
\*   OR fails with generic internal error (`promptErr`), without taking m.
\* - `prompt(id, m)` while busy and cOpen = {}: immediately replies plain `end_turn` to `curId`
\*   (`promptDone`), makes `id` the active prompt, takes m — OR fails immediately with `promptErr`.
\* - `cancel` while busy: marks open tool calls failed, drops cOpen, ends turn with `cancelled`.
\* - `answer(r, TRUE)` for r in cOpen: removes r, emits toolResult(r), turn continues.
\* - `answer(r, FALSE)` for r in cOpen: removes all cOpen, emits toolResult(r) + promptDone(curId, "end_turn").
AgyRead ==
  /\ alive /\ pipe /= <<>>
  /\ LET line == Head(pipe) IN
     /\ pipe' = Tail(pipe)
     /\ CASE line[1] = "prompt" /\ ~busy ->
               \/ (/\ busy' = TRUE /\ curId' = line[2] /\ Take(line[3], line[4])
                   /\ UNCHANGED <<cOpen, promptErrs, out>>)
               \/ (/\ promptErrs < MaxPromptErrs
                   /\ promptErrs' = promptErrs + 1
                   /\ out' = Append(out, <<"promptErr", line[2]>>)
                   /\ UNCHANGED <<busy, curId, cOpen, delivered, cutVars>>)
          [] line[1] = "prompt" /\ busy /\ cOpen /= {} ->
               \/ (/\ out' = Append(out, <<"promptAskErr", line[2]>>)
                   /\ UNCHANGED <<busy, curId, cOpen, promptErrs, delivered, cutVars>>)
               \/ (/\ promptErrs < MaxPromptErrs
                   /\ promptErrs' = promptErrs + 1
                   /\ out' = Append(out, <<"promptErr", line[2]>>)
                   /\ UNCHANGED <<busy, curId, cOpen, delivered, cutVars>>)
          [] line[1] = "prompt" /\ busy /\ cOpen = {} ->
               \/ (/\ curId' = line[2] /\ Take(line[3], line[4])
                   /\ out' = Append(out, <<"promptDone", curId, "end_turn">>)
                   /\ UNCHANGED <<busy, cOpen, promptErrs>>)
               \/ (/\ promptErrs < MaxPromptErrs
                   /\ promptErrs' = promptErrs + 1
                   /\ out' = Append(out, <<"promptErr", line[2]>>)
                   /\ UNCHANGED <<busy, curId, cOpen, delivered, cutVars>>)
          [] line[1] = "cancel" /\ busy ->
               /\ busy' = FALSE /\ curId' = 0 /\ cOpen' = {}
               /\ out' = out \o SetToSeq({<<"toolResult", r>> : r \in cOpen})
                             \o <<<<"promptDone", curId, "cancelled">>>>
               /\ TurnOver(2)
               /\ UNCHANGED <<promptErrs, delivered>>
          [] line[1] = "cancel" /\ ~busy ->
               UNCHANGED <<busy, curId, cOpen, promptErrs, out, delivered, cutVars>>
          [] line[1] = "answer" /\ line[2] \in cOpen /\ line[3] = TRUE ->
               /\ cOpen' = cOpen \ {line[2]}
               /\ out' = Append(out, <<"toolResult", line[2]>>)
               /\ UNCHANGED <<busy, curId, promptErrs, delivered, cutVars>>
          [] line[1] = "answer" /\ line[2] \in cOpen /\ line[3] = FALSE ->
               \* Measured on agy 1.6.4: deny fails the tool call and ends the turn immediately.
               /\ busy' = FALSE /\ curId' = 0 /\ cOpen' = {}
               /\ out' = out \o <<<<"toolResult", line[2]>>, <<"promptDone", curId, "end_turn">>>>
               /\ TurnOver(0)
               /\ UNCHANGED <<promptErrs, delivered>>
          [] line[1] = "answer" ->
               UNCHANGED <<busy, curId, cOpen, promptErrs, out, delivered, cutVars>>
  /\ UNCHANGED <<heldVars, alive, asked, otherTools, driverVars, live, procs, exits, inTurn,
                 stored, viewVars, accepted, failed, interrupts, droppedStop>>

\* Measured on agy 1.6.4: a prompt written right after an answer can still be refused as ask-open.
AgyRefuseAfterAnswer ==
  /\ alive /\ busy /\ Len(pipe) > 1
  /\ pipe[1][1] = "answer" /\ pipe[1][2] \in cOpen /\ pipe[2][1] = "prompt"
  /\ out' = Append(out, <<"promptAskErr", pipe[2][2]>>)
  /\ pipe' = <<pipe[1]>> \o SubSeq(pipe, 3, Len(pipe))
  /\ UNCHANGED <<heldVars, alive, busy, curId, cOpen, asked, otherTools, promptErrs, driverVars,
                 live, procs, exits, inTurn, stored, viewVars, accepted, failed, delivered,
                 interrupts, droppedStop>>

\* Measured on agy 1.6.4: a prompt written just before session/cancel can be refused with
\* "the running prompt is being cancelled", which the driver reads as a generic error.
AgyRefuseCancelling ==
  /\ alive /\ busy /\ Len(pipe) > 1 /\ pipe[1][1] = "prompt" /\ pipe[2][1] = "cancel"
  /\ out' = Append(out, <<"promptErr", pipe[1][2]>>)
  /\ pipe' = Tail(pipe)
  /\ UNCHANGED <<heldVars, alive, busy, curId, cOpen, asked, otherTools, promptErrs, driverVars,
                 live, procs, exits, inTurn, stored, viewVars, accepted, failed, delivered,
                 interrupts, droppedStop>>

AgyAsk(r) ==
  /\ alive /\ busy /\ r \notin asked
  /\ asked' = asked \cup {r} /\ cOpen' = cOpen \cup {r}
  /\ out' = Append(out, <<"ask", r>>)
  /\ UNCHANGED <<heldVars, alive, busy, curId, pipe, otherTools, promptErrs, driverVars,
                 live, procs, exits, inTurn, stored, viewVars, accepted, failed, delivered,
                 interrupts, droppedStop>>

AgyOtherTool ==
  /\ alive /\ busy /\ otherTools < MaxOtherTools
  /\ otherTools' = otherTools + 1
  /\ out' = Append(out, <<"toolResult", "none">>)
  /\ UNCHANGED <<heldVars, alive, busy, curId, pipe, cOpen, asked, promptErrs, driverVars,
                 live, procs, exits, inTurn, stored, viewVars, accepted, failed, delivered,
                 interrupts, droppedStop>>

AgyFinish ==
  /\ alive /\ busy /\ cOpen = {}
  /\ busy' = FALSE /\ curId' = 0 /\ TurnOver(0)
  /\ out' = Append(out, <<"promptDone", curId, "end_turn">>)
  /\ UNCHANGED <<heldVars, alive, pipe, cOpen, asked, otherTools, promptErrs, driverVars,
                 live, procs, exits, inTurn, stored, viewVars, accepted, failed, delivered,
                 interrupts, droppedStop>>

\* Running turn fails with a generic JSON-RPC error (e.g. non-ask -32603 internal error),
\* whether alone, with stop requested, or with an ask still open in cOpen.
AgyPromptErr ==
  /\ alive /\ busy /\ promptErrs < MaxPromptErrs
  /\ promptErrs' = promptErrs + 1
  /\ busy' = FALSE /\ curId' = 0 /\ cOpen' = {} /\ TurnOver(0)
  /\ out' = Append(out, <<"promptErr", curId>>)
  /\ UNCHANGED <<heldVars, alive, pipe, asked, otherTools, driverVars,
                 live, procs, exits, inTurn, stored, viewVars, accepted, failed, delivered,
                 interrupts, droppedStop>>

\* What another client's restart or end waits out: a turn's end on its way to the desktop, and the
\* sends it sets off.
Calm ==
  /\ resendDue = {} /\ checking = {}
  /\ ~\E i \in 1..Len(bus) : bus[i][1] = "turnDone"
  /\ streaming \/ ~vLive \/ \A m \in Composer : chip[m] /= "queued"

\* Left out: a kill in the instant agy's answer to one prompt is unread and another waits behind it,
\* which gives back a message agy may have taken in.
AnswersRead == Len(dActive) < 2 \/ ~\E i \in 1..Len(out) : out[i][1] \in {"promptDone", "promptErr"}

\* A crash ("exited") or a person's end from another device ("ended") is logged as an exit; the
\* server's own stop ("detached") and a restart by another client ("moved") are not, and their cut
\* counts as a Stop only when one was already on its way to agy.
AgyExit ==
  /\ alive /\ exits < MaxExits
  /\ alive' = FALSE /\ busy' = FALSE /\ curId' = 0 /\ cOpen' = {} /\ pipe' = <<>>
  /\ \E kind \in {"exited", "ended", "detached", "moved"} :
       /\ kind \in {"ended", "moved"} => (live /\ Calm)
       /\ kind /= "exited" => AnswersRead
       /\ how' = kind
       /\ sLog' = IF kind = "ended" THEN Marked(sLog) ELSE sLog
       /\ out' = Append(out, <<"eof", kind>>)
       /\ TurnOver(IF kind \in {"exited", "ended"} \/ InSeq(<<"cancel">>, pipe) THEN 2 ELSE 1)
  /\ exits' = exits + 1
  /\ UNCHANGED <<heldVars, asked, otherTools, promptErrs, driverVars, live, procs, inTurn, stored,
                 viewVars, accepted, failed, delivered, interrupts, droppedStop, flight, lateFlush>>

(* ---- AgyDriver::read_and_wait ---- *)

\* Promote the new head of `dActive` if it hasn't been echoed yet (its predecessor returned).
PromoteHead(slots) ==
  IF slots = <<>> THEN << <<>>, <<>> >>
  ELSE LET h == Head(slots) IN
       IF h[3] THEN << slots, <<>> >>
       ELSE << << [h EXCEPT ![3] = TRUE] >> \o Tail(slots), << <<"echo", h[2]>> >> >>

\* The owed echoes, in order: each step that ends the reply agy was writing logs them first.
OwedEchoes == [i \in 1..Len(dOwed) |-> <<"echo", dOwed[i]>>]

\* Translator::settle_debt, once agy answered for the prompt in `slot`.
Settle(slot, why) ==
  Max(dDebt, CASE why = "end_turn" -> 0
               [] why = "cancelled" -> IF slot[6] THEN 0 ELSE 2
               [] OTHER -> slot[7])

FinishTurn(slot, rem, why) ==
  LET last == rem = <<>>
      stoppedNow == slot[5] \/ HasStopped(rem)
      status == IF why = "error" /\ stoppedNow THEN "cancelled" ELSE why
      promo == PromoteHead(rem)
      asks == IF last THEN SetToSeq(pending) ELSE <<>>
      declines == IF last /\ stoppedNow
                    THEN SetToSeq({<<"declined", m>> : m \in Range(dBehind)})
                    ELSE <<>>
      st == [St EXCEPT !.active = promo[1],
                       !.debt = Settle(slot, status),
                       !.bus = @ \o OwedEchoes \o [i \in 1..Len(asks) |-> <<"resolved", asks[i]>>]
                                 \o declines \o <<<<"turnDone", status, Len(rem)>>>> \o promo[2],
                       !.lines = [i \in 1..Len(asks) |-> <<"answer", asks[i], FALSE>>],
                       !.left = IF last /\ stoppedNow THEN <<>> ELSE @]
  IN /\ dOwed' = <<>>
     /\ pending' = IF last THEN {} ELSE pending
     /\ Commit(IF last /\ ~stoppedNow THEN Flush(st) ELSE st)
     /\ UNCHANGED dEnded

\* agy refused a prompt while another goes on.
Refused(slot, rem, asksOpen) ==
  LET m == slot[2]
      base == [St EXCEPT !.active = rem, !.debt = Settle(slot, "error")]
      declined == [base EXCEPT !.bus = Append(@, <<"declined", m>>)]
      st == IF ~asksOpen \/ slot[5] \/ HasStopped(rem) THEN declined
            ELSE IF pending /= {} THEN [base EXCEPT !.left = Append(@, m)]
            ELSE IF stdinOpen /\ slot[4] < MaxAskResends THEN SendPrompt(base, m, FALSE, slot[4] + 1)
            ELSE declined
  IN Commit(FlushWhenClear(st, pending)) /\ UNCHANGED <<dOwed, pending, dEnded>>

\* note_was_read: agy's first output or ask for the head prompt.
ReadHead(s) == IF s = <<>> THEN s ELSE [s EXCEPT ![1][8] = FALSE]

DriverRead ==
  /\ out /= <<>>
  /\ LET line == Head(out)
         found == IF line[1] \in {"promptDone", "promptAskErr", "promptErr"}
                    THEN FindSlotById(dActive, line[2]) ELSE <<>>
         rem == IF found = <<>> THEN dActive ELSE RemoveSlotById(dActive, line[2])
     IN
     /\ out' = Tail(out)
     /\ CASE Killed /\ found /= <<>> ->
               \* on_prompt_response_killed: no turn end follows the kill.
               /\ dActive' = rem /\ dOwed' = <<>>
               /\ bus' = bus \o OwedEchoes
                            \o (IF found[1][3] THEN <<>> ELSE <<<<"declined", found[1][2]>>>>)
               /\ UNCHANGED <<dNextId, dBehind, pending, dEnded, stdinOpen, dDebt, pipe>>
          [] line[1] = "promptDone" /\ found /= <<>> ->
               IF line[3] = "end_turn" /\ rem /= <<>> /\ Head(dActive)[1] = line[2]
                 THEN LET promo == PromoteHead(rem)
                          st == [St EXCEPT !.active = promo[1], !.debt = Settle(found[1], "end_turn")]
                      \* agy goes on with the reply it was writing, so the echo waits for its end.
                      IN /\ \E writing \in {TRUE, FALSE} :
                              IF writing \/ dOwed /= <<>>
                                THEN /\ dOwed' = dOwed \o [i \in 1..Len(promo[2]) |-> promo[2][i][2]]
                                     /\ Commit(st)
                                ELSE Commit([st EXCEPT !.bus = @ \o promo[2]]) /\ dOwed' = dOwed
                         /\ UNCHANGED <<pending, dEnded>>
                 ELSE FinishTurn(found[1], rem, line[3])
          [] line[1] \in {"promptAskErr", "promptErr"} /\ found /= <<>> ->
               \* Ask-open -32603: only requeue/resend when un-echoed and another prompt is active.
               \* Any other error declines an un-echoed steer while the active head continues.
               \* Otherwise the turn ends cleanly (withdrawing open asks and settling dBehind).
               IF ~found[1][3] /\ rem /= <<>>
                 THEN Refused(found[1], rem, line[1] = "promptAskErr")
                 ELSE FinishTurn(found[1], rem, "error")
          [] line[1] = "ask" ->
               /\ pending' = pending \cup {line[2]}
               /\ bus' = bus \o OwedEchoes \o <<<<"ask", line[2]>>>>
               /\ dOwed' = <<>> /\ dActive' = ReadHead(dActive)
               /\ UNCHANGED <<dNextId, dBehind, dEnded, dDebt, pipe, stdinOpen>>
          [] line[1] = "toolResult" ->
               LET st == [St EXCEPT !.bus = Append(@, <<"toolResult", line[2]>>)]
                   reads == line[2] = "none" /\ dActive /= <<>> /\ dActive[1][8]
               IN /\ Commit(IF reads THEN FlushWhenClear([st EXCEPT !.active = ReadHead(@)], pending) ELSE st)
                  /\ UNCHANGED <<dOwed, pending, dEnded>>
          [] line[1] = "eof" ->
               \* Mark dEnded so no new send slips past Exited, decline every unechoed prompt
               \* (both in dActive and in dBehind), then broadcast Exited, with no turn end agy never
               \* gave. agy took the owed ones in.
               LET declines == SetToSeq({<<"declined", m>> : m \in UnechoedActive(dActive) \cup Range(dBehind)})
               IN
               /\ dEnded' = TRUE
               /\ dActive' = <<>>
               /\ dBehind' = <<>>
               /\ pending' = {}
               /\ bus' = bus \o OwedEchoes \o declines \o <<<<"exited", line[2]>>>>
               /\ dOwed' = <<>> /\ dDebt' = 0
               /\ UNCHANGED <<dNextId, pipe, stdinOpen>>
          [] OTHER -> UNCHANGED <<driverVars, dOwed, pipe>>
  /\ UNCHANGED <<heldVars, alive, busy, curId, cOpen, asked, otherTools, promptErrs,
                 live, procs, exits, inTurn, stored, viewVars, accepted, failed,
                 delivered, interrupts, droppedStop>>

\* The next step's first chunk, or a new tool call, ends the reply agy was writing.
DriverStepEnds ==
  /\ dOwed /= <<>>
  /\ bus' = bus \o OwedEchoes /\ dOwed' = <<>>
  /\ UNCHANGED <<heldVars, agyVars, dNextId, dActive, dBehind, pending, dEnded, stdinOpen, dDebt,
                 live, procs, exits, inTurn, stored, viewVars, accepted, failed, delivered,
                 interrupts, droppedStop>>

(* ---- spawn_relay + ActorState::handle_event, and the desktop's applyEvent ---- *)

\* stop_note.rs's debt_after, one stored event at a time. `open` is the turn the log leaves open:
\* "own" holds only agy's own command, "sent" a prompt agy has not answered yet, "read" one it has.
\* `stopped` says a stored Stop cut it, and `marks` holds the stopped prompts with no row yet.
CutOff(log) ==
  [owed |-> CASE log.stopped \/ log.marks /= {} -> 2
              [] log.open = "none" -> log.owed
              [] log.open = "read" -> 1
              [] OTHER -> Max(log.owed, 1),
   open |-> "none", stopped |-> FALSE, marks |-> {}]

Logged(log, ev) ==
  CASE ev[1] = "echo" ->
         [log EXCEPT !.open = IF @ \in {"sent", "read"} THEN @
                              ELSE IF ev[2] \in OwnCmds THEN "own" ELSE "sent",
                     !.stopped = ev[2] \in log.marks, !.marks = @ \ {ev[2]}]
    [] ev[1] = "ask" \/ ev = <<"toolResult", "none">> ->
         [log EXCEPT !.open = IF @ = "sent" THEN "read" ELSE @]
    [] ev[1] = "declined" /\ ev[2] \in log.marks ->
         [log EXCEPT !.owed = 2, !.marks = @ \ {ev[2]}]
    [] ev[1] = "turnDone" ->
         [log EXCEPT !.owed = CASE ev[2] = "cancelled" -> 2
                                [] ev[2] = "end_turn" /\ log.open \in {"sent", "read"} -> 0
                                [] OTHER -> @,
                     !.open = "none", !.stopped = FALSE]
    [] ev[1] = "exited" /\ ev[2] \in {"exited", "ended"} ->
         [CutOff(log) EXCEPT !.owed = IF log.open /= "none" THEN 2 ELSE @]
    [] ev[1] \in {"exited", "relaunched"} -> CutOff(log)
    [] OTHER -> log

\* spawn_relay reports held messages lost on an exit that is not the server's own.
Lost(ev) == ev[1] = "exited" /\ ev[2] \in {"exited", "ended"}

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
     /\ sLog' = Logged(sLog, ev)
     /\ live' = IF ev[1] = "exited" THEN FALSE ELSE live
     /\ bus' = IF ev[1] = "exited" THEN <<>> ELSE Tail(bus)
     /\ streaming' = CASE ~vLive -> streaming
                      [] ev[1] \in {"echo", "ask"} -> TRUE
                      [] ev[1] = "toolResult" /\ InSeq(ev[2], vSeq) -> TRUE
                      [] ev[1] \in {"turnDone", "exited"} -> FALSE
                      [] OTHER -> streaming
     /\ vSeq' = CASE ~vLive -> vSeq
                 [] ev[1] = "ask" -> Append(vSeq, ev[2])
                 [] ev[1] = "resolved" -> Remove(vSeq, ev[2])
                 [] ev[1] = "toolResult" -> Remove(vSeq, ev[2])
                 [] ev[1] = "exited" -> <<>>
                 [] OTHER -> vSeq
     /\ vLive' = IF ev[1] = "exited" THEN FALSE ELSE vLive
     /\ chip' = CASE ev[1] = "echo" /\ ev[2] \in Composer -> [chip EXCEPT ![ev[2]] = "none"]
                 [] ev[1] = "declined" /\ ev[2] \in Composer /\ chip[ev[2]] \in {"delivered", "unechoed"} ->
                      [chip EXCEPT ![ev[2]] = back]
                 [] ev[1] = "exited" -> handBack({"delivered", "unechoed"})
                 [] OTHER -> chip
     /\ held' = CASE ev[1] = "echo" -> held \ {ev[2]}
                 [] Lost(ev) -> held \ toldSet
                 [] OTHER -> held
     /\ failed' = IF Lost(ev) THEN failed \cup (held \cap toldSet) ELSE failed
     /\ dropped' = CASE ev[1] = "declined" -> dropped \cup {ev[2]}
                    [] ev[1] \in {"turnDone", "exited"} -> {}
                    [] OTHER -> dropped
     /\ resendDue' = IF ev[1] = "turnDone" THEN dropped \cap held ELSE {}
  /\ UNCHANGED <<agyVars, dNextId, dActive, dBehind, pending, dEnded, stdinOpen, dDebt,
                 procs, exits, clicked, sends, resent, toldSet, accepted, delivered, interrupts,
                 droppedStop, stopped, checking, checkProc, restarts>>

RelayResend ==
  \E m \in resendDue :
    /\ resendDue' = resendDue \ {m}
    /\ \E result \in {"ok", "err", "gone"} :
         /\ SendServer(m, result)
         /\ held' = IF result /= "ok" /\ m \in toldSet THEN held \ {m} ELSE held
         /\ failed' = IF result /= "ok" /\ m \in toldSet THEN failed \cup {m} ELSE failed
    /\ UNCHANGED <<alive, busy, curId, cOpen, asked, otherTools, promptErrs, out, live, procs,
                   exits, inTurn, stored, viewVars, resent, toldSet, accepted, delivered,
                   interrupts, droppedStop, dropped, stopped, checking, checkProc, restarts>>

ClientReload ==
  /\ vLive /\ live /\ ~Leaving
  /\ vSeq' = SetToSeq(pending \cap stored)
  /\ streaming' = (inTurn /\ pending \cap stored = {})
  /\ UNCHANGED <<heldVars, agyVars, driverVars, live, procs, exits, inTurn, stored,
                 vLive, clicked, chip, sends, accepted, failed, delivered,
                 interrupts, droppedStop>>

ClientRestart ==
  /\ restarts < MaxRestarts /\ ~Leaving
  /\ restarts' = restarts + 1
  /\ vLive' = live /\ streaming' = (live /\ inTurn)
  /\ vSeq' = IF live THEN SetToSeq(pending \cap stored) ELSE <<>>
  /\ UNCHANGED <<heldVars, agyVars, driverVars, live, procs, exits, inTurn, stored,
                 clicked, chip, sends, accepted, failed, delivered, interrupts, droppedStop,
                 dropped, resendDue, stopped, checking, checkProc>>

\* ResumeSession: session/load in a fresh agy acp process and driver, Relaunched;
\* held::resend sends each held message once to the idle driver.
Relaunch ==
  LET again == held \ resent
      lost == held \cap resent
      f == Flush([next |-> 1, active |-> <<>>, debt |-> CutOff(sLog).owed,
                  bus |-> <<<<"relaunched">>>>, lines |-> <<>>, left |-> SetToSeq(again)])
  IN
  /\ ~live /\ procs < MaxProcs
  /\ alive' = TRUE /\ busy' = FALSE /\ curId' = 0 /\ cOpen' = {}
  /\ pipe' = f.lines
  /\ out' = <<>>
  /\ dNextId' = f.next /\ dActive' = f.active /\ dBehind' = f.left /\ pending' = {}
  /\ dEnded' = FALSE /\ stdinOpen' = TRUE
  /\ bus' = f.bus /\ dOwed' = <<>> /\ dDebt' = f.debt
  /\ live' = TRUE /\ procs' = procs + 1
  /\ held' = again /\ resent' = resent \cup again
  /\ failed' = failed \cup (lost \cap toldSet)
  /\ UNCHANGED <<asked, otherTools, promptErrs, exits, inTurn, stored, streaming, vSeq, clicked,
                 chip, sends, toldSet, accepted, delivered, interrupts, droppedStop, otherVars>>

ClientResume == ~vLive /\ ~Moving /\ vLive' = TRUE /\ Relaunch

\* The other client's restart: the exit already ended this desktop's stream.
OtherRelaunch == Moving /\ vLive' = vLive /\ Relaunch

\* The desktop attaches again to what now runs.
ClientAttach ==
  /\ ~vLive /\ live /\ vLive' = TRUE
  /\ vSeq' = SetToSeq(pending \cap stored) /\ streaming' = (inTurn /\ pending \cap stored = {})
  /\ UNCHANGED <<heldVars, agyVars, driverVars, otherVars, live, procs, exits, inTurn, stored,
                 clicked, chip, sends, accepted, failed, delivered, interrupts, droppedStop>>

(* ---- the rules ---- *)

Quiet ==
  /\ out = <<>> /\ bus = <<>> /\ resendDue = {} /\ checking = {} /\ flight = {} /\ ~Moving
  /\ alive => (~busy /\ pipe = <<>>)

Done == Quiet /\ UNCHANGED vars

Frame(A) == A /\ UNCHANGED <<dropped, resendDue, stopped, checking, checkProc, restarts>>

Owes(A) == A /\ UNCHANGED dOwed

\* agy's side of a cut and the stored log stay as they are.
Still(A) == A /\ UNCHANGED <<cutVars, sLog>>

\* No other client takes part, and nothing this desktop sent waits.
Alone(A) == A /\ UNCHANGED otherVars

Next ==
  \/ \E m \in Composer : Still(Owes(ClientSend(m) \/ ClientQueue(m) \/ ClientFlushMoving(m) \/ Land(m)))
  \/ \E m \in Agent : Still(Owes(Alone(AgentCheck(m) \/ AgentHold(m))))
  \/ \E r \in Asks : Still(Owes(Alone(Frame(ClientAnswer(r) \/ AgentAnswer(r) \/ AgyAsk(r)))))
  \/ Owes(Alone(Interrupt)) /\ UNCHANGED cutVars
  \/ Still(Owes(Alone(Frame(AgyRefuseAfterAnswer \/ AgyRefuseCancelling \/ AgyOtherTool))))
  \/ Owes(Alone(Frame(AgyRead \/ AgyFinish \/ AgyPromptErr))) /\ UNCHANGED sLog
  \/ Owes(Frame(AgyExit))
  \/ Still(Frame(Alone(DriverRead \/ DriverStepEnds) \/ ClientResume \/ OtherRelaunch))
  \/ Still(Owes(Frame(Alone(ClientReload) \/ ClientAttach)))
  \/ Owes(Alone(Relay)) /\ UNCHANGED cutVars
  \/ Still(Owes(Alone(RelayResend \/ ClientRestart))) \/ Done

Spec == Init /\ [][Next]_vars

OnItsWay(m) ==
  \/ alive /\ (\E i \in 1..Len(pipe) : pipe[i][1] = "prompt" /\ pipe[i][3] = m)
  \/ alive /\ InSeq(m, dBehind)
  \/ InSeq(<<"echo", m>>, bus)
  \/ InSeq(m, dOwed)
  \/ m \in flight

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

\* A restart gives an accepted message to the new agy: telling its sender it was lost is no excuse.
RestartKeeps == how = "moved" => accepted \cap failed \cap Agent = {}

\* The queue waits when another client ends the chat: the desktop's own send would start agy again.
EndedStaysEnded == ~lateFlush

SenderTold == (Quiet /\ ~live /\ how \in {"exited", "ended"}) => held \cap toldSet = {}

TurnProgress ==
  Quiet => /\ ~inTurn /\ ~streaming
           /\ alive => (dActive = <<>> /\ dBehind = <<>>)

AskResolution == Quiet => vOpen \subseteq cOpen

AskVisible == (vLive /\ out = <<>> /\ bus = <<>> /\ pipe = <<>>) => cOpen \subseteq vOpen

InterruptSafe ==
  (Quiet /\ interrupts > 0 /\ alive) =>
    /\ ~inTurn /\ ~streaming /\ dActive = <<>> /\ dBehind = <<>> /\ vOpen = {}

InterruptHonored == ~droppedStop

\* An end_turn never ends the turn while another prompt is active: agy goes on under that one.
NoEarlyTurnEnd ==
  \A i \in 1..Len(bus) : bus[i][1] = "turnDone" /\ bus[i][2] = "end_turn" => bus[i][3] = 0

\* An owed echo is logged before the turn's end or the exit, so nothing sends its message again.
OwedSettles == (dActive = <<>> \/ dEnded) => dOwed = <<>>

\* The note: a request cut before it finished is never carried out by a prompt that does not say so.
StoppedStaysStopped == ~ranStopped

\* One note per cut; a prompt agy fails after reading it takes the note along when sent again.
NoteOncePerCut == notes <= interrupts + exits + promptErrs

TypeOK ==
  /\ alive \in BOOLEAN /\ busy \in BOOLEAN /\ curId \in Nat
  /\ cOpen \subseteq Asks /\ asked \subseteq Asks /\ pending \subseteq Asks
  /\ promptErrs \in 0..MaxPromptErrs
  /\ dNextId \in Nat /\ dEnded \in BOOLEAN
  /\ \A i \in 1..Len(dActive) : dActive[i][5] \in BOOLEAN /\ dActive[i][7] \in 0..2
  /\ OwnCmds \subseteq Composer /\ dDebt \in 0..2 /\ cutOpen \in 0..2
  /\ sLog.owed \in 0..2 /\ sLog.open \in {"none", "own", "sent", "read"} /\ sLog.marks \subseteq Msgs
  /\ sLog.open = "none" => ~sLog.stopped
  /\ how \in {"none", "exited", "ended", "detached", "moved"} /\ flight \subseteq Composer
  /\ vOpen \subseteq Asks /\ stored \subseteq Msgs \cup Asks
  /\ chip \in [Composer -> {"none", "delivered", "unechoed", "queued", "returned"}]
  /\ Range(dOwed) \subseteq Msgs
  /\ accepted \subseteq Msgs /\ failed \subseteq Msgs
  /\ held \subseteq Agent /\ resent \subseteq Agent /\ toldSet \subseteq Agent /\ checking \subseteq Agent
=============================================================================
