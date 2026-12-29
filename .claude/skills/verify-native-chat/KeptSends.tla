------------------------------ MODULE KeptSends ------------------------------
(* Two messages a person types into one claude session, one after the other, across a dropped link or
   a closed desktop, a server that stops or crashes, a rewind on another device and a Stop. Each has
   one owner at a time: the desktop until the log shows the message, then the server's row
   (held_messages, from_person) until claude has read it. SKILL.md maps every action to the code. *)
EXTENDS Integers, Sequences, FiniteSets

CONSTANTS MaxDrops, MaxCrashes, MaxRewinds, MaxStops, MaxTurns,
          Old   \* rules left out: "row", "stop", "gate", "ask", "newid", "removed",
                \* "early", "ahead", "spent", "unshown", "held", "unstored", "late", "cutonly",
                \* "forgets", "reply", "unlogged", "twostep", "mark"

Msgs == {1, 2}

VARIABLES
  desk,       \* "on", or "off": the link is down or the app is closed; it keeps its chips
  busy,       \* the desktop sees a turn running
  seen,       \* the rewind the desktop last read
  try,        \* how often each was sent anew, each time under an id of its own
  chip,       \* "new", "queued" here, "sent" and unanswered, "gone", "back" in the composer
  late,       \* sends to ask about again once their reply is in
  net,        \* sends on their way, each with the rewind its desktop had read
  ev,         \* events and replies on their way to the desktop
  up,         \* the server runs
  harness,    \* "none" or "up"
  leftover,   \* what a claude that outlived its server has yet to read
  inbox,      \* what claude was given and has not read
  turn,       \* claude works
  took,       \* messages this server still tracks as with the harness; it can lose track of one
  unstored,   \* read, and their echoes still on their way to the log
  releasing,  \* rows a Stop has yet to clear
  log,        \* the messages the log shows, in order
  taken,      \* the id each message was last taken in under
  spent,      \* the ids of sends the log shows as declined
  removed,    \* what the log's rewinds say they removed
  takenBack,  \* the ids the log says a rewind or a Stop took back unread
  resets,
  rows,       \* held_messages
  transcript, \* the messages claude's own history holds
  given,      \* the messages the conversation holds, in the order read
  away,       \* messages a Stop cut or a rewind removed: nobody wants them read again
  doubled,    \* one was taken in again under another id
  revived,    \* one of those was read after all
  remembers,  \* a rewind took a waiting message along, and claude still knows what it cut
  drops, crashes, rewinds, stops, turns

deskVars == <<desk, busy, seen, try, chip, late>>
serverVars == <<up, harness, leftover, inbox, turn, took, unstored, releasing, log, taken, spent, removed, takenBack, resets, rows>>
truth == <<transcript, given, away, revived, remembers, doubled>>
counts == <<drops, crashes, rewinds, stops, turns>>
vars == <<deskVars, net, ev, serverVars, truth, counts>>

In(q) == {q[i] : i \in 1..Len(q)}
Keep(q, S) == SelectSeq(q, LAMBDA m : m \in S)
InOrder(S) == SelectSeq(<<1, 2>>, LAMBDA m : m \in S)

Init ==
  /\ desk = "on" /\ busy = TRUE /\ seen = 0 /\ chip = [m \in Msgs |-> "new"]
  /\ try = [m \in Msgs |-> 0] /\ taken = [m \in Msgs |-> 0] /\ spent = {} /\ late = {} /\ net = <<>> /\ ev = <<>>
  /\ up = TRUE /\ harness = "up" /\ leftover = <<>> /\ inbox = <<>> /\ turn = TRUE /\ took = {}
  /\ unstored = <<>> /\ releasing = {} /\ remembers = FALSE
  /\ log = <<>> /\ removed = {} /\ takenBack = {} /\ resets = 0 /\ rows = {}
  /\ transcript = {} /\ given = <<>> /\ away = {} /\ revived = FALSE /\ doubled = FALSE
  /\ drops = 0 /\ crashes = 0 /\ rewinds = 0 /\ stops = 0 /\ turns = 0

\* What the server says about one send, by its id.
Reply(kind, m, tries) == <<kind, m, tries[m]>>

Tell(events) == IF desk = "on" THEN ev \o events ELSE ev

Type(m) ==
  /\ chip[m] = "new" /\ \A n \in Msgs : n < m => chip[n] /= "new"
  /\ chip' = [chip EXCEPT ![m] = "queued"]
  /\ UNCHANGED <<desk, busy, seen, try, late, net, ev, serverVars, truth, counts>>

\* hand_over into a running turn, or flush_queued_message once it ends, which waits for the answer
\* to every message already handed over (awaits_answer).
Send(m) ==
  /\ desk = "on" /\ chip[m] = "queued" /\ \A n \in Msgs : n < m => chip[n] /= "queued"
  /\ IF busy THEN \A n \in Msgs : Reply("declined", n, try) \notin In(ev)
       ELSE "gate" \in Old \/ \A n \in Msgs : chip[n] /= "sent"
  /\ chip' = [chip EXCEPT ![m] = "sent"]
  /\ try' = [try EXCEPT ![m] = @ + 1]
  /\ net' = Append(net, [m |-> m, id |-> <<m, try'[m]>>, seen |-> seen]) /\ busy' = TRUE
  /\ UNCHANGED <<desk, seen, late, ev, serverVars, truth, counts>>

\* launch_driver, then held::resend: a row the log does not show is its desktop's to send.
Launch ==
  LET again == rows \cap In(log) IN
  /\ harness' = "up" /\ inbox' = InOrder(again) /\ took' = again /\ rows' = again
  /\ turn' = (again /= {}) /\ leftover' = <<>>

Wake ==
  /\ up /\ harness = "none" /\ releasing = {} /\ Launch
  /\ UNCHANGED <<deskVars, net, ev, up, unstored, releasing, log, taken, spent, removed, takenBack, resets, truth, counts>>

\* A reservation lapses, or the actor that kept it retires: only the row still says it is there.
LosesTrack(m) ==
  /\ m \in took \cap In(inbox) /\ took' = took \ {m}
  /\ UNCHANGED <<deskVars, net, ev, up, harness, leftover, inbox, turn, unstored, releasing, log, taken,
                 spent, removed, takenBack, resets, rows, truth, counts>>

\* SessionService::send. A message for an idle claude is echoed, and stored, as it is written.
Serve ==
  /\ up /\ harness = "up" /\ net /= <<>> /\ net' = Tail(net)
  /\ LET m == Head(net).m
         id == Head(net).id[2]
         known == (taken[m] = id /\ (m \in took \/ m \in In(log) \/ (m \in rows /\ "held" \notin Old)))
                  \/ ("spent" \notin Old /\ Head(net).id \in spent)
         idle == ~turn /\ inbox = <<>>
     IN
     CASE known /\ "newid" \notin Old -> ev' = Append(ev, <<"ok", m, id>>) /\ UNCHANGED <<serverVars, doubled>>
       [] ~(known /\ "newid" \notin Old) /\ Head(net).seen /= resets ->
            /\ ev' = Append(ev, <<"refused", m, id>>) /\ UNCHANGED <<serverVars, doubled>>
       [] OTHER ->
            /\ taken' = [taken EXCEPT ![m] = id]
            /\ doubled' = (doubled \/ (taken[m] /= id /\ m \in (took \cup In(inbox) \cup In(log) \cup transcript) \ away))
            /\ took' = took \cup {m} /\ inbox' = Append(inbox, m)
            /\ rows' = IF "row" \in Old THEN rows ELSE rows \cup {m}
            /\ log' = IF idle /\ m \notin In(log) THEN Append(log, m) ELSE log
            /\ ev' = ev \o (IF idle THEN <<Reply("echo", m, taken')>> ELSE <<>>) \o <<<<"ok", m, id>>>>
            /\ turn' = TRUE
            /\ UNCHANGED <<up, harness, leftover, unstored, releasing, spent, removed, takenBack, resets>>
  /\ UNCHANGED <<deskVars, transcript, given, away, revived, remembers, counts>>

Reads(m) ==
  /\ transcript' = transcript \cup {m}
  /\ given' = Append(given, m)
  /\ revived' = (revived \/ m \in away)
  /\ UNCHANGED <<away, remembers, doubled>>

\* claude's `started` frame. The echo it lets out still has to reach the log.
ClaudeReads ==
  /\ harness = "up" /\ inbox /= <<>>
  /\ LET m == Head(inbox) IN
     /\ inbox' = Tail(inbox) /\ turn' = TRUE /\ Reads(m)
     /\ rows' = IF m \in In(log) \/ "unstored" \in Old THEN rows \ {m} ELSE rows
     /\ unstored' = IF m \in In(log) THEN unstored ELSE Append(unstored, m)
  /\ UNCHANGED <<deskVars, net, ev, up, harness, leftover, took, releasing, log, taken, spent, removed, takenBack, resets, counts>>

\* The actor stores the echo; held::read then drops the row.
Stores ==
  /\ unstored /= <<>> /\ unstored' = Tail(unstored)
  /\ LET m == Head(unstored) IN
     /\ log' = Append(log, m) /\ rows' = rows \ {m} /\ ev' = Tell(<<Reply("echo", m, taken)>>)
  /\ UNCHANGED <<deskVars, net, up, harness, leftover, inbox, turn, took, releasing, taken, spent, removed, takenBack, resets,
                 truth, counts>>

\* What waits is taken in next, or given back, which the desktop can hear after the turn's end. A
\* send into that turn which crosses it is left out: SKILL.md, "What the model leaves out".
TurnEnds(declines) ==
  /\ harness = "up" /\ turn /\ unstored = <<>> /\ turns < MaxTurns
  /\ LET waits == In(inbox) \ In(log) IN
     /\ declines => waits /= {} /\ net = <<>>
     /\ ev' = Tell(<<<<"end", 0, 0>>>>
                   \o (IF declines THEN [i \in 1..Cardinality(waits) |-> Reply("declined", InOrder(waits)[i], taken)] ELSE <<>>))
     /\ inbox' = IF declines THEN Keep(inbox, Msgs \ waits) ELSE inbox
     /\ spent' = IF declines THEN spent \cup {<<m, taken[m]>> : m \in waits} ELSE spent
     /\ took' = IF declines THEN took \ waits ELSE took
     /\ rows' = IF declines THEN rows \ waits ELSE rows
  /\ In(inbox) \cap In(log) = {}
  /\ turn' = FALSE /\ turns' = turns + 1
  /\ UNCHANGED <<deskVars, net, up, harness, leftover, unstored, releasing, log, taken, removed, takenBack, resets, truth, drops,
                 crashes, rewinds, stops>>

Ask(S, tries, at) ==
  [i \in 1..Cardinality(S) |-> LET m == InOrder(S)[i] IN [m |-> m, id |-> <<m, tries[m]>>, seen |-> at]]
Anew(S) == [m \in Msgs |-> IF m \in S THEN try[m] + 1 ELSE try[m]]

\* One refused earlier goes ahead of those asked about again.
Refused(S, chips) ==
  IF "ahead" \in Old THEN {} ELSE {n \in Msgs : chips[n] = "queued" /\ \E m \in S : n < m}

\* The log read again: settle_folded, then settle_unconfirmed, which asks again under the same id. A
\* send whose own reply is still to come is asked about after it (send_receipts, reask).
Reload(over, unanswered, backs) ==
  LET sent == {m \in Msgs : chip[m] = "sent" /\ <<m, try[m]>> \notin backs}
      shown == {m \in sent \cap In(log) : taken[m] = try[m]}
      cut == IF "removed" \in Old THEN {} ELSE {m \in sent \cap removed : taken[m] = try[m]}
      back == {m \in sent \ (shown \cup cut) : <<m, try[m]>> \in spent}
      ask == IF "ask" \in Old THEN {} ELSE sent \ (shown \cup cut \cup back)
      waits == IF "early" \in Old THEN {} ELSE ask \cap unanswered
      held == [m \in Msgs |-> IF chip[m] = "sent" /\ m \notin sent THEN "back"
                               ELSE IF m \in shown \cup cut THEN "gone" ELSE IF m \in back THEN "queued" ELSE chip[m]]
      first == Refused(ask \ waits, held)
  IN
  /\ chip' = [m \in Msgs |-> IF m \in first THEN "sent" ELSE held[m]] /\ try' = Anew(first)
  /\ net' = over \o Ask((ask \ waits) \cup first, try', resets) /\ late' = waits
  /\ seen' = resets /\ busy' = turn

DeskReads ==
  /\ desk = "on" /\ ev /= <<>> /\ ev' = Tail(ev)
  /\ LET kind == Head(ev)[1]
         m == Head(ev)[2]
         mine == m = 0 \/ Head(ev)[3] = try[m]
         asked == IF kind = "ok" /\ mine /\ m \in late /\ chip[m] = "sent" THEN {m} ELSE {}
         first == Refused(asked, chip)
     IN
     IF kind = "rewound"
       THEN Reload(net, {net[i].m : i \in 1..Len(net)}
                        \cup {e[2] : e \in {f \in In(Tail(ev)) : f[1] \in {"ok", "refused"}}}, takenBack)
     ELSE
       /\ chip' = CASE m = 0 \/ ~mine \/ chip[m] /= "sent" \/ kind = "ok" ->
                           [n \in Msgs |-> IF n \in first THEN "sent" ELSE chip[n]]
                    [] kind = "echo" -> [chip EXCEPT ![m] = "gone"]
                    [] OTHER -> [chip EXCEPT ![m] = "queued"]
       /\ busy' = CASE kind = "echo" -> TRUE
                    [] kind \in {"end", "refused"} -> FALSE
                    [] OTHER -> busy
       /\ late' = IF kind \in {"ok", "refused"} /\ mine THEN late \ {m} ELSE late
       /\ try' = Anew(first) /\ net' = net \o Ask(asked \cup first, try', seen)
       /\ UNCHANGED seen
  /\ UNCHANGED <<desk, serverVars, truth, counts>>

\* What was on its way to the server is lost with the link.
LinkDrops ==
  /\ desk = "on" /\ drops < MaxDrops
  /\ drops' = drops + 1 /\ desk' = "off" /\ net' = <<>> /\ ev' = <<>>
  /\ UNCHANGED <<busy, seen, chip, late, try, serverVars, truth, crashes, rewinds, stops, turns>>

\* A resume launches a harness when none runs.
Reconnects ==
  /\ desk = "off" /\ up /\ harness = "up"
  /\ desk' = "on" /\ Reload(<<>>, {}, IF "reply" \in Old THEN {} ELSE takenBack)
  /\ UNCHANGED <<ev, serverVars, truth, counts>>

\* A clean stop ends claude. One that outlives a crash reads on until the next server ends it.
ServerStops(clean) ==
  /\ up /\ crashes < MaxCrashes
  /\ crashes' = crashes + 1 /\ up' = FALSE /\ desk' = "off"
  /\ harness' = "none" /\ leftover' = IF clean THEN <<>> ELSE inbox
  /\ inbox' = <<>> /\ turn' = FALSE /\ took' = {} /\ net' = <<>> /\ ev' = <<>>
  /\ unstored' = <<>> /\ releasing' = {}
  /\ UNCHANGED <<busy, seen, chip, late, try, log, taken, spent, removed, takenBack, resets, rows, truth, drops, rewinds, stops, turns>>

LeftoverReads ==
  /\ leftover /= <<>> /\ leftover' = Tail(leftover) /\ Reads(Head(leftover))
  /\ UNCHANGED <<deskVars, net, ev, up, harness, inbox, turn, took, unstored, releasing, log, taken, spent,
                 removed, takenBack, resets, rows, counts>>

\* reap_orphans, then settle_read: what a leftover read goes into the log, as if this server had heard.
ServerStarts ==
  /\ ~up /\ up' = TRUE /\ leftover' = <<>>
  /\ LET read == IF "unshown" \in Old THEN {} ELSE rows \cap transcript IN
     /\ rows' = rows \ read /\ log' = log \o InOrder(read \ In(log))
  /\ UNCHANGED <<deskVars, net, ev, harness, inbox, turn, took, unstored, releasing, taken, spent, removed, takenBack, resets,
                 truth, counts>>

\* Another device rewinds to before the log's k+1st message. What waits is taken back from claude and
\* declined, then claude rewinds in place, or refuses and nothing is cut. With nothing waiting, one
\* that refuses is relaunched on the conversation it had, and the desktop says so. What a leftover
\* read unshown came later, so it is cut too. "cutonly" cuts the log all the same, and relaunches.
\* The boundary carries on what an earlier one it cuts says was declined or taken back ("forgets" drops it).
Rewind(k, takes) ==
  /\ up /\ harness = "up" /\ unstored = <<>> /\ rewinds < MaxRewinds
  /\ rewinds' = rewinds + 1
  /\ LET past == In(SubSeq(log, k + 1, Len(log)))
         kept == SubSeq(log, 1, k)
         waits == In(inbox) \ In(log)
         back == IF "cutonly" \in Old THEN {} ELSE waits
         cuts == takes \/ waits = {} \/ "cutonly" \in Old
         again == rows \cap In(kept)
         declines == [i \in 1..Cardinality(back) |-> Reply("declined", InOrder(back)[i], taken)]
         relaunch == cuts /\ (~takes \/ ("cutonly" \in Old /\ waits /= {}))
     IN
     /\ back /= {} /\ ~cuts => net = <<>>
     /\ resets' = IF cuts THEN resets + 1 ELSE resets
     /\ log' = IF cuts THEN kept ELSE log
     /\ removed' = IF cuts THEN removed \cup past ELSE removed
     /\ away' = IF cuts THEN away \cup past \cup back ELSE away
     /\ takenBack' = IF cuts THEN (IF "forgets" \in Old THEN {} ELSE takenBack) \cup {<<m, taken[m]>> : m \in back}
                      ELSE takenBack
     /\ given' = IF cuts /\ ~relaunch THEN Keep(given, In(kept)) ELSE given
     /\ transcript' = IF cuts /\ ~relaunch THEN transcript \cap In(kept) ELSE transcript
     /\ remembers' = (remembers \/ (relaunch /\ waits /= {} /\ In(given) \cap past /= {}))
     /\ spent' = (IF cuts /\ "forgets" \in Old THEN {} ELSE spent) \cup {<<m, taken[m]>> : m \in back}
     /\ rows' = CASE relaunch -> again
                  [] cuts -> rows \ (past \cup back)
                  [] OTHER -> rows \ back
     /\ inbox' = CASE relaunch -> InOrder(again)
                   [] cuts -> Keep(inbox, Msgs \ (past \cup back))
                   [] OTHER -> Keep(inbox, Msgs \ back)
     /\ took' = CASE relaunch -> again [] cuts -> took \ (past \cup back) [] OTHER -> took \ back
     /\ turn' = IF cuts THEN inbox' /= <<>> ELSE turn
     /\ ev' = Tell((IF cuts THEN <<<<"rewound", 0, 0>>>> ELSE <<>>) \o declines)
  /\ UNCHANGED <<deskVars, net, up, harness, leftover, unstored, releasing, taken, revived, doubled, drops, crashes,
                 stops, turns>>

\* Before the cut's record was one write with the cut ("twostep"): a crash between them.
RewindTorn(k) ==
  /\ "twostep" \in Old /\ up /\ harness = "up" /\ unstored = <<>> /\ rewinds < MaxRewinds /\ crashes < MaxCrashes
  /\ In(inbox) \ In(log) = {}
  /\ rewinds' = rewinds + 1 /\ crashes' = crashes + 1
  /\ log' = SubSeq(log, 1, k) /\ away' = away \cup In(SubSeq(log, k + 1, Len(log)))
  /\ spent' = {} /\ removed' = {} /\ takenBack' = {}
  /\ up' = FALSE /\ desk' = "off" /\ harness' = "none" /\ leftover' = <<>> /\ inbox' = <<>> /\ turn' = FALSE
  /\ took' = {} /\ net' = <<>> /\ ev' = <<>> /\ releasing' = {}
  /\ UNCHANGED <<busy, seen, chip, late, try, unstored, taken, resets, rows, transcript, given, revived, remembers,
                 doubled, drops, stops, turns>>

\* What waits comes back to the composer, and a message on show is the turn the Stop cuts. "lost": the
\* link drops before the desktop hears what was taken back, so it does not interrupt the turn. "force"
\* ends the harness, whose exit puts what waited in the desktop's queue.
Stop(how) ==
  /\ desk = "on" /\ up /\ harness = "up" /\ stops < MaxStops /\ net = <<>> /\ ev = <<>>
  /\ how = "lost" => drops < MaxDrops
  /\ how = "force" => unstored = <<>>
  /\ stops' = stops + 1 /\ drops' = IF how = "lost" THEN drops + 1 ELSE drops
  /\ desk' = IF how = "lost" THEN "off" ELSE desk
  /\ LET waits == In(inbox) \ In(log)
         cut == IF how = "lost" THEN {} ELSE In(inbox) \cap In(log)
         kept == "late" \in Old \/ (how = "force" /\ "mark" \in Old)
         all == IF how = "force" THEN rows ELSE waits \cup cut
     IN
     /\ chip' = [m \in Msgs |-> CASE chip[m] = "sent" /\ m \in waits /\ how = "stop" -> "back"
                                  [] chip[m] = "sent" /\ m \in waits /\ how = "force" -> "queued"
                                  [] chip[m] = "queued" /\ how /= "force" -> "back"
                                  [] OTHER -> chip[m]]
     /\ rows' = CASE kept -> rows [] "stop" \in Old -> rows \ waits [] OTHER -> rows \ all
     /\ releasing' = IF kept THEN all ELSE {}
     /\ away' = away \cup cut \cup (IF how = "force" THEN {} ELSE waits) /\ took' = took \ waits
     /\ takenBack' = IF how = "force" \/ "unlogged" \in Old THEN takenBack
                      ELSE takenBack \cup {<<m, taken[m]>> : m \in waits}
     /\ spent' = IF how = "force" \/ "unlogged" \in Old THEN spent ELSE spent \cup {<<m, taken[m]>> : m \in waits}
     /\ inbox' = IF how = "lost" THEN Keep(inbox, In(log)) ELSE <<>>
  /\ harness' = IF how = "force" THEN "none" ELSE harness
  /\ turn' = (how = "lost" /\ turn) /\ busy' = (how = "lost" /\ busy)
  /\ UNCHANGED <<seen, late, try, net, ev, up, leftover, unstored, log, taken, removed, resets,
                 transcript, given, revived, remembers, doubled, crashes, rewinds, turns>>

Releases ==
  /\ releasing /= {} /\ rows' = rows \ releasing /\ releasing' = {}
  /\ UNCHANGED <<deskVars, net, ev, up, harness, leftover, inbox, turn, took, unstored, log, taken, spent, removed, takenBack,
                 resets, truth, counts>>

Quiet ==
  /\ up /\ harness = "up" /\ desk = "on" /\ net = <<>> /\ ev = <<>> /\ inbox = <<>> /\ unstored = <<>>
  /\ ~turn \/ turns = MaxTurns

Done == UNCHANGED vars

Next ==
  \/ \E m \in Msgs : Type(m) \/ Send(m) \/ LosesTrack(m)
  \/ \E d \in BOOLEAN : TurnEnds(d) \/ ServerStops(d)
  \/ \E k \in 0..Len(log), takes \in BOOLEAN : Rewind(k, takes)
  \/ Wake \/ Serve \/ ClaudeReads \/ Stores \/ Releases \/ DeskReads \/ LinkDrops \/ Reconnects \/ LeftoverReads
  \/ \E k \in 0..Len(log) : RewindTorn(k)
  \/ \E how \in {"stop", "lost", "force"} : Stop(how)
  \/ ServerStarts \/ Done

Spec == Init /\ [][Next]_vars

\* A message the desktop let go of was read, or a Stop or a rewind took it.
NothingLost == Quiet => \A m \in Msgs : chip[m] = "gone" => m \in In(given) \cup away

\* No message waits for an answer that will not come, holding up those behind it.
NothingStuck == Quiet => \A m \in Msgs : chip[m] /= "sent"

ReadOnce == ~doubled /\ \A i, j \in 1..Len(given) : i /= j => given[i] /= given[j]

InTypedOrder == \A i, j \in 1..Len(given) : i < j => given[i] <= given[j]

TakenBackStays == ~revived

\* What claude read is in the chat, or a row still says that it should be.
ReadIsShown == up /\ harness = "up" => In(given) \ away \subseteq In(log) \cup rows

\* A rewind that met a waiting message left claude without what it cut, or cut nothing.
RewindReachesClaude == ~remembers

TypeOK ==
  /\ desk \in {"on", "off"} /\ harness \in {"none", "up"} /\ {busy, up, turn, revived, remembers, doubled} \subseteq BOOLEAN
  /\ chip \in [Msgs -> {"new", "queued", "sent", "gone", "back"}]
  /\ took \subseteq Msgs /\ rows \subseteq Msgs /\ removed \subseteq Msgs /\ takenBack \subseteq Msgs \X Nat /\ late \subseteq Msgs /\ away \subseteq Msgs
  /\ transcript \subseteq Msgs /\ In(log) \subseteq Msgs /\ In(inbox) \subseteq Msgs
=============================================================================
