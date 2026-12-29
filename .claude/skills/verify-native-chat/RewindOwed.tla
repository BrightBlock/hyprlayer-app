----------------------------- MODULE RewindOwed -----------------------------
(* What a rewind leaves the chat's log and the agent holding, for one session: a rewind of a
   harness that runs or of none, taken in place, refused at once or halfway, or never answered;
   the log's cut, which remembers what the harness still held (Rewound.owed); the relaunch, which
   carries the cut out and logs its Init; that relaunch failing, which puts the log back; the
   server killed at any step, and its next start finishing a rewind it died in; and another rewind
   before any launch came.
   SKILL.md maps every action to the code. *)
EXTENDS Integers, Sequences, FiniteSets

CONSTANTS MaxTurns, MaxRewinds, MaxDeaths, MaxFails,
          Remembers,  \* the cut stores what the harness still held (claude: what it removed)
          Inherits,   \* a rewind over one still owed keeps "all" its counts, the "first" or "none"
          CutsHalf,   \* a rewind claude refused halfway is carried out; if not, nothing is cut
          KeepsHalf,  \* the log stays cut when the relaunch after half a rewind fails
          RevertLast, \* once OpenCode reverted, nothing in its launch can fail
          Finishes    \* a rewind asked of a running harness is stored first, and the next start of the
                      \* server finishes one it died in

VARIABLES
  kind,    \* "claude", which cuts only its memory while it runs; "codex", which cuts its thread;
           \* "fork" (older codex threads, antigravity), cut into a copy; or "opencode", cut at rest
  up,      \* the server runs
  runs,    \* the harness runs
  stage,   \* "idle", "asking", "cutting" or "launching"
  reach,   \* what the running harness did: "none", "part" or "all"
  chat,    \* the turns in the log
  file,    \* the turns a launch would bring back
  mem,     \* the turns the running harness has in mind
  owed,    \* the counts of turns the harness can hold, since a cut it has not told of carrying out
  removed, \* the turns every rewind in the log removed
  asked,   \* <<>>, or <<n>>: the stored rewind, which keeps n turns
  undo,    \* the log's side before the cut
  goal,    \* how many turns the rewind keeps
  next, rewinds, deaths, fails

count == <<next, rewinds, deaths, fails>>
logs == <<chat, owed, removed, asked>>
vars == <<kind, up, runs, stage, reach, logs, file, mem, undo, goal, count>>

First(seq, n) == SubSeq(seq, 1, IF n < Len(seq) THEN n ELSE Len(seq))
Set(seq) == {seq[i] : i \in 1..Len(seq)}

Init ==
  /\ kind \in {"claude", "codex", "fork", "opencode"}
  /\ up = TRUE /\ runs = TRUE /\ stage = "idle" /\ reach = "none"
  /\ chat = <<>> /\ file = <<>> /\ mem = <<>> /\ owed = <<>> /\ removed = {} /\ undo = <<>> /\ asked = <<>>
  /\ goal = 0 /\ next = 1 /\ rewinds = 0 /\ deaths = 0 /\ fails = 0

Say ==
  /\ up /\ runs /\ stage = "idle" /\ next <= MaxTurns
  /\ chat' = Append(chat, next) /\ mem' = Append(mem, next) /\ file' = mem' /\ next' = next + 1
  /\ UNCHANGED <<kind, up, runs, stage, reach, owed, removed, asked, undo, goal, rewinds, deaths, fails>>

Rewind(k) ==
  /\ up /\ stage = "idle" /\ k < Len(chat) /\ rewinds < MaxRewinds
  /\ goal' = k /\ rewinds' = rewinds + 1 /\ reach' = "none"
  /\ stage' = IF runs /\ (kind = "codex" \/ (kind = "claude" /\ k > 0)) THEN "asking" ELSE "cutting"
  /\ asked' = IF runs /\ Finishes THEN <<k>> ELSE <<>>
  /\ UNCHANGED <<kind, up, runs, chat, owed, removed, file, mem, undo, next, deaths, fails>>

\* One rewind_conversation takes claude's newest turn.
Peel ==
  /\ up /\ stage = "asking" /\ kind = "claude"
  /\ mem' = First(mem, Len(mem) - 1)
  /\ LET done == Len(mem) - 1 = goal IN
       /\ reach' = IF done THEN "all" ELSE "part"
       /\ stage' = IF done THEN "cutting" ELSE "asking"
  /\ UNCHANGED <<kind, up, runs, logs, file, undo, goal, count>>

\* codex cuts its thread at once. Its answer can be lost, whether it cut or not.
Reverts(answers, cuts) ==
  /\ up /\ stage = "asking" /\ kind = "codex" /\ (answers => cuts)
  /\ mem' = (IF cuts THEN First(mem, goal) ELSE mem) /\ file' = mem'
  /\ reach' = (IF answers THEN "all" ELSE "part") /\ stage' = "cutting"
  /\ UNCHANGED <<kind, up, runs, logs, undo, goal, count>>

\* waits: a message waits, so a rewind refused at once cuts nothing.
Refuses(waits) ==
  /\ up /\ stage = "asking"
  /\ stage' = IF reach = "part" THEN (IF CutsHalf THEN "cutting" ELSE "idle")
              ELSE IF waits THEN "idle" ELSE "cutting"
  /\ asked' = IF stage' = "idle" THEN <<>> ELSE asked
  /\ UNCHANGED <<kind, up, runs, reach, chat, owed, removed, file, mem, undo, goal, count>>

\* The rows go and Rewound is stored in one transaction, which drops the stored rewind too.
Cut(n, inPlace) ==
  /\ asked' = <<>> /\ chat' = First(chat, n)
  /\ removed' = IF Remembers THEN removed \cup (Set(chat) \ Set(First(chat, n))) ELSE removed
  /\ owed' = IF inPlace \/ ~Remembers THEN <<>>
             ELSE IF Inherits = "all" THEN Append(owed, Len(chat))
             ELSE IF Inherits = "first" /\ owed /= <<>> THEN owed ELSE <<Len(chat)>>

\* A harness not cut in place is killed next.
CutLog ==
  /\ up /\ stage = "cutting" /\ Cut(goal, reach = "all")
  /\ undo' = <<chat, owed, removed>>
  /\ stage' = IF reach = "all" THEN "idle" ELSE "launching"
  /\ runs' = (reach = "all") /\ mem' = IF reach = "all" THEN mem ELSE <<>>
  /\ UNCHANGED <<kind, up, reach, file, goal, count>>

Launching == up /\ ~runs /\ stage \in {"idle", "launching"}
Kept == Len(chat)
Cuts == Kept > 0 /\ Len(file) \in Set(owed)

\* What claude resumes at: the row before the first one a rewind removed.
Branch == LET gone == {i \in 1..Len(file) : file[i] \in removed}
          IN IF gone = {} THEN file ELSE First(file, (CHOOSE i \in gone : \A j \in gone : i <= j) - 1)

\* OpenCode reverts in place, ahead of the launch's Init.
RevertsAtRest ==
  /\ Launching /\ kind = "opencode" /\ Cuts /\ Kept < Len(file)
  /\ file' = First(file, Kept) /\ stage' = "launching"
  /\ UNCHANGED <<kind, up, runs, reach, logs, mem, undo, goal, count>>

\* The driver's Init reaches the log with the id of the conversation it opened.
Launches ==
  /\ Launching
  /\ kind = "opencode" /\ Cuts => Kept = Len(file)
  /\ mem' = CASE kind = "claude" -> Branch
              [] owed /= <<>> /\ Kept = 0 -> <<>>
              [] kind /= "claude" /\ Cuts -> First(file, Kept)
              [] OTHER -> file
  /\ file' = IF kind = "claude" /\ mem' /= <<>> THEN file ELSE mem'
  /\ runs' = TRUE /\ owed' = <<>> /\ stage' = "idle" /\ reach' = "none" /\ undo' = <<>>
  /\ UNCHANGED <<kind, up, chat, removed, asked, goal, count>>

LaunchFails ==
  /\ up /\ stage = "launching" /\ ~runs /\ fails < MaxFails
  /\ kind = "opencode" /\ RevertLast => ~(owed /= <<>> /\ Len(file) = Kept)
  /\ fails' = fails + 1 /\ stage' = "idle" /\ reach' = "none" /\ undo' = <<>>
  /\ IF undo = <<>> \/ (reach = "part" /\ KeepsHalf) THEN UNCHANGED logs
     ELSE chat' = undo[1] /\ owed' = undo[2] /\ removed' = undo[3] /\ UNCHANGED asked
  /\ UNCHANGED <<kind, up, runs, file, mem, goal, next, rewinds, deaths>>

Dies ==
  /\ up /\ deaths < MaxDeaths
  /\ up' = FALSE /\ runs' = FALSE /\ stage' = "idle" /\ reach' = "none" /\ mem' = <<>> /\ undo' = <<>>
  /\ deaths' = deaths + 1
  /\ UNCHANGED <<kind, logs, file, goal, next, rewinds, fails>>

Starts ==
  /\ ~up /\ up' = TRUE
  /\ IF asked = <<>> THEN UNCHANGED logs ELSE Cut(asked[1], FALSE)
  /\ UNCHANGED <<kind, runs, stage, reach, file, mem, undo, goal, count>>

Next ==
  \/ Say \/ (\E k \in 0..MaxTurns : Rewind(k)) \/ Peel
  \/ (\E answers, cuts \in BOOLEAN : Reverts(answers, cuts)) \/ (\E waits \in BOOLEAN : Refuses(waits))
  \/ CutLog \/ RevertsAtRest \/ Launches \/ LaunchFails \/ Dies \/ Starts
  \/ UNCHANGED vars

Spec == Init /\ [][Next]_vars

-----------------------------------------------------------------------------
TypeOK ==
  /\ stage \in {"idle", "asking", "cutting", "launching"} /\ reach \in {"none", "part", "all"}
  /\ Len(owed) <= MaxRewinds /\ Len(asked) <= 1 /\ Len(chat) <= MaxTurns /\ Len(file) <= MaxTurns /\ (runs => up)

Settled == up /\ runs /\ stage = "idle"

\* An agent that can take a message has in mind no turn a rewind removed.
AgentForgets == Settled => Set(mem) \subseteq Set(chat)

\* Nor has it lost one the chat still shows.
AgentKeeps == Settled => Set(chat) \subseteq Set(mem)
=============================================================================
