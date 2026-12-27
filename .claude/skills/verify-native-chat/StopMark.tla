------------------------------ MODULE StopMark ------------------------------
\* How ClaudeDriver remembers a stop, so a turn a background command's end starts is told not
\* to go on with the stopped work: driver.rs's `Stop`, the prompt hook, and the two pipes.
EXTENDS Naturals, Sequences

CONSTANTS MaxMsgs, MaxStops, MaxNotices, MaxRestarts

VARIABLES
  stdin, stdout,   \* the pipes, oldest line first
  turn,            \* claude's turn: "none", "msg" or "notice"
  asking,          \* claude waits for the hook's answer before that turn runs
  hookId,          \* the last turn's hook request id
  queued,          \* messages claude has read and not begun
  ended,           \* background commands that ended and have no turn yet
  hookedC,         \* claude has the hook
  busy, stands, hookedD,       \* the driver's inbox and its `Stop`
  stopped,         \* truth: a turn was cut and nobody's message has begun since
  missed, wrong,   \* a notice turn ran without its reminder; a turn got one it should not
  sent, stops, notices, restarts

vars == <<stdin, stdout, turn, asking, hookId, queued, ended, hookedC, busy, stands,
          hookedD, stopped, missed, wrong, sent, stops, notices, restarts>>

Has(q, kind) == \E i \in 1..Len(q) : q[i].k = kind
Line(kind) == [k |-> kind]
PersonWaits == Has(stdin, "person") \/ Has(queued, "person")

Init ==
  /\ stdin = <<>> /\ stdout = <<>> /\ queued = <<>>
  /\ turn = "none" /\ asking = FALSE /\ hookId = 0 /\ ended = 0 /\ hookedC = FALSE
  /\ busy = FALSE /\ stands = FALSE /\ hookedD = FALSE
  /\ stopped = FALSE /\ missed = FALSE /\ wrong = FALSE
  /\ sent = 0 /\ stops = 0 /\ notices = 0 /\ restarts = 0

\* `send`: an idle driver takes the message in at once.
Send ==
  /\ sent < MaxMsgs
  /\ sent' = sent + 1
  /\ stdin' = Append(stdin, Line("person"))
  /\ busy' = TRUE
  /\ stands' = (stands /\ busy)
  /\ UNCHANGED <<stdout, turn, asking, hookId, queued, ended, hookedC, hookedD, stopped,
                 missed, wrong, stops, notices, restarts>>

\* `interrupt`: the first one registers the hook just before it.
Stop ==
  /\ stops < MaxStops /\ busy
  /\ stops' = stops + 1
  /\ hookedD' = TRUE
  /\ stdin' = stdin \o (IF hookedD THEN <<>> ELSE <<Line("hook")>>) \o <<Line("interrupt")>>
  /\ UNCHANGED <<stdout, turn, asking, hookId, queued, ended, hookedC, busy, stands, stopped,
                 missed, wrong, sent, notices, restarts>>

\* `read_and_wait`, one line.
DriverReads ==
  /\ stdout # <<>>
  /\ LET line == Head(stdout) IN
     /\ stdout' = Tail(stdout)
     /\ busy' = CASE line.k \in {"started", "wake", "init"} -> TRUE
                  [] line.k \in {"done", "cut"} -> FALSE
                  [] OTHER -> busy
     /\ stands' = CASE line.k = "started" -> FALSE
                    [] line.k = "cut" -> TRUE
                    [] OTHER -> stands
     /\ stdin' = IF line.k = "ask"
                 THEN Append(stdin, [k |-> "answer", id |-> line.id, remind |-> line.notice /\ stands])
                 ELSE stdin
  /\ UNCHANGED <<turn, asking, hookId, queued, ended, hookedC, hookedD, stopped, missed, wrong,
                 sent, stops, notices, restarts>>

Begin(kind, first) ==
  /\ turn' = kind
  /\ asking' = hookedC
  /\ hookId' = hookId + 1
  /\ stdout' = stdout \o first \o
       (IF hookedC THEN <<[k |-> "ask", id |-> hookId + 1, notice |-> kind = "notice"]>>
        ELSE <<Line("init")>>)

BeginMessage ==
  /\ turn = "none" /\ queued # <<>>
  /\ queued' = Tail(queued)
  /\ LET person == Head(queued).k = "person" IN
     /\ Begin("msg", <<Line(IF person THEN "started" ELSE "wake")>>)
     /\ stopped' = (stopped /\ ~person)
  /\ UNCHANGED <<stdin, ended, hookedC, busy, stands, hookedD, missed, wrong, sent, stops,
                 notices, restarts>>

\* A resumed claude has no background command until its first turn starts one.
BackgroundEnds ==
  /\ notices < MaxNotices /\ ~Has(stdin, "wake")
  /\ notices' = notices + 1
  /\ ended' = ended + 1
  /\ UNCHANGED <<stdin, stdout, turn, asking, hookId, queued, hookedC, busy, stands, hookedD,
                 stopped, missed, wrong, sent, stops, restarts>>

BeginNotice ==
  /\ turn = "none" /\ ended > 0
  /\ ended' = ended - 1
  /\ Begin("notice", <<>>)
  /\ missed' = (missed \/ (~hookedC /\ stopped /\ ~PersonWaits))
  /\ UNCHANGED <<stdin, queued, hookedC, busy, stands, hookedD, stopped, wrong, sent, stops,
                 notices, restarts>>

EndTurn ==
  /\ turn # "none" /\ ~asking
  /\ turn' = "none"
  /\ stdout' = Append(stdout, Line("done"))
  /\ UNCHANGED <<stdin, asking, hookId, queued, ended, hookedC, busy, stands, hookedD, stopped,
                 missed, wrong, sent, stops, notices, restarts>>

ClaudeReads ==
  /\ stdin # <<>>
  /\ LET line == Head(stdin)
         cut == line.k = "interrupt" /\ turn # "none"
         answered == asking /\ line.k = "answer" /\ line.id = hookId
     IN
     /\ stdin' = Tail(stdin)
     /\ queued' = IF line.k \in {"person", "wake"} THEN Append(queued, line) ELSE queued
     /\ hookedC' = (hookedC \/ line.k = "hook")
     /\ turn' = IF cut THEN "none" ELSE turn
     /\ asking' = (asking /\ ~cut /\ ~answered)
     /\ stdout' = stdout \o (IF cut THEN <<Line("cut")>> ELSE IF answered THEN <<Line("init")>> ELSE <<>>)
     /\ stopped' = (stopped \/ cut)
     /\ missed' = (missed \/ (answered /\ turn = "notice" /\ stopped /\ ~line.remind /\ ~PersonWaits))
     /\ wrong' = (wrong \/ (answered /\ line.remind /\ (turn # "notice" \/ ~stopped)))
  /\ UNCHANGED <<hookId, ended, busy, stands, hookedD, sent, stops, notices, restarts>>

\* The server restarts with everything stored, and wakes the session (`stay_stopped`, then the wake).
Restart ==
  /\ restarts < MaxRestarts /\ stdin = <<>> /\ stdout = <<>>
  /\ restarts' = restarts + 1
  /\ turn' = "none" /\ asking' = FALSE /\ queued' = <<>> /\ ended' = 0 /\ hookedC' = FALSE
  /\ busy' = TRUE /\ stands' = stopped /\ hookedD' = stopped
  /\ stdin' = (IF stopped THEN <<Line("hook")>> ELSE <<>>) \o <<Line("wake")>>
  /\ UNCHANGED <<stdout, hookId, stopped, missed, wrong, sent, stops, notices>>

Done ==
  /\ stdin = <<>> /\ stdout = <<>> /\ turn = "none" /\ queued = <<>> /\ ended = 0
  /\ UNCHANGED vars

Next == \/ Send \/ Stop \/ DriverReads \/ BeginMessage \/ BackgroundEnds \/ BeginNotice
        \/ EndTurn \/ ClaudeReads \/ Restart \/ Done

Spec == Init /\ [][Next]_vars

TypeOK ==
  /\ turn \in {"none", "msg", "notice"}
  /\ {asking, hookedC, busy, stands, hookedD, stopped, missed, wrong} \subseteq BOOLEAN
  /\ hookId \in Nat /\ ended \in 0..MaxNotices
  /\ sent \in 0..MaxMsgs /\ stops \in 0..MaxStops
  /\ notices \in 0..MaxNotices /\ restarts \in 0..MaxRestarts

StopRemembered == ~missed
NoFalseReminder == ~wrong
\* No turn waits for a hook answer that is not on its way.
HookAnswered == asking => \/ \E i \in 1..Len(stdout) : stdout[i].k = "ask" /\ stdout[i].id = hookId
                          \/ \E i \in 1..Len(stdin) : stdin[i].k = "answer" /\ stdin[i].id = hookId
=============================================================================
