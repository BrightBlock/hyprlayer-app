---------------------------- MODULE FailedStart ----------------------------
(* A user's session start that never runs: prepare_start, the client leaving or the
   launch failing (record_failed_start's prompt and exit, two events through the
   session's actor), a harness stopped before its Init, the server stopping between
   any two of those steps or during its next startup, fail_unlaunched_sessions and
   settle_stale_sessions, and a person's Retry (SessionService::launch, which sends
   the prompt only when owes_first_turn). SKILL.md maps every action to the code. *)
EXTENDS Integers, Sequences

CONSTANTS Recovers,    \* FALSE is the code before the fix: startup skips a row with any event
          MaxStops,
          MaxRetries

VARIABLES
  server,      \* "up", "down", "recovered" (fail_unlaunched_sessions ran) before settling
  pending,     \* the prepared start waits in the server's memory for its launch call
  row,         \* sessions.state: "starting", "running", "idle" or "spawn_failed"
  log,         \* the stored events
  queue,       \* events sent to the actor and not yet stored
  harness,     \* "none", "starting" (no Init emitted) or "up"
  unprompted,  \* a Retry started a harness that never came up before, without the prompt
  stops,
  retries

vars == <<server, pending, row, log, queue, harness, unprompted, stops, retries>>

Has(event) == \E i \in 1..Len(log) : log[i] = event
Count(event) == Len(SelectSeq(log, LAMBDA e : e = event))

Init ==
  /\ server = "up" /\ pending = TRUE /\ row = "starting"
  /\ log = <<>> /\ queue = <<>> /\ harness = "none"
  /\ unprompted = FALSE /\ stops = 0 /\ retries = 0

\* The client left before its launch call, or the launch failed.
FailStart ==
  /\ server = "up" /\ pending
  /\ pending' = FALSE /\ queue' = <<"prompt", "exit">>
  /\ UNCHANGED <<server, row, log, harness, unprompted, stops, retries>>

Launch ==
  /\ server = "up" /\ pending
  /\ pending' = FALSE /\ harness' = "starting" /\ queue' = <<"prompt">>
  /\ UNCHANGED <<server, row, log, unprompted, stops, retries>>

HarnessUp ==
  /\ harness = "starting"
  /\ harness' = "up" /\ queue' = Append(queue, "init")
  /\ UNCHANGED <<server, pending, row, log, unprompted, stops, retries>>

\* The actor stores one event and its row change in one transaction.
Store ==
  /\ server = "up" /\ queue # <<>>
  /\ log' = Append(log, Head(queue)) /\ queue' = Tail(queue)
  /\ row' = CASE Head(queue) = "init" -> "running"
              [] Head(queue) = "exit" -> "spawn_failed"
              [] OTHER -> row
  /\ UNCHANGED <<server, pending, harness, unprompted, stops, retries>>

\* A clean stop or a crash, at any step: what the actor had not stored is gone.
Stop ==
  /\ stops < MaxStops
  /\ server' = "down" /\ stops' = stops + 1
  /\ pending' = FALSE /\ queue' = <<>> /\ harness' = "none"
  /\ UNCHANGED <<row, log, unprompted, retries>>

\* fail_unlaunched_sessions: append_failed_start is one transaction.
Recover ==
  /\ server = "down"
  /\ server' = "recovered"
  /\ IF row = "starting" /\ (log = <<>> \/ (Recovers /\ log = <<"prompt">>))
       THEN /\ row' = "spawn_failed"
            /\ log' = (IF log = <<>> THEN <<"prompt">> ELSE log) \o <<"exit">>
       ELSE UNCHANGED <<row, log>>
  /\ UNCHANGED <<pending, queue, harness, unprompted, stops, retries>>

Settle ==
  /\ server = "recovered"
  /\ server' = "up"
  /\ row' = IF row \in {"starting", "running"} THEN "idle" ELSE row
  /\ UNCHANGED <<pending, log, queue, harness, unprompted, stops, retries>>

OwesFirstTurn == ~Has("init") /\ Has("exit")

\* A replayed prompt is already in the log, so its echo is not stored again.
Retry ==
  /\ server = "up" /\ ~pending /\ queue = <<>> /\ harness = "none"
  /\ ~Has("init") /\ retries < MaxRetries
  /\ retries' = retries + 1
  /\ harness' = "starting" /\ row' = "running"
  /\ unprompted' = (unprompted \/ ~OwesFirstTurn)
  /\ UNCHANGED <<server, pending, log, queue, stops>>

Done == UNCHANGED vars

Next == FailStart \/ Launch \/ HarnessUp \/ Store \/ Stop \/ Recover \/ Settle
        \/ Retry \/ Done

Spec == Init /\ [][Next]_vars

\* A Retry of a start that never came up gives the harness the prompt.
RetrySendsPrompt == ~unprompted

\* Once nothing is in flight, a start that never came up says it failed.
FailureShown ==
  (server = "up" /\ ~pending /\ queue = <<>> /\ harness = "none" /\ ~Has("init"))
    => Has("exit")

\* Whatever stopped where, the log holds the prompt once.
PromptOnce == Count("prompt") <= 1 /\ (Has("exit") => Has("prompt"))

TypeOK ==
  /\ server \in {"up", "down", "recovered"} /\ pending \in BOOLEAN
  /\ row \in {"starting", "running", "idle", "spawn_failed"}
  /\ harness \in {"none", "starting", "up"} /\ unprompted \in BOOLEAN
  /\ stops \in Nat /\ retries \in Nat
=============================================================================
