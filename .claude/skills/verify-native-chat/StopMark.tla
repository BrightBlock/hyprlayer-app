------------------------------ MODULE StopMark ------------------------------
\* How ClaudeDriver remembers a stop, so a turn that a background command's end or a notice from
\* hyprlayer starts is told not to go on with the stopped work: driver.rs's `Stop`, the prompt
\* hook, and the two pipes.
EXTENDS Naturals, Sequences

CONSTANTS MaxMsgs, MaxStops, MaxEnds, MaxRestarts,
          EndsStop,  \* the prompts the driver lets end a stop: only Instructions is right
          LogEnds    \* the ones a restart reads as its end in the log (stop_stands): the same

\* What a message is. "person" stands for what a person types or a goal's step, "agent" for
\* another session's message, which the log holds only as claude taking it in. "command" is one claude answers itself, asking no hook
\* (/context, /compact, /cost). "wake" is the notice a restart sends.
Sent == {"person", "agent", "notice", "command"}
Instructions == {"person", "agent"}

VARIABLES
  stdin, stdout,   \* the pipes, oldest line first
  running,         \* claude runs a turn
  asking,          \* claude waits for the hook's answer to `prompt`
  prompt,          \* what the last prompt given to the model holds: message kinds, or "background"
  hookId,          \* the last hook request's id
  queued,          \* messages claude has read and not taken in
  ended,           \* background commands that ended and have no turn yet
  hookedC,         \* claude has the hook
  stands, hookedD, \* the driver's `Stop`
  logged,          \* what the log says of the stop
  stopped,         \* truth: a turn was cut and no new instruction has reached the model since
  missed, wrong,   \* a prompt after a stop got no reminder; one got it that should not
  sent, stops, ends, restarts

vars == <<stdin, stdout, running, asking, prompt, hookId, queued, ended, hookedC, stands,
          hookedD, logged, stopped, missed, wrong, sent, stops, ends, restarts>>

Has(q, kind) == \E i \in 1..Len(q) : q[i].k = kind
Line(kind) == [k |-> kind]

Init ==
  /\ stdin = <<>> /\ stdout = <<>> /\ queued = <<>>
  /\ running = FALSE /\ asking = FALSE /\ prompt = {} /\ hookId = 0 /\ ended = 0
  /\ hookedC = FALSE /\ stands = FALSE /\ hookedD = FALSE
  /\ logged = FALSE /\ stopped = FALSE /\ missed = FALSE /\ wrong = FALSE
  /\ sent = 0 /\ stops = 0 /\ ends = 0 /\ restarts = 0

Send(kind) ==
  /\ sent < MaxMsgs
  /\ sent' = sent + 1
  /\ stdin' = Append(stdin, Line(kind))
  /\ UNCHANGED <<stdout, running, asking, prompt, hookId, queued, ended, hookedC, stands, hookedD,
                 logged, stopped, missed, wrong, stops, ends, restarts>>

\* `interrupt`, whether or not a turn runs: the first one registers the hook just before it.
Stop ==
  /\ stops < MaxStops
  /\ stops' = stops + 1
  /\ hookedD' = TRUE
  /\ stdin' = stdin \o (IF hookedD THEN <<>> ELSE <<Line("hook")>>) \o <<Line("interrupt")>>
  /\ UNCHANGED <<stdout, running, asking, prompt, hookId, queued, ended, hookedC, stands, logged, stopped,
                 missed, wrong, sent, ends, restarts>>

\* `read_and_wait`, one line.
DriverReads ==
  /\ stdout # <<>>
  /\ LET line == Head(stdout) IN
     /\ stdout' = Tail(stdout)
     /\ stands' = CASE line.k = "cut" -> TRUE
                    [] line.k \in {"ask", "started"} -> stands /\ line.prompt \cap EndsStop = {}
                    [] OTHER -> stands
     /\ stdin' = IF line.k = "ask"
                 THEN Append(stdin, [k |-> "answer", id |-> line.id, remind |-> stands'])
                 ELSE stdin
  /\ UNCHANGED <<running, asking, prompt, hookId, queued, ended, hookedC, hookedD, logged, stopped,
                 missed, wrong, sent, stops, ends, restarts>>

\* The model is given a prompt, once the hook has answered.
Prompt(holds) ==
  /\ running' = TRUE
  /\ prompt' = holds
  /\ asking' = hookedC
  /\ hookId' = hookId + 1
  /\ stdout' = IF hookedC THEN Append(stdout, [k |-> "ask", id |-> hookId + 1, prompt |-> holds])
               ELSE stdout
  /\ stopped' = (stopped /\ holds \cap Instructions = {})
  /\ logged' = (logged /\ holds \cap LogEnds = {})
  /\ missed' = (missed \/ (~hookedC /\ stopped'))

\* The messages waiting ahead of the next command join into one prompt. It opens a turn, or
\* steers the one that runs.
TakeIn ==
  /\ ~asking /\ queued # <<>> /\ Head(queued).k # "command"
  /\ LET n == CHOOSE n \in 1..Len(queued) :
                /\ \A i \in 1..n : queued[i].k # "command"
                /\ n = Len(queued) \/ queued[n + 1].k = "command"
     IN /\ Prompt({queued[i].k : i \in 1..n})
        /\ queued' = SubSeq(queued, n + 1, Len(queued))
  /\ UNCHANGED <<stdin, ended, hookedC, stands, hookedD, wrong, sent, stops, ends, restarts>>

RunCommand ==
  /\ ~running /\ queued # <<>> /\ Head(queued).k = "command"
  /\ queued' = Tail(queued)
  /\ running' = TRUE
  /\ stdout' = Append(stdout, [k |-> "started", prompt |-> {"command"}])
  /\ UNCHANGED <<stdin, asking, prompt, hookId, ended, hookedC, stands, hookedD, logged, stopped, missed,
                 wrong, sent, stops, ends, restarts>>

\* A resumed claude has no background command until its first turn starts one.
BackgroundEnds ==
  /\ ends < MaxEnds /\ ~Has(stdin, "wake")
  /\ ends' = ends + 1
  /\ ended' = ended + 1
  /\ UNCHANGED <<stdin, stdout, running, asking, prompt, hookId, queued, hookedC, stands, hookedD,
                 logged, stopped, missed, wrong, sent, stops, restarts>>

BeginBackground ==
  /\ ~running /\ ended > 0
  /\ ended' = ended - 1
  /\ Prompt({"background"})
  /\ UNCHANGED <<stdin, queued, hookedC, stands, hookedD, wrong, sent, stops, ends, restarts>>

EndTurn ==
  /\ running /\ ~asking
  /\ running' = FALSE
  /\ UNCHANGED <<stdin, stdout, asking, prompt, hookId, queued, ended, hookedC, stands, hookedD,
                 logged, stopped, missed, wrong, sent, stops, ends, restarts>>

ClaudeReads ==
  /\ stdin # <<>>
  /\ LET line == Head(stdin)
         cut == line.k = "interrupt" /\ running
         answered == asking /\ line.k = "answer" /\ line.id = hookId
     IN
     /\ stdin' = Tail(stdin)
     /\ queued' = IF line.k \in Sent \cup {"wake"} THEN Append(queued, line) ELSE queued
     /\ hookedC' = (hookedC \/ line.k = "hook")
     /\ running' = (running /\ ~cut)
     /\ asking' = (asking /\ ~cut /\ ~answered)
     /\ stdout' = IF cut THEN Append(stdout, Line("cut")) ELSE stdout
     /\ stopped' = (stopped \/ cut)
     /\ logged' = (logged \/ cut)
     /\ missed' = (missed \/ (answered /\ stopped /\ ~line.remind))
     /\ wrong' = (wrong \/ (answered /\ ~stopped /\ line.remind))
  /\ UNCHANGED <<prompt, hookId, ended, stands, hookedD, sent, stops, ends, restarts>>

\* The server restarts with everything stored, and wakes the session (`stay_stopped`, then the wake).
Restart ==
  /\ restarts < MaxRestarts /\ stdin = <<>> /\ stdout = <<>>
  /\ restarts' = restarts + 1
  /\ running' = FALSE /\ asking' = FALSE /\ queued' = <<>> /\ ended' = 0 /\ hookedC' = FALSE
  /\ stands' = logged /\ hookedD' = logged
  /\ stdin' = (IF logged THEN <<Line("hook")>> ELSE <<>>) \o <<Line("wake")>>
  /\ UNCHANGED <<stdout, prompt, hookId, logged, stopped, missed, wrong, sent, stops, ends>>

Done ==
  /\ stdin = <<>> /\ stdout = <<>> /\ ~running /\ queued = <<>> /\ ended = 0
  /\ UNCHANGED vars

Next == \/ \E kind \in Sent : Send(kind)
        \/ Stop \/ DriverReads \/ TakeIn \/ RunCommand \/ BackgroundEnds \/ BeginBackground
        \/ EndTurn \/ ClaudeReads \/ Restart \/ Done

Spec == Init /\ [][Next]_vars

TypeOK ==
  /\ {running, asking, hookedC, stands, hookedD, logged, stopped, missed, wrong} \subseteq BOOLEAN
  /\ prompt \subseteq Sent \cup {"wake", "background"}
  /\ hookId \in Nat /\ ended \in 0..MaxEnds
  /\ sent \in 0..MaxMsgs /\ stops \in 0..MaxStops
  /\ ends \in 0..MaxEnds /\ restarts \in 0..MaxRestarts

StopRemembered == ~missed
NoFalseReminder == ~wrong
\* No prompt waits for a hook answer that is not on its way.
HookAnswered == asking => \/ \E i \in 1..Len(stdout) : stdout[i].k = "ask" /\ stdout[i].id = hookId
                          \/ \E i \in 1..Len(stdin) : stdin[i].k = "answer" /\ stdin[i].id = hookId
=============================================================================
