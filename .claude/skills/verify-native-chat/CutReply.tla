------------------------------ MODULE CutReply ------------------------------
(* The text of one session's replies on their way to the log: deltas the relay passes to the
   actor (ActorState.in_flight), the pieces of an unfinished reply the actor saves every
   REPLY_SAVED_EVERY (partial_replies), a reply's end storing the whole of it, the harness
   exiting mid-reply, a rewind while it writes, the server killed or stopped at any step, and
   the next start turning what was saved into the reply the log keeps (settle_partial_replies).
   SKILL.md maps every action to the code. *)
EXTENDS Integers, Sequences, FiniteSets

CONSTANTS Replies,   \* replies the harness writes, one after another
          Len_,      \* deltas in a whole reply
          MaxDeaths  \* kills and stops of the server

VARIABLES
  server,   \* "up", "stopping", "down", or "starting" (its database open, nothing settled yet)
  harness,  \* a harness runs
  reply,    \* the reply being written, or the next one
  sent,     \* deltas of it the harness has written
  queued,   \* those the actor has yet to read
  got,      \* in_flight.text
  rewound,  \* rewound_mid_turn: what the harness writes is of the turn a rewind removed
  saved,    \* in_flight.saved
  pieces,   \* partial_replies: <<reply, start, end>>
  log,      \* the stored replies: <<reply, deltas>>
  deaths,
  \* the rules' bookkeeping: the deltas of each reply the database has held, those the server had
  \* read when it was asked to stop, and the replies a turn's end or a rewind let go
  held, owed, letGo

vars == <<server, harness, reply, sent, queued, got, rewound, saved, pieces, log, deaths, held, owed, letGo>>
rules == <<held, owed, letGo>>
Rs == 1..Replies

Init ==
  /\ server = "up" /\ harness = TRUE /\ reply = 1 /\ sent = 0 /\ queued = 0
  /\ got = 0 /\ rewound = FALSE /\ saved = 0 /\ pieces = {} /\ log = <<>> /\ deaths = 0
  /\ held = [r \in Rs |-> 0] /\ owed = [r \in Rs |-> 0] /\ letGo = {}

Next1 == reply + 1

\* A saved piece takes the place of one that starts where it does.
Save(r) ==
  /\ pieces' = IF got = saved THEN pieces
               ELSE {p \in pieces : p[2] /= saved} \cup {<<r, saved, got>>}
  /\ held' = [held EXCEPT ![r] = IF got > @ THEN got ELSE @]

\* The harness writes a delta, and the relay passes it on.
Delta ==
  /\ server = "up" /\ harness /\ reply <= Replies /\ sent < Len_
  /\ sent' = sent + 1 /\ queued' = queued + 1
  /\ UNCHANGED <<server, harness, reply, got, rewound, saved, pieces, log, deaths, rules>>

ActorReads ==
  /\ server \in {"up", "stopping"} /\ queued > 0
  /\ got' = (IF rewound THEN got ELSE got + 1) /\ queued' = queued - 1
  /\ UNCHANGED <<server, harness, reply, sent, rewound, saved, pieces, log, deaths, rules>>

\* save_due: only what is new since the last piece.
SaveDue ==
  /\ server = "up" /\ reply <= Replies /\ got > saved
  /\ Save(reply) /\ saved' = got
  /\ UNCHANGED <<server, harness, reply, sent, queued, got, rewound, log, deaths, owed, letGo>>

Fresh == reply' = Next1 /\ sent' = 0 /\ queued' = 0 /\ got' = 0 /\ saved' = 0

\* The whole reply's row and the end of its pieces are one transaction (apply_row_mutation). The whole
\* of a reply a rewind removed is not stored, and the removed turn can go on to another one.
Ends ==
  /\ server = "up" /\ harness /\ reply <= Replies /\ sent = Len_ /\ queued = 0
  /\ IF rewound
       THEN letGo' = letGo \cup {reply} /\ UNCHANGED <<log, pieces, held>>
       ELSE /\ log' = Append(log, <<reply, Len_>>) /\ pieces' = {}
            /\ held' = [held EXCEPT ![reply] = Len_] /\ UNCHANGED letGo
  /\ Fresh /\ UNCHANGED <<server, harness, rewound, deaths, owed>>

\* A turn can end with no reply stored after deltas (the harness took it back).
TurnEnds ==
  /\ server = "up" /\ harness /\ reply <= Replies /\ sent > 0 /\ queued = 0
  /\ pieces' = {} /\ letGo' = letGo \cup {reply}
  /\ Fresh /\ UNCHANGED <<server, harness, rewound, log, deaths, held, owed>>

\* The harness exits with the server up: what it had written is stored ahead of its exit.
HarnessExits ==
  /\ server = "up" /\ harness /\ reply <= Replies /\ queued = 0
  /\ harness' = FALSE /\ rewound' = FALSE
  /\ IF got > 0
       THEN /\ log' = Append(log, <<reply, got>>) /\ pieces' = {}
            /\ held' = [held EXCEPT ![reply] = got]
       ELSE UNCHANGED <<log, pieces, held>>
  /\ IF sent > 0 THEN Fresh ELSE UNCHANGED <<reply, sent, queued, got, saved>>
  /\ UNCHANGED <<server, deaths, owed, letGo>>

\* A resume, or the restart's wake: the next reply is a new one.
Resumes ==
  /\ server = "up" /\ ~harness
  /\ harness' = TRUE
  /\ UNCHANGED <<server, reply, sent, queued, got, rewound, saved, pieces, log, deaths, rules>>

\* rewind_session cuts the log and the pieces in one transaction, with no harness running.
Rewinds ==
  /\ server = "up" /\ ~harness /\ log /= <<>>
  /\ log' = SubSeq(log, 1, Len(log) - 1) /\ pieces' = {}
  /\ letGo' = letGo \cup {log[Len(log)][1]}
  /\ UNCHANGED <<server, harness, reply, sent, queued, got, rewound, saved, deaths, held, owed>>

\* The same while a harness writes: what it had sent is read first and goes with the cut. It writes on
\* until it is killed (HarnessExits) or, rewound live, until it starts another turn (StartsAnew).
RewindsMidReply ==
  /\ server = "up" /\ harness /\ reply <= Replies /\ sent > 0
  /\ pieces' = {} /\ got' = 0 /\ saved' = 0 /\ queued' = 0 /\ rewound' = TRUE
  /\ letGo' = letGo \cup {reply}
  /\ UNCHANGED <<server, harness, reply, sent, log, deaths, held, owed>>

\* The removed turn's end, an `Init` or a message, behind everything that turn wrote.
StartsAnew ==
  /\ server = "up" /\ harness /\ rewound /\ queued = 0
  /\ rewound' = FALSE
  /\ IF sent > 0 THEN Fresh /\ letGo' = letGo \cup {reply}
                 ELSE UNCHANGED <<reply, sent, queued, got, saved, letGo>>
  /\ UNCHANGED <<server, harness, pieces, log, deaths, held, owed>>

\* SIGKILL at any step, recovery included: what is in memory goes. What the harness writes after
\* that reaches no one.
Killed ==
  /\ server /= "down" /\ deaths < MaxDeaths
  /\ server' = "down" /\ deaths' = deaths + 1 /\ harness' = FALSE /\ rewound' = FALSE
  /\ IF sent > 0 THEN Fresh ELSE UNCHANGED <<reply, sent, queued, got, saved>>
  \* a stop the server did not live to finish owes nothing
  /\ owed' = IF server = "stopping" /\ reply <= Replies THEN [owed EXCEPT ![reply] = 0] ELSE owed
  /\ UNCHANGED <<pieces, log, held, letGo>>

\* A clean stop kills the harnesses first (kill_all_blocking), then asks each actor to save.
Stops ==
  /\ server = "up" /\ deaths < MaxDeaths
  /\ server' = "stopping" /\ deaths' = deaths + 1 /\ harness' = FALSE
  /\ owed' = IF reply <= Replies THEN [owed EXCEPT ![reply] = IF rewound THEN 0 ELSE got + queued] ELSE owed
  /\ UNCHANGED <<reply, sent, queued, got, rewound, saved, pieces, log, held, letGo>>

\* The exit of the killed harness: its actor saves, and stores no reply, since the database may close.
StoppedExit ==
  /\ server = "stopping" /\ reply <= Replies /\ got > saved /\ queued = 0
  /\ Save(reply) /\ saved' = got
  /\ UNCHANGED <<server, harness, reply, sent, queued, got, rewound, log, deaths, owed, letGo>>

\* save_replies: each actor reads what it was sent, then saves; then the server is gone.
StopSaves ==
  /\ server = "stopping" /\ queued = 0
  /\ IF reply <= Replies THEN Save(reply) ELSE UNCHANGED <<pieces, held>>
  /\ server' = "down" /\ rewound' = FALSE
  /\ IF sent > 0 THEN Fresh ELSE UNCHANGED <<reply, sent, queued, got, saved>>
  /\ UNCHANGED <<harness, log, deaths, owed, letGo>>

Starts ==
  /\ server = "down" /\ server' = "starting"
  /\ UNCHANGED <<harness, reply, sent, queued, got, rewound, saved, pieces, log, deaths, rules>>

RECURSIVE Sum(_)
Sum(S) == IF S = {} THEN 0 ELSE LET p == CHOOSE x \in S : TRUE IN (p[3] - p[2]) + Sum(S \ {p})

\* settle_partial_replies: the pieces become one stored reply and are dropped, in one transaction,
\* before any session runs.
Settles ==
  /\ server = "starting"
  /\ server' = "up"
  /\ log' = IF pieces = {} THEN log
            ELSE Append(log, <<(CHOOSE p \in pieces : TRUE)[1], Sum(pieces)>>)
  /\ pieces' = {}
  /\ UNCHANGED <<harness, reply, sent, queued, got, rewound, saved, deaths, rules>>

Done == server = "up" /\ deaths = MaxDeaths /\ reply > Replies /\ UNCHANGED vars

Next ==
  \/ Delta \/ ActorReads \/ SaveDue \/ Ends \/ TurnEnds \/ HarnessExits \/ Resumes \/ Rewinds
  \/ RewindsMidReply \/ StartsAnew
  \/ Killed \/ Stops \/ StoppedExit \/ StopSaves \/ Starts \/ Settles \/ Done

Spec == Init /\ [][Next]_vars

Stored(r) == {i \in 1..Len(log) : log[i][1] = r}
Over(r) == server = "up" /\ r < reply /\ r \notin letGo

\* A reply is in the log once at most, whole or cut.
ReplyOnce == \A r \in Rs : Cardinality(Stored(r)) <= 1

\* What the database held of a reply is in the log once the server is back.
SavedIsKept == \A r \in Rs : (Over(r) /\ held[r] > 0) => \E i \in Stored(r) : log[i][2] = held[r]

\* A clean stop loses nothing the server had been sent.
StopLosesNothing == \A r \in Rs : (Over(r) /\ owed[r] > 0) => \E i \in Stored(r) : log[i][2] >= owed[r]

\* What a rewind removed, or a turn's end let go, never comes back.
LetGoStays == \A r \in letGo : Stored(r) = {}

\* No piece outlives its reply: while the server runs, each belongs to the one being written.
NoneLeftOver == server = "up" => \A p \in pieces : p[1] = reply /\ p[3] <= got

\* The pieces are the reply's start, with nothing missing and nothing twice.
PiecesJoin == \A p \in pieces : p[2] = 0 \/ \E q \in pieces : q[1] = p[1] /\ q[3] = p[2]

TypeOK ==
  /\ server \in {"up", "stopping", "down", "starting"} /\ harness \in BOOLEAN /\ rewound \in BOOLEAN
  /\ reply \in 1..(Replies + 1) /\ sent \in 0..Len_ /\ got + queued <= sent /\ saved <= got
  /\ deaths \in 0..MaxDeaths /\ letGo \subseteq Rs
=============================================================================
