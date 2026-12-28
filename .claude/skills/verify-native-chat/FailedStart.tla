---------------------------- MODULE FailedStart ----------------------------
(* A user's session start that never runs: prepare_start, the client leaving or the
   launch failing (record_failed_start's prompt and exit, two events through the
   session's actor), a harness launched whose Init is never stored, the server
   stopping or crashing between any two of those steps or during its next startup,
   reap_orphans, fail_unlaunched_sessions, settle_stale_sessions and the wakes a
   restart queues, and a person's Retry (SessionService::launch, which sends the prompt only
   when owes_first_turn, ends a leftover first and resumes or sets aside what it wrote). SKILL.md maps every action to the code. *)
EXTENDS Integers, Sequences

CONSTANTS Recovers,    \* FALSE is the code before the fix: startup skips a row with any event
          MaxStops,
          MaxRetries,
          Old          \* a Retry's rules left out: "leftover", "resume", "aside", "carry"

VARIABLES
  server,      \* "up", "down", "recovered" (fail_unlaunched_sessions ran) before settling
  pending,     \* the prepared start waits in the server's memory for its launch call
  row,         \* sessions.state: "starting", "running", "idle" or "spawn_failed"
  log,         \* the stored events
  queue,       \* events sent to the actor and not yet stored
  harness,     \* "none", "starting" (no Init emitted) or "up"
  orphan,      \* the harness outlived a server that crashed
  given,       \* the prompt was written to this harness and it has not read it
  left,        \* a harness startup could not end: "none", "given" (prompt unread) or "idle"
  transcript,  \* the row id's conversation file: "none", "bare" (no prompt in it) or "read"
  taken,       \* how often that conversation holds the prompt
  wake,        \* a pending_wakes row
  unprompted,  \* a Retry started a harness that never came up before, without the prompt
  alone,       \* the server relaunched, by itself, a start that never came up
  refused,     \* claude turned a Retry away: the id in use, or a conversation it cannot resume
  beside,      \* a harness was launched while another one ran
  stops,
  retries

started == <<harness, orphan, given, left>>
conversation == <<transcript, taken>>
faults == <<unprompted, alone, refused, beside>>
bounds == <<stops, retries>>
vars == <<server, pending, row, log, queue, started, conversation, wake, faults, bounds>>

Has(event) == \E i \in 1..Len(log) : log[i] = event
Count(event) == Len(SelectSeq(log, LAMBDA e : e = event))

Init ==
  /\ server = "up" /\ pending = TRUE /\ row = "starting"
  /\ log = <<>> /\ queue = <<>>
  /\ harness = "none" /\ orphan = FALSE /\ given = FALSE
  /\ left = "none" /\ transcript = "none" /\ taken = 0 /\ wake = FALSE
  /\ unprompted = FALSE /\ alone = FALSE /\ refused = FALSE /\ beside = FALSE /\ stops = 0 /\ retries = 0

\* The client left before its launch call, or the launch failed.
FailStart ==
  /\ server = "up" /\ pending
  /\ pending' = FALSE /\ queue' = <<"prompt", "exit">>
  /\ UNCHANGED <<server, row, log, started, conversation, wake, faults, bounds>>

Launch ==
  /\ server = "up" /\ pending
  /\ pending' = FALSE /\ queue' = <<"prompt">>
  /\ harness' = "starting" /\ given' = TRUE
  /\ UNCHANGED <<server, row, log, orphan, left, conversation, wake, faults, bounds>>

\* claude makes its conversation file before it reads the prompt.
Boots ==
  /\ harness = "starting" /\ transcript = "none"
  /\ transcript' = "bare"
  /\ UNCHANGED <<server, pending, row, log, queue, started, taken, wake, faults, bounds>>

\* An orphan comes up too: the prompt is in its pipe, and nobody reads its Init.
HarnessUp ==
  /\ harness = "starting" /\ transcript # "none"
  /\ harness' = "up" /\ transcript' = IF given THEN "read" ELSE transcript
  /\ taken' = taken + (IF given THEN 1 ELSE 0) /\ given' = FALSE
  /\ queue' = IF orphan THEN queue ELSE Append(queue, "init")
  /\ UNCHANGED <<server, pending, row, log, orphan, left, wake, faults, bounds>>

LeftoverGoesOn ==
  /\ left = "given"
  /\ IF transcript = "none" THEN transcript' = "bare" /\ UNCHANGED <<left, taken>>
       ELSE left' = "idle" /\ transcript' = "read" /\ taken' = taken + 1
  /\ UNCHANGED <<server, pending, row, log, queue, harness, orphan, given, wake, faults, bounds>>

\* The actor stores one event and its row change in one transaction.
Store ==
  /\ server = "up" /\ queue # <<>>
  /\ log' = Append(log, Head(queue)) /\ queue' = Tail(queue)
  /\ row' = CASE Head(queue) = "init" -> "running"
              [] Head(queue) = "exit" -> "spawn_failed"
              [] OTHER -> row
  /\ UNCHANGED <<server, pending, started, conversation, wake, faults, bounds>>

\* At any step, a restart's own included: what the actor had not stored is gone. A clean
\* stop kills the harness; a crash can leave it running.
Stop ==
  /\ stops < MaxStops
  /\ server' = "down" /\ stops' = stops + 1
  /\ pending' = FALSE /\ queue' = <<>>
  /\ \/ harness' = "none" /\ orphan' = FALSE /\ given' = FALSE
     \/ harness # "none" /\ orphan' = TRUE /\ UNCHANGED <<harness, given>>
  /\ UNCHANGED <<row, log, left, conversation, wake, faults, retries>>

\* reap_orphans and queue_orphan_wakes, then fail_unlaunched_sessions, whose append_failed_start
\* is one transaction. A harness that outlasts the hard kill keeps its pid row.
Recover ==
  /\ server = "down"
  /\ server' = "recovered"
  /\ harness' = "none" /\ orphan' = FALSE /\ given' = FALSE
  /\ left' \in {"none", IF ~orphan THEN left ELSE IF given THEN "given" ELSE "idle"}
  /\ IF row = "starting" /\ (log = <<>> \/ (Recovers /\ log = <<"prompt">>))
       THEN /\ row' = "spawn_failed"
            /\ log' = (IF log = <<>> THEN <<"prompt">> ELSE log) \o <<"exit">>
       ELSE UNCHANGED <<row, log>>
  /\ wake' = (wake \/ (orphan /\ Has("prompt")))
  /\ UNCHANGED <<pending, queue, conversation, faults, bounds>>

Settle ==
  /\ server = "recovered"
  /\ server' = "up"
  /\ row' = IF row \in {"starting", "running"} THEN "idle" ELSE row
  /\ wake' = (wake \/ (row \in {"starting", "running"} /\ Has("prompt")))
  /\ UNCHANGED <<pending, log, queue, started, conversation, faults, bounds>>

\* end_leftover: until the old harness is gone, a launch fails and starts nothing.
EndsLeftover ==
  IF "leftover" \in Old THEN beside' = (beside \/ left # "none") /\ UNCHANGED left
    ELSE left' = "none" /\ UNCHANGED beside

\* wake::check then wake_one: nothing for an ended row or one with no conversation.
Wake ==
  /\ server = "up" /\ wake
  /\ wake' = FALSE
  /\ IF harness = "none" /\ row # "spawn_failed" /\ Has("init")
       THEN /\ harness' = "up" /\ row' = "running"
            /\ alone' = (alone \/ ~Has("init")) /\ EndsLeftover
       ELSE UNCHANGED <<harness, row, alone, left, beside>>
  /\ UNCHANGED <<server, pending, log, queue, orphan, given, conversation, unprompted, refused, bounds>>

OwesFirstTurn == ~Has("init") /\ Has("exit")

Retriable ==
  /\ server = "up" /\ ~pending /\ queue = <<>> /\ harness = "none"
  /\ ~Has("init") /\ retries < MaxRetries

\* A replayed prompt is already in the log, so its echo is not stored again. A conversation that
\* holds the prompt is resumed with a line that says to carry on; one that does not is renamed,
\* since claude resumes no such file.
Retry ==
  /\ Retriable
  /\ transcript = "none" \/ "resume" \notin Old
  /\ transcript # "bare" \/ "aside" \notin Old
  /\ retries' = retries + 1 /\ EndsLeftover
  /\ harness' = "starting" /\ row' = "running"
  /\ given' = (OwesFirstTurn /\ (transcript # "read" \/ "carry" \in Old))
  /\ transcript' = IF transcript = "bare" THEN "none" ELSE transcript
  /\ unprompted' = (unprompted \/ (~OwesFirstTurn /\ transcript # "read"))
  /\ UNCHANGED <<server, pending, log, queue, orphan, taken, wake, alone, refused, stops>>

\* claude exits: "Session ID ... is already in use", or "No conversation found".
RetryRefused ==
  /\ Retriable
  /\ \/ "resume" \in Old /\ transcript # "none"
     \/ "aside" \in Old /\ transcript = "bare"
  /\ retries' = retries + 1 /\ refused' = TRUE
  /\ row' = "running" /\ queue' = <<"exit">>
  /\ UNCHANGED <<server, pending, log, started, conversation, wake, unprompted, alone, beside, stops>>

Done == UNCHANGED vars

Next == FailStart \/ Launch \/ Boots \/ HarnessUp \/ LeftoverGoesOn \/ Store \/ Stop \/ Recover \/ Settle
        \/ Wake \/ Retry \/ RetryRefused \/ Done

Spec == Init /\ [][Next]_vars

\* A Retry of a start that never came up gives the harness the prompt, or the conversation with it.
RetrySendsPrompt == ~unprompted

\* Once nothing is in flight, a start that never came up says it failed.
FailureShown ==
  (server = "up" /\ ~pending /\ queue = <<>> /\ harness = "none" /\ ~Has("init"))
    => Has("exit")

\* Whatever stopped where, the log holds the prompt once.
PromptOnce == Count("prompt") <= 1 /\ (Has("exit") => Has("prompt"))

\* No harness conversation is given the prompt twice.
TakenOnce == taken <= 1

\* Only a person starts again a start that never came up.
NeverAlone == ~alone

\* A Retry starts a harness, whatever the last one left behind.
RetryGoesThrough == ~refused

\* No two harnesses work in one worktree.
OneHarness == ~beside

TypeOK ==
  /\ server \in {"up", "down", "recovered"} /\ pending \in BOOLEAN
  /\ row \in {"starting", "running", "idle", "spawn_failed"}
  /\ harness \in {"none", "starting", "up"} /\ orphan \in BOOLEAN /\ given \in BOOLEAN
  /\ left \in {"none", "given", "idle"} /\ transcript \in {"none", "bare", "read"} /\ taken \in Nat /\ wake \in BOOLEAN
  /\ unprompted \in BOOLEAN /\ alone \in BOOLEAN /\ refused \in BOOLEAN /\ beside \in BOOLEAN
  /\ stops \in Nat /\ retries \in Nat
=============================================================================
