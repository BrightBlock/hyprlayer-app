------------------------------ MODULE CutReply ------------------------------
(* The text of one session's replies on their way to the log: deltas the relay passes to the
   actor (ActorState.in_flight), the pieces of an unfinished reply the actor saves every
   REPLY_SAVED_EVERY (partial_replies), a reply's end storing the whole of it, the harness
   exiting mid-reply, a rewind of a running harness, in a turn or between two, carried out or
   refused, the server killed or stopped at any step, and the next start turning what was saved
   into the reply the log keeps (settle_partial_replies).
   SKILL.md maps every action to the code. *)
EXTENDS Integers, Sequences, FiniteSets

CONSTANTS Replies,   \* replies the harness writes, one after another
          Len_,      \* deltas in a whole reply
          MaxDeaths  \* kills and stops of the server

VARIABLES
  server,   \* "up", "stopping", "down", or "starting" (its database open, nothing settled yet)
  kind,     \* "claude", which opens every turn with an `Init`; "codex", whose driver sends one as the
            \* thread opens and shows nothing when a turn starts; or "opencode" (antigravity too), the
            \* same, which never carries out a rewind
  harness,  \* a harness runs
  turn,     \* it is in a turn
  gone,     \* a rewind removed that turn
  doomed,   \* it refused the rewind and is killed next
  inTurn,   \* in_turn: a message or a word of that turn has been read
  unopened, \* an `Init` came, and no turn opened or ended since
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
  held, owed, letGo,
  due       \* the deltas of each ended reply that no rewind has removed

turns == <<kind, turn, gone, doomed, inTurn, unopened>>
rules == <<held, owed, letGo, due>>
vars == <<server, harness, turns, reply, sent, queued, got, rewound, saved, pieces, log, deaths, rules>>
Rs == 1..Replies

Init ==
  /\ kind \in {"claude", "codex", "opencode"} /\ turn = FALSE /\ gone = FALSE /\ doomed = FALSE
  /\ inTurn = FALSE /\ unopened = (kind /= "claude") /\ due = [r \in Rs |-> 0]
  /\ server = "up" /\ harness = TRUE /\ reply = 1 /\ sent = 0 /\ queued = 0
  /\ got = 0 /\ rewound = FALSE /\ saved = 0 /\ pieces = {} /\ log = <<>> /\ deaths = 0
  /\ held = [r \in Rs |-> 0] /\ owed = [r \in Rs |-> 0] /\ letGo = {}

Next1 == reply + 1

\* A saved piece takes the place of one that starts where it does.
Save(r) ==
  /\ pieces' = IF got = saved THEN pieces
               ELSE {p \in pieces : p[2] /= saved} \cup {<<r, saved, got>>}
  /\ held' = [held EXCEPT ![r] = IF got > @ THEN got ELSE @]

\* A turn a message asks for, or one the harness starts itself.
Begins(asked) ==
  /\ server = "up" /\ harness /\ ~turn /\ ~doomed /\ reply <= Replies
  /\ turn' = TRUE /\ gone' = FALSE /\ inTurn' = asked
  /\ unopened' = (~asked /\ (unopened \/ kind = "claude"))
  /\ rewound' = (rewound /\ ~asked /\ kind /= "claude")
  /\ UNCHANGED <<server, kind, harness, doomed, reply, sent, queued, got, saved, pieces, log, deaths, rules>>

\* The harness writes a delta, and the relay passes it on.
Delta ==
  /\ server = "up" /\ harness /\ turn /\ reply <= Replies /\ sent < Len_
  /\ sent' = sent + 1 /\ queued' = queued + 1
  /\ UNCHANGED <<server, harness, turns, reply, got, rewound, saved, pieces, log, deaths, rules>>

ActorReads ==
  /\ server \in {"up", "stopping"} /\ queued > 0
  /\ got' = (IF rewound THEN got ELSE got + 1) /\ queued' = queued - 1
  /\ UNCHANGED <<server, harness, turns, reply, sent, rewound, saved, pieces, log, deaths, rules>>

\* save_due: only what is new since the last piece.
SaveDue ==
  /\ server = "up" /\ reply <= Replies /\ got > saved
  /\ Save(reply) /\ saved' = got
  /\ UNCHANGED <<server, harness, turns, reply, sent, queued, got, rewound, log, deaths, owed, letGo, due>>

Fresh == reply' = Next1 /\ sent' = 0 /\ queued' = 0 /\ got' = 0 /\ saved' = 0

\* The whole reply's row and the end of its pieces are one transaction (apply_row_mutation). The turn
\* can go on to another one.
Ends ==
  /\ server = "up" /\ harness /\ turn /\ reply <= Replies /\ sent = Len_ /\ queued = 0
  /\ IF rewound
       THEN UNCHANGED <<log, pieces, held, inTurn, unopened>>
       ELSE /\ log' = Append(log, <<reply, Len_>>) /\ pieces' = {} /\ held' = [held EXCEPT ![reply] = Len_]
            /\ inTurn' = TRUE /\ unopened' = FALSE
  /\ IF gone THEN letGo' = letGo \cup {reply} /\ UNCHANGED due
             ELSE due' = [due EXCEPT ![reply] = Len_] /\ UNCHANGED letGo
  /\ Fresh /\ UNCHANGED <<server, kind, harness, turn, gone, doomed, rewound, deaths, owed>>

\* A turn can end with no reply stored after deltas (the harness took it back). Claude may say nothing
\* of the end of one a rewind interrupted.
TurnEnds(told) ==
  /\ server = "up" /\ harness /\ turn /\ queued = 0
  /\ told \/ (kind = "claude" /\ gone)
  /\ turn' = FALSE /\ gone' = (gone /\ doomed)
  /\ IF told THEN rewound' = FALSE /\ inTurn' = FALSE /\ unopened' = FALSE /\ pieces' = {}
             ELSE UNCHANGED <<rewound, inTurn, unopened, pieces>>
  /\ IF sent > 0 THEN Fresh /\ letGo' = letGo \cup {reply}
                 ELSE UNCHANGED <<reply, sent, queued, got, saved, letGo>>
  /\ UNCHANGED <<server, kind, harness, doomed, log, deaths, held, owed, due>>

NoTurn == turn' = FALSE /\ gone' = FALSE /\ doomed' = FALSE /\ inTurn' = FALSE /\ unopened' = FALSE /\ UNCHANGED kind

\* The harness exits with the server up: what it had written is stored ahead of its exit.
HarnessExits ==
  /\ server = "up" /\ harness /\ queued = 0
  /\ harness' = FALSE /\ rewound' = FALSE /\ NoTurn
  /\ IF got > 0
       THEN /\ log' = Append(log, <<reply, got>>) /\ pieces' = {}
            /\ held' = [held EXCEPT ![reply] = got]
       ELSE UNCHANGED <<log, pieces, held>>
  /\ letGo' = IF sent > 0 /\ gone THEN letGo \cup {reply} ELSE letGo
  /\ due' = IF sent > 0 /\ ~gone THEN [due EXCEPT ![reply] = sent] ELSE due
  /\ IF sent > 0 THEN Fresh ELSE UNCHANGED <<reply, sent, queued, got, saved>>
  /\ UNCHANGED <<server, deaths, owed>>

\* A resume, or the restart's wake: the next reply is a new one.
Resumes ==
  /\ server = "up" /\ ~harness
  /\ harness' = TRUE /\ unopened' = (kind /= "claude")
  /\ UNCHANGED <<server, kind, turn, gone, doomed, inTurn, reply, sent, queued, got, rewound, saved, pieces, log, deaths, rules>>

\* rewind_session cuts the log and the pieces in one transaction, with no harness running.
Rewinds ==
  /\ server = "up" /\ ~harness /\ log /= <<>>
  /\ log' = SubSeq(log, 1, Len(log) - 1) /\ pieces' = {}
  /\ letGo' = letGo \cup {log[Len(log)][1]}
  /\ UNCHANGED <<server, harness, turns, reply, sent, queued, got, rewound, saved, deaths, held, owed, due>>

\* What tells the actor that a harness has more to say of what a rewind removes: a turn it has read of;
\* the harness being killed next; or a turn begun with no word yet, which claude's `Init` shows, and
\* which only the driver knows of for codex (runs_turn).
OwesWords(ok) ==
  \/ inTurn \/ got + queued > 0 \/ ~ok
  \/ kind = "claude" /\ unopened
  \/ kind = "codex" /\ turn

\* The same with a harness running: what it had sent is read first and goes with the cut. It is kept if
\* it carried the rewind out (ok), and killed next if it did not.
RewindsLive(ok, cut) ==
  /\ server = "up" /\ harness /\ ~doomed /\ (ok => kind /= "opencode")
  /\ IF cut THEN log /= <<>> ELSE turn
  /\ log' = (IF cut THEN SubSeq(log, 1, Len(log) - 1) ELSE log) /\ pieces' = {}
  /\ letGo' = letGo \cup (IF cut THEN {log[Len(log)][1]} ELSE {}) \cup (IF sent > 0 THEN {reply} ELSE {})
  /\ rewound' = (rewound \/ OwesWords(ok))
  /\ gone' = (turn \/ ~ok) /\ doomed' = ~ok
  /\ inTurn' = FALSE /\ unopened' = FALSE /\ got' = 0 /\ saved' = 0 /\ queued' = 0
  /\ UNCHANGED <<server, kind, harness, turn, reply, sent, deaths, held, owed, due>>

\* SIGKILL at any step, recovery included: what is in memory goes. What the harness writes after
\* that reaches no one.
Killed ==
  /\ server /= "down" /\ deaths < MaxDeaths
  /\ server' = "down" /\ deaths' = deaths + 1 /\ harness' = FALSE /\ rewound' = FALSE /\ NoTurn
  /\ IF sent > 0 THEN Fresh ELSE UNCHANGED <<reply, sent, queued, got, saved>>
  \* a stop the server did not live to finish owes nothing
  /\ owed' = IF server = "stopping" /\ reply <= Replies THEN [owed EXCEPT ![reply] = 0] ELSE owed
  /\ UNCHANGED <<pieces, log, held, letGo, due>>

\* A clean stop kills the harnesses first (kill_all_blocking), then asks each actor to save.
Stops ==
  /\ server = "up" /\ deaths < MaxDeaths
  /\ server' = "stopping" /\ deaths' = deaths + 1 /\ harness' = FALSE
  /\ owed' = IF reply <= Replies THEN [owed EXCEPT ![reply] = IF gone THEN 0 ELSE got + queued] ELSE owed
  /\ UNCHANGED <<turns, reply, sent, queued, got, rewound, saved, pieces, log, held, letGo, due>>

\* The exit of the killed harness: its actor saves, and stores no reply, since the database may close.
StoppedExit ==
  /\ server = "stopping" /\ reply <= Replies /\ got > saved /\ queued = 0
  /\ Save(reply) /\ saved' = got
  /\ UNCHANGED <<server, harness, turns, reply, sent, queued, got, rewound, log, deaths, owed, letGo, due>>

\* save_replies: each actor reads what it was sent, then saves; then the server is gone.
StopSaves ==
  /\ server = "stopping" /\ queued = 0
  /\ IF reply <= Replies THEN Save(reply) ELSE UNCHANGED <<pieces, held>>
  /\ server' = "down" /\ rewound' = FALSE /\ NoTurn
  /\ IF sent > 0 THEN Fresh ELSE UNCHANGED <<reply, sent, queued, got, saved>>
  /\ UNCHANGED <<harness, log, deaths, owed, letGo, due>>

Starts ==
  /\ server = "down" /\ server' = "starting"
  /\ UNCHANGED <<harness, turns, reply, sent, queued, got, rewound, saved, pieces, log, deaths, rules>>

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
  /\ UNCHANGED <<harness, turns, reply, sent, queued, got, rewound, saved, deaths, rules>>

Done == server = "up" /\ deaths = MaxDeaths /\ reply > Replies /\ UNCHANGED vars

Next ==
  \/ \E b \in BOOLEAN : Begins(b) \/ TurnEnds(b) \/ \E cut \in BOOLEAN : RewindsLive(b, cut)
  \/ Delta \/ ActorReads \/ SaveDue \/ Ends \/ HarnessExits \/ Resumes \/ Rewinds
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

\* What a later turn says is shown: all of a reply that ended, or as far as it got.
LaterTurnsStay == \A r \in Rs : (Over(r) /\ due[r] > 0) => \E i \in Stored(r) : log[i][2] = due[r]

\* No piece outlives its reply: while the server runs, each belongs to the one being written.
NoneLeftOver == server = "up" => \A p \in pieces : p[1] = reply /\ p[3] <= got

\* The pieces are the reply's start, with nothing missing and nothing twice.
PiecesJoin == \A p \in pieces : p[2] = 0 \/ \E q \in pieces : q[1] = p[1] /\ q[3] = p[2]

TypeOK ==
  /\ server \in {"up", "stopping", "down", "starting"} /\ harness \in BOOLEAN /\ rewound \in BOOLEAN
  /\ reply \in 1..(Replies + 1) /\ sent \in 0..Len_ /\ got + queued <= sent /\ saved <= got
  /\ deaths \in 0..MaxDeaths /\ letGo \subseteq Rs /\ due \in [Rs -> 0..Len_]
  /\ turn \in BOOLEAN /\ gone \in BOOLEAN /\ doomed \in BOOLEAN /\ inTurn \in BOOLEAN /\ unopened \in BOOLEAN
=============================================================================
