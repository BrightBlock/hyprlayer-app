---------------------------- MODULE AgyTurns ----------------------------
(* One composer session on agy acp (ACP v1 over stdio JSON-RPC):
   SessionService::send / respond_permission / interrupt, AgyDriver
   (send_user_turn, active_prompts queue with per-slot stopped mark,
   queued_behind_ask, pending_asks, read_and_wait), agy acp itself
   (session/prompt with immediate superseded end_turn replies, -32603 ask-open
   refusal vs generic internal prompt errors, out-of-order refusals after an
   answer or ahead of a cancel, asks, deny-ends-turn, session/cancel), the
   relay and forwarder actor, and one desktop's session store. The service,
   relay, actor and desktop steps match CodexTurns / SessionTurns. *)
EXTENDS Integers, Sequences, FiniteSets

CONSTANTS MaxRestarts,  \* desktop reloads
          Composer, Agent, Asks, MaxProcs, MaxExits, MaxInterrupts,
          MaxOtherTools, MaxPromptErrs

Msgs == Composer \cup Agent
MaxAskResends == 2

VARIABLES
  \* agy acp process: running turn state, current prompt rpc id, stdin pipe,
  \* open permission/question asks, asks already raised, non-asking tools,
  \* generic prompt error budget, stdout lines
  alive, busy, curId, pipe, cOpen, asked, otherTools, promptErrs, out,
  \* AgyDriver: next rpc id, ordered queue of in-flight prompts
  \* <<id, msg, echoed, resends, stopped>>, messages waiting behind an open ask,
  \* open asks the driver tracks, ended flag, stdin open, broadcast event bus,
  \* taken-in messages whose echo waits for the end of the reply agy was writing
  dNextId, dActive, dBehind, pending, dEnded, stdinOpen, bus, dOwed,
  \* server/relay/actor
  live, procs, exits, inTurn, stored,
  \* desktop view
  vLive, streaming, vSeq, clicked, chip, sends,
  \* held agent messages
  held, resent, toldSet,
  \* proof bookkeeping
  accepted, failed, delivered, interrupts, droppedStop,
  \* relay resent-after-decline & desktop Stop
  dropped, resendDue, stopped,
  \* SessionService::send split across require_live
  checking, checkProc,
  restarts

vars == <<alive, busy, curId, pipe, cOpen, asked, otherTools, promptErrs, out,
          dNextId, dActive, dBehind, pending, dEnded, stdinOpen, bus, dOwed,
          live, procs, exits, inTurn, stored,
          vLive, streaming, vSeq, clicked, chip, sends,
          held, resent, toldSet,
          accepted, failed, delivered, interrupts, droppedStop,
          dropped, resendDue, stopped, checking, checkProc, restarts>>

agyVars == <<alive, busy, curId, pipe, cOpen, asked, otherTools, promptErrs, out>>
driverVars == <<dNextId, dActive, dBehind, pending, dEnded, stdinOpen, bus>>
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
MarkAllStopped(s) == [i \in 1..Len(s) |-> <<s[i][1], s[i][2], s[i][3], s[i][4], TRUE>>]

RECURSIVE SetToSeq(_)
SetToSeq(S) == IF S = {} THEN <<>> ELSE LET x == CHOOSE y \in S : TRUE IN <<x>> \o SetToSeq(S \ {x})

vOpen == Range(vSeq)

Init ==
  /\ alive = TRUE /\ busy = FALSE /\ curId = 0 /\ pipe = <<>>
  /\ cOpen = {} /\ asked = {} /\ otherTools = 0 /\ promptErrs = 0 /\ out = <<>>
  /\ dNextId = 1 /\ dActive = <<>> /\ dBehind = <<>> /\ pending = {}
  /\ dEnded = FALSE /\ stdinOpen = TRUE /\ bus = <<>> /\ dOwed = <<>>
  /\ live = TRUE /\ procs = 1 /\ exits = 0 /\ inTurn = FALSE /\ stored = {}
  /\ vLive = TRUE /\ streaming = FALSE /\ vSeq = <<>> /\ clicked = {}
  /\ chip = [m \in Composer |-> "none"] /\ sends = [m \in Composer |-> 0]
  /\ held = {} /\ resent = {} /\ toldSet \in SUBSET Agent
  /\ accepted = {} /\ failed = {} /\ delivered = [m \in Msgs |-> 0]
  /\ interrupts = 0 /\ droppedStop = FALSE
  /\ dropped = {} /\ resendDue = {} /\ stopped = FALSE /\ checking = {} /\ checkProc = 0 /\ restarts = 0

(* ---- AgyDriver::send_user_turn and write, under the op lock ---- *)

WriteOk(line) ==
  /\ stdinOpen
  /\ IF alive THEN pipe' = Append(pipe, line) /\ stdinOpen' = TRUE
              ELSE pipe' = pipe /\ stdinOpen' \in BOOLEAN

\* When the driver already hit EOF (`dEnded`), it refuses with session_not_found ("gone").
\* When an ask is open (`pending /= {}`), hold `m` in `dBehind` (ACP refuses -32603).
\* When idle (`dActive = <<>>`), echo now and send `session/prompt`.
\* When busy with no ask open, send `session/prompt` and hold the echo on the slot
\* until the prior prompt returns (proving agy accepted the steer without -32603).
SendServer(m, result) ==
  IF ~live \/ dEnded
    THEN result = "gone" /\ UNCHANGED <<driverVars, pipe>>
  ELSE IF pending /= {}
    THEN /\ result = "ok"
         /\ dBehind' = Append(dBehind, m)
         /\ UNCHANGED <<dNextId, dActive, pending, dEnded, stdinOpen, bus, pipe>>
  ELSE IF dActive /= <<>>
    THEN IF stdinOpen
           THEN /\ result = "ok"
                /\ dNextId' = dNextId + 1
                /\ dActive' = Append(dActive, <<dNextId, m, FALSE, 0, FALSE>>)
                /\ WriteOk(<<"prompt", dNextId, m>>)
                /\ UNCHANGED <<dBehind, pending, dEnded, bus>>
           ELSE result = "err" /\ UNCHANGED <<driverVars, pipe>>
  ELSE IF stdinOpen
    THEN /\ result = "ok"
         /\ dNextId' = dNextId + 1
         /\ dActive' = << <<dNextId, m, TRUE, 0, FALSE>> >>
         /\ bus' = Append(bus, <<"echo", m>>)
         /\ WriteOk(<<"prompt", dNextId, m>>)
         /\ UNCHANGED <<dBehind, pending, dEnded>>
    ELSE result = "err" /\ UNCHANGED <<driverVars, pipe>>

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
       /\ chip' = [chip EXCEPT ![m] = IF result = "ok" /\ steer THEN "delivered"
                                     ELSE IF result = "ok" THEN "unechoed"
                                     ELSE IF result = "gone" THEN "queued"
                                     ELSE "none"]
       /\ Outcome(m, result, TRUE)
       /\ streaming' = (streaming \/ (~steer /\ result = "ok"))
  /\ sends' = [sends EXCEPT ![m] = @ + 1]
  /\ stopped' = FALSE /\ UNCHANGED <<dropped, resendDue, checking, checkProc, restarts>>
  /\ UNCHANGED <<heldVars, alive, busy, curId, cOpen, asked, otherTools, promptErrs, out,
                 live, procs, exits, inTurn, stored, vLive, vSeq, clicked, delivered,
                 interrupts, droppedStop>>

AgentCheck(m) ==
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
RECURSIVE BuildFlush(_, _, _, _)
BuildFlush(msgs, nextId, active, busAcc) ==
  IF msgs = <<>> THEN <<nextId, active, busAcc, <<>>>>
  ELSE LET m == Head(msgs)
           echoed == active = <<>>
           nextActive == Append(active, <<nextId, m, echoed, 0, FALSE>>)
           nextBus == IF echoed THEN Append(busAcc, <<"echo", m>>) ELSE busAcc
           rest == BuildFlush(Tail(msgs), nextId + 1, nextActive, nextBus)
       IN <<rest[1], rest[2], rest[3], <<<<"prompt", nextId, m>>>> \o rest[4]>>

AnswerAsk(r, allow) ==
  /\ r \in pending
  /\ LET remPending == pending \ {r}
         baseBus == Append(bus, <<"resolved", r>>)
     IN IF remPending = {} /\ dBehind /= <<>> /\ ~HasStopped(dActive)
          THEN LET f == BuildFlush(dBehind, dNextId, dActive, baseBus)
               IN /\ pending' = remPending
                  /\ dBehind' = <<>>
                  /\ dNextId' = f[1]
                  /\ dActive' = f[2]
                  /\ bus' = f[3]
                  /\ IF alive THEN pipe' = pipe \o <<<<"answer", r, allow>>>> \o f[4] /\ stdinOpen' = TRUE
                              ELSE pipe' = pipe /\ stdinOpen' \in BOOLEAN
          ELSE /\ pending' = remPending
               /\ bus' = baseBus
               /\ WriteOk(<<"answer", r, allow>>)
               /\ UNCHANGED <<dNextId, dActive, dBehind>>

ClientAnswer(r) ==
  /\ r \in vOpen \ clicked /\ live /\ stdinOpen /\ ~dEnded
  /\ clicked' = clicked \cup {r}
  /\ \E allow \in {TRUE, FALSE} :
       IF r \in pending
         THEN AnswerAsk(r, allow)
         ELSE UNCHANGED <<dNextId, dActive, dBehind, pending, bus, pipe, stdinOpen>>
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
Interrupt ==
  /\ interrupts < MaxInterrupts /\ live /\ stdinOpen /\ ~dEnded
  /\ interrupts' = interrupts + 1
  /\ LET behindDeclines == SetToSeq({<<"declined", m>> : m \in Range(dBehind)}) IN
     /\ dBehind' = <<>>
     /\ bus' = bus \o behindDeclines
     /\ IF dActive /= <<>>
          THEN /\ dActive' = MarkAllStopped(dActive)
               /\ WriteOk(<<"cancel">>)
               /\ UNCHANGED droppedStop
          ELSE /\ UNCHANGED <<dActive, pipe, stdinOpen>>
               /\ droppedStop' = (droppedStop \/ AgyOwesTurn)
  /\ stopped' \in {stopped, TRUE} /\ UNCHANGED <<dropped, resendDue, checking, checkProc, restarts>>
  /\ UNCHANGED <<heldVars, alive, busy, curId, cOpen, asked, otherTools, promptErrs, out,
                 dNextId, pending, dEnded, live, procs, exits,
                 inTurn, stored, viewVars, accepted, failed, delivered>>

(* ---- agy acp process ---- *)

Take(m) == delivered' = [delivered EXCEPT ![m] = @ + 1]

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
               \/ (/\ busy' = TRUE /\ curId' = line[2] /\ Take(line[3])
                   /\ UNCHANGED <<cOpen, promptErrs, out>>)
               \/ (/\ promptErrs < MaxPromptErrs
                   /\ promptErrs' = promptErrs + 1
                   /\ out' = Append(out, <<"promptErr", line[2]>>)
                   /\ UNCHANGED <<busy, curId, cOpen, delivered>>)
          [] line[1] = "prompt" /\ busy /\ cOpen /= {} ->
               \/ (/\ out' = Append(out, <<"promptAskErr", line[2]>>)
                   /\ UNCHANGED <<busy, curId, cOpen, promptErrs, delivered>>)
               \/ (/\ promptErrs < MaxPromptErrs
                   /\ promptErrs' = promptErrs + 1
                   /\ out' = Append(out, <<"promptErr", line[2]>>)
                   /\ UNCHANGED <<busy, curId, cOpen, delivered>>)
          [] line[1] = "prompt" /\ busy /\ cOpen = {} ->
               \/ (/\ curId' = line[2] /\ Take(line[3])
                   /\ out' = Append(out, <<"promptDone", curId, "end_turn">>)
                   /\ UNCHANGED <<busy, cOpen, promptErrs>>)
               \/ (/\ promptErrs < MaxPromptErrs
                   /\ promptErrs' = promptErrs + 1
                   /\ out' = Append(out, <<"promptErr", line[2]>>)
                   /\ UNCHANGED <<busy, curId, cOpen, delivered>>)
          [] line[1] = "cancel" /\ busy ->
               /\ busy' = FALSE /\ curId' = 0 /\ cOpen' = {}
               /\ out' = out \o SetToSeq({<<"toolResult", r>> : r \in cOpen})
                             \o <<<<"promptDone", curId, "cancelled">>>>
               /\ UNCHANGED <<promptErrs, delivered>>
          [] line[1] = "cancel" /\ ~busy ->
               UNCHANGED <<busy, curId, cOpen, promptErrs, out, delivered>>
          [] line[1] = "answer" /\ line[2] \in cOpen /\ line[3] = TRUE ->
               /\ cOpen' = cOpen \ {line[2]}
               /\ out' = Append(out, <<"toolResult", line[2]>>)
               /\ UNCHANGED <<busy, curId, promptErrs, delivered>>
          [] line[1] = "answer" /\ line[2] \in cOpen /\ line[3] = FALSE ->
               \* Measured on agy 1.6.4: deny fails the tool call and ends the turn immediately.
               /\ busy' = FALSE /\ curId' = 0 /\ cOpen' = {}
               /\ out' = out \o <<<<"toolResult", line[2]>>, <<"promptDone", curId, "end_turn">>>>
               /\ UNCHANGED <<promptErrs, delivered>>
          [] line[1] = "answer" ->
               UNCHANGED <<busy, curId, cOpen, promptErrs, out, delivered>>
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
  /\ busy' = FALSE /\ curId' = 0
  /\ out' = Append(out, <<"promptDone", curId, "end_turn">>)
  /\ UNCHANGED <<heldVars, alive, pipe, cOpen, asked, otherTools, promptErrs, driverVars,
                 live, procs, exits, inTurn, stored, viewVars, accepted, failed, delivered,
                 interrupts, droppedStop>>

\* Running turn fails with a generic JSON-RPC error (e.g. non-ask -32603 internal error),
\* whether alone, with stop requested, or with an ask still open in cOpen.
AgyPromptErr ==
  /\ alive /\ busy /\ promptErrs < MaxPromptErrs
  /\ promptErrs' = promptErrs + 1
  /\ busy' = FALSE /\ curId' = 0 /\ cOpen' = {}
  /\ out' = Append(out, <<"promptErr", curId>>)
  /\ UNCHANGED <<heldVars, alive, pipe, asked, otherTools, driverVars,
                 live, procs, exits, inTurn, stored, viewVars, accepted, failed, delivered,
                 interrupts, droppedStop>>

AgyExit ==
  /\ alive /\ exits < MaxExits
  /\ alive' = FALSE /\ busy' = FALSE /\ curId' = 0 /\ cOpen' = {} /\ pipe' = <<>>
  /\ out' = Append(out, <<"eof">>)
  /\ exits' = exits + 1
  /\ UNCHANGED <<heldVars, asked, otherTools, promptErrs, driverVars, live, procs, inTurn, stored,
                 viewVars, accepted, failed, delivered, interrupts, droppedStop>>

(* ---- AgyDriver::read_and_wait ---- *)

\* Promote the new head of `dActive` if it hasn't been echoed yet (its predecessor returned).
PromoteHead(slots) ==
  IF slots = <<>> THEN << <<>>, <<>> >>
  ELSE LET h == Head(slots) IN
       IF h[3] THEN << slots, <<>> >>
       ELSE << << <<h[1], h[2], TRUE, h[4], h[5]>> >> \o Tail(slots), << <<"echo", h[2]>> >> >>

\* The owed echoes, in order: each step that ends the reply agy was writing logs them first.
OwedEchoes == [i \in 1..Len(dOwed) |-> <<"echo", dOwed[i]>>]

FinishTurn(rem, slotStopped, why) ==
  LET stoppedNow == slotStopped \/ HasStopped(rem)
      promo == PromoteHead(rem)
      askClose == IF rem = <<>>
                    THEN SetToSeq({<<"resolved", r>> : r \in pending})
                    ELSE <<>>
      askCancelReplies == IF rem = <<>>
                            THEN SetToSeq({<<"answer", r, FALSE>> : r \in pending})
                            ELSE <<>>
      behindDeclines == IF rem = <<>> /\ dBehind /= <<>> /\ stoppedNow
                          THEN SetToSeq({<<"declined", m>> : m \in Range(dBehind)})
                          ELSE <<>>
      behindFlush == IF rem = <<>> /\ dBehind /= <<>> /\ ~stoppedNow
                       THEN BuildFlush(dBehind, dNextId, <<>>, <<>>)
                       ELSE <<dNextId, promo[1], promo[2], <<>>>>
  IN /\ dOwed' = <<>>
     /\ IF rem = <<>> /\ dBehind /= <<>> /\ ~stoppedNow
       THEN /\ pending' = {}
            /\ dBehind' = <<>>
            /\ dNextId' = behindFlush[1]
            /\ dActive' = behindFlush[2]
            /\ bus' = bus \o OwedEchoes \o askClose \o <<<<"turnDone", why, Len(rem)>>>> \o behindFlush[3]
            /\ IF alive /\ stdinOpen
                 THEN pipe' = pipe \o askCancelReplies \o behindFlush[4] /\ stdinOpen' = TRUE
                 ELSE UNCHANGED <<pipe, stdinOpen>>
            /\ UNCHANGED dEnded
       ELSE /\ pending' = IF rem = <<>> THEN {} ELSE pending
            /\ dBehind' = IF rem = <<>> /\ stoppedNow THEN <<>> ELSE dBehind
            /\ dActive' = promo[1]
            /\ bus' = bus \o OwedEchoes \o askClose \o behindDeclines \o <<<<"turnDone", why, Len(rem)>>>> \o promo[2]
            /\ IF rem = <<>> /\ askCancelReplies /= <<>> /\ alive /\ stdinOpen
                 THEN pipe' = pipe \o askCancelReplies /\ stdinOpen' = TRUE
                 ELSE UNCHANGED <<pipe, stdinOpen>>
            /\ UNCHANGED <<dNextId, dEnded>>

DriverRead ==
  /\ out /= <<>>
  /\ LET line == Head(out) IN
     /\ out' = Tail(out)
     /\ CASE line[1] = "promptDone" ->
               LET found == FindSlotById(dActive, line[2])
                   rem == RemoveSlotById(dActive, line[2])
                   slotStopped == found /= <<>> /\ found[1][5]
               IN IF line[3] = "end_turn" /\ Len(dActive) > 1 /\ Head(dActive)[1] = line[2]
                    THEN LET promo == PromoteHead(rem)
                         IN /\ dActive' = promo[1]
                            \* agy goes on with the reply it was writing, so the echo waits for its end.
                            /\ \E writing \in {TRUE, FALSE} :
                                 IF writing \/ dOwed /= <<>>
                                   THEN /\ dOwed' = dOwed \o [i \in 1..Len(promo[2]) |-> promo[2][i][2]]
                                        /\ bus' = bus
                                   ELSE bus' = bus \o promo[2] /\ dOwed' = dOwed
                            /\ UNCHANGED <<dNextId, dBehind, pending, dEnded, pipe, stdinOpen>>
                  ELSE FinishTurn(rem, slotStopped, line[3])
          [] line[1] = "promptAskErr" ->
               \* Ask-open -32603: only requeue/resend when un-echoed and another prompt is active.
               LET found == FindSlotById(dActive, line[2])
                   rem == RemoveSlotById(dActive, line[2])
               IN IF found = <<>>
                    THEN UNCHANGED <<driverVars, dOwed, pipe>>
                    ELSE LET slot == found[1]
                             m == slot[2]
                             echoed == slot[3]
                             resends == slot[4]
                             slotStopped == slot[5]
                             isStopped == slotStopped \/ HasStopped(rem)
                         IN IF ~echoed /\ rem /= <<>>
                              THEN IF isStopped
                                     THEN /\ dActive' = rem
                                          /\ bus' = Append(bus, <<"declined", m>>)
                                          /\ UNCHANGED <<dOwed, dNextId, dBehind, pending, dEnded, pipe, stdinOpen>>
                                   ELSE IF pending /= {}
                                     THEN /\ dActive' = rem
                                          /\ dBehind' = Append(dBehind, m)
                                          /\ UNCHANGED <<dOwed, dNextId, pending, dEnded, bus, pipe, stdinOpen>>
                                   ELSE IF stdinOpen /\ resends < MaxAskResends
                                     THEN /\ dNextId' = dNextId + 1
                                          /\ dActive' = Append(rem, <<dNextId, m, FALSE, resends + 1, FALSE>>)
                                          /\ WriteOk(<<"prompt", dNextId, m>>)
                                          /\ UNCHANGED <<dOwed, dBehind, pending, dEnded, bus>>
                                   ELSE /\ dActive' = rem
                                        /\ bus' = Append(bus, <<"declined", m>>)
                                        /\ UNCHANGED <<dOwed, dNextId, dBehind, pending, dEnded, pipe, stdinOpen>>
                            ELSE FinishTurn(rem, slotStopped, "error")
          [] line[1] = "promptErr" ->
               \* Generic internal error (non-ask -32603, etc.): decline an un-echoed steer while
               \* the active head continues; otherwise end the turn cleanly (withdrawing open asks
               \* and settling dBehind).
               LET found == FindSlotById(dActive, line[2])
                   rem == RemoveSlotById(dActive, line[2])
               IN IF found = <<>>
                    THEN UNCHANGED <<driverVars, dOwed, pipe>>
                    ELSE LET slot == found[1]
                             m == slot[2]
                             echoed == slot[3]
                             slotStopped == slot[5]
                         IN IF ~echoed /\ rem /= <<>>
                              THEN /\ dActive' = rem
                                   /\ bus' = Append(bus, <<"declined", m>>)
                                   /\ UNCHANGED <<dOwed, dNextId, dBehind, pending, dEnded, pipe, stdinOpen>>
                            ELSE FinishTurn(rem, slotStopped, "error")
          [] line[1] = "ask" ->
               /\ pending' = pending \cup {line[2]}
               /\ bus' = bus \o OwedEchoes \o <<<<"ask", line[2]>>>>
               /\ dOwed' = <<>>
               /\ UNCHANGED <<dNextId, dActive, dBehind, dEnded, pipe, stdinOpen>>
          [] line[1] = "toolResult" ->
               /\ bus' = Append(bus, <<"toolResult", line[2]>>)
               /\ UNCHANGED <<dOwed, dNextId, dActive, dBehind, pending, dEnded, pipe, stdinOpen>>
          [] line[1] = "eof" ->
               \* Mark dEnded so no new send slips past Exited, decline every unechoed prompt
               \* (both in dActive and in dBehind), then broadcast Exited. agy took the owed ones in.
               LET declines == SetToSeq({<<"declined", m>> : m \in UnechoedActive(dActive) \cup Range(dBehind)}) IN
               /\ dEnded' = TRUE
               /\ dActive' = <<>>
               /\ dBehind' = <<>>
               /\ pending' = {}
               /\ bus' = bus \o OwedEchoes \o declines \o <<<<"exited">>>>
               /\ dOwed' = <<>>
               /\ UNCHANGED <<dNextId, pipe, stdinOpen>>
  /\ UNCHANGED <<heldVars, alive, busy, curId, cOpen, asked, otherTools, promptErrs,
                 live, procs, exits, inTurn, stored, viewVars, accepted, failed,
                 delivered, interrupts, droppedStop>>

\* The next step's first chunk, or a new tool call, ends the reply agy was writing.
DriverStepEnds ==
  /\ dOwed /= <<>>
  /\ bus' = bus \o OwedEchoes /\ dOwed' = <<>>
  /\ UNCHANGED <<heldVars, agyVars, dNextId, dActive, dBehind, pending, dEnded, stdinOpen,
                 live, procs, exits, inTurn, stored, viewVars, accepted, failed, delivered,
                 interrupts, droppedStop>>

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
                 [] ev[1] = "relaunched" -> handBack({"delivered"})
                 [] OTHER -> chip
     /\ held' = CASE ev[1] = "echo" -> held \ {ev[2]}
                 [] ev[1] = "exited" -> held \ toldSet
                 [] OTHER -> held
     /\ failed' = IF ev[1] = "exited" THEN failed \cup (held \cap toldSet) ELSE failed
     /\ dropped' = CASE ev[1] = "declined" -> dropped \cup {ev[2]}
                    [] ev[1] \in {"turnDone", "exited"} -> {}
                    [] OTHER -> dropped
     /\ resendDue' = IF ev[1] = "turnDone" THEN dropped \cap held ELSE {}
  /\ UNCHANGED <<agyVars, dNextId, dActive, dBehind, pending, dEnded, stdinOpen,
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
  /\ vLive /\ live
  /\ vSeq' = SetToSeq(pending \cap stored)
  /\ streaming' = (inTurn /\ pending \cap stored = {})
  /\ UNCHANGED <<heldVars, agyVars, driverVars, live, procs, exits, inTurn, stored,
                 vLive, clicked, chip, sends, accepted, failed, delivered,
                 interrupts, droppedStop>>

ClientRestart ==
  /\ restarts < MaxRestarts
  /\ restarts' = restarts + 1
  /\ vLive' = live /\ streaming' = (live /\ inTurn)
  /\ vSeq' = IF live THEN SetToSeq(pending \cap stored) ELSE <<>>
  /\ UNCHANGED <<heldVars, agyVars, driverVars, live, procs, exits, inTurn, stored,
                 clicked, chip, sends, accepted, failed, delivered, interrupts, droppedStop,
                 dropped, resendDue, stopped, checking, checkProc>>

\* ResumeSession: session/load in a fresh agy acp process and driver, Relaunched;
\* held::resend sends each held message once to the idle driver.
ClientResume ==
  LET again == held \ resent
      lost == held \cap resent
      againSeq == SetToSeq(again)
      f == BuildFlush(againSeq, 1, <<>>, <<<<"relaunched">>>>)
  IN
  /\ ~vLive /\ ~live /\ procs < MaxProcs
  /\ alive' = TRUE /\ busy' = FALSE /\ curId' = 0 /\ cOpen' = {}
  /\ pipe' = f[4]
  /\ out' = <<>>
  /\ dNextId' = f[1] /\ dActive' = f[2] /\ dBehind' = <<>> /\ pending' = {}
  /\ dEnded' = FALSE /\ stdinOpen' = TRUE
  /\ bus' = f[3] /\ dOwed' = <<>>
  /\ live' = TRUE /\ procs' = procs + 1 /\ vLive' = TRUE
  /\ held' = again /\ resent' = resent \cup again
  /\ failed' = failed \cup (lost \cap toldSet)
  /\ UNCHANGED <<asked, otherTools, promptErrs, exits, inTurn, stored, streaming, vSeq, clicked,
                 chip, sends, toldSet, accepted, delivered, interrupts, droppedStop>>

(* ---- the rules ---- *)

Quiet ==
  /\ out = <<>> /\ bus = <<>> /\ resendDue = {} /\ checking = {}
  /\ alive => (~busy /\ pipe = <<>>)

Done == Quiet /\ UNCHANGED vars

Frame(A) == A /\ UNCHANGED <<dropped, resendDue, stopped, checking, checkProc, restarts>>

Owes(A) == A /\ UNCHANGED dOwed

Next ==
  \/ \E m \in Composer : Owes(ClientSend(m))
  \/ \E m \in Agent : Owes(AgentCheck(m) \/ AgentHold(m))
  \/ \E r \in Asks : Owes(Frame(ClientAnswer(r) \/ AgentAnswer(r) \/ AgyAsk(r)))
  \/ Owes(Interrupt)
  \/ Owes(Frame(AgyRead \/ AgyRefuseAfterAnswer \/ AgyRefuseCancelling \/ AgyOtherTool \/ AgyFinish \/ AgyPromptErr \/ AgyExit))
  \/ Frame(DriverRead \/ DriverStepEnds \/ ClientResume) \/ Owes(Frame(ClientReload))
  \/ Owes(Relay \/ RelayResend \/ ClientRestart) \/ Done

Spec == Init /\ [][Next]_vars

OnItsWay(m) ==
  \/ alive /\ (\E i \in 1..Len(pipe) : pipe[i][1] = "prompt" /\ pipe[i][3] = m)
  \/ alive /\ InSeq(m, dBehind)
  \/ InSeq(<<"echo", m>>, bus)
  \/ InSeq(m, dOwed)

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

SenderTold == (Quiet /\ ~live) => held \cap toldSet = {}

TurnProgress ==
  Quiet => /\ ~inTurn /\ ~streaming
           /\ alive => (dActive = <<>> /\ dBehind = <<>>)

AskResolution == Quiet => vOpen \subseteq cOpen

AskVisible == (out = <<>> /\ bus = <<>> /\ pipe = <<>>) => cOpen \subseteq vOpen

InterruptSafe ==
  (Quiet /\ interrupts > 0 /\ alive) =>
    /\ ~inTurn /\ ~streaming /\ dActive = <<>> /\ dBehind = <<>> /\ vOpen = {}

InterruptHonored == ~droppedStop

\* An end_turn never ends the turn while another prompt is active: agy goes on under that one.
NoEarlyTurnEnd ==
  \A i \in 1..Len(bus) : bus[i][1] = "turnDone" /\ bus[i][2] = "end_turn" => bus[i][3] = 0

\* An owed echo is logged before the turn's end or the exit, so nothing sends its message again.
OwedSettles == (dActive = <<>> \/ dEnded) => dOwed = <<>>

TypeOK ==
  /\ alive \in BOOLEAN /\ busy \in BOOLEAN /\ curId \in Nat
  /\ cOpen \subseteq Asks /\ asked \subseteq Asks /\ pending \subseteq Asks
  /\ promptErrs \in 0..MaxPromptErrs
  /\ dNextId \in Nat /\ dEnded \in BOOLEAN
  /\ \A i \in 1..Len(dActive) : dActive[i][5] \in BOOLEAN
  /\ vOpen \subseteq Asks /\ stored \subseteq Msgs \cup Asks
  /\ chip \in [Composer -> {"none", "delivered", "unechoed", "queued", "returned"}]
  /\ Range(dOwed) \subseteq Msgs
  /\ accepted \subseteq Msgs /\ failed \subseteq Msgs
  /\ held \subseteq Agent /\ resent \subseteq Agent /\ toldSet \subseteq Agent /\ checking \subseteq Agent
=============================================================================
