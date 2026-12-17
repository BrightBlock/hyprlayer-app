------------------------------ MODULE PtyReopen ------------------------------
(* One PTY agent's tab across a server stop or crash and the tab's Restart.     *)
(* The server brings back the agents it stored (resume.rs resume_after_restart, *)
(* resume_pty under the terminal's resume lock, relaunch); the desktop's Restart *)
(* launches the conversation again in a new terminal (pty.rs relaunch, stream.rs *)
(* relaunch), and that launch replaces the stored agent holding the conversation *)
(* (terminals.rs supersede, under the same lock). A person may /clear, which     *)
(* moves the agent to a new conversation, or close the tab (terminals.rs close). *)
(* The agent may exit on its own (/exit), which keeps its row marked exited      *)
(* (release), and the desktop may restart, keeping its tabs (tabs/tree.rs).      *)
(* An agent another agent spawned shows in an adopted tab, whose Restart asks    *)
(* the server to relaunch it in place (resume.rs restart_pty_agent).             *)
(* Each step is one indivisible code step; the hook fold and the row writer are  *)
(* PtySessionRow's, so here the row follows the live agent at once.              *)
EXTENDS Integers, FiniteSets

CONSTANTS
  Locked,       \* supersede and the server's resume take the terminal's resume lock
  Follows,      \* the tab keeps the session its agent reports (agent.rs follow_session);
                \* FALSE: as before, the session list_pty_agents gives for a running agent
                \* (pty.rs resuming), else the one its launch reported
  HandOver,     \* a Restart resuming a named conversation leaves the old PTY to supersede
                \* (stream.rs hands_over); FALSE: it closes the old PTY first, as before
  IdleStays,    \* the restarted server brings back only agents cut off mid-turn, as before
  TabKeeps,     \* the tab keeps its agent's session across a desktop restart (TabSpec.session);
                \* FALSE: as before, only the view held it, so a stopped agent's tab forgets it
  Unseen,       \* the agent's engine keeps its conversations where the server's disk check
                \* can't find them (opencode: terminals.rs session_exists)
  RowResumes,   \* the server's relaunch resumes such an engine's conversation as its row names
                \* it (resume.rs resumable); FALSE: as before, it starts a fresh one
  ReadsTranscript, \* a launch resuming a conversation no row holds takes the reply its
                \* transcript ends on (terminals.rs launch_agent); FALSE: as before, none
  Adopted,      \* another agent spawned it: the tab's Restart relaunches it in place on the
                \* server (pty.rs restart_in_place → resume.rs restart_pty_agent)
  ExitKeeps,    \* an agent that exits on its own keeps its row, marked exited (release);
                \* FALSE: as before, release drops it
  SkipsExited,  \* a restarted server leaves an exited row down (resume_after_restart)
  Reaches,      \* an adopted tab whose agent is listed nowhere still sends its Restart
                \* (pty.rs tab_controls); FALSE: as before, the click does nothing
  MaxRestarts,
  MaxClicks,
  MaxClientRestarts

Terms == 1..2   \* 1: the tab's first launch; 2: the terminal its Restart opens
New == 2
Sess == 1..2    \* /clear moves the agent from conversation 1 to 2
Fresh == 3      \* a conversation the server started in place of the person's
                \* (0: none named, so the launch starts one)
NoRow == [has |-> FALSE, sess |-> 0, reply |-> 0, ex |-> FALSE]
Row(s, r) == [has |-> TRUE, sess |-> s, reply |-> r, ex |-> FALSE]

VARIABLES
  up,        \* the server runs
  proc,      \* [Terms -> BOOLEAN]: an agent process runs under the terminal
  row,       \* [Terms -> row]: the terminal's pty_agents row
  lock,      \* [Terms -> "free" | "srv"]: the server's resume holds the terminal's lock
  held,      \* [Terms -> row]: the row that resume read, which its launch upserts
  pending,   \* terminals the restarted server has yet to bring back
  cur,       \* the conversation the person last had the agent in
  replies,   \* [Sess -> 0..2]: each conversation's last reply, from its transcript (0: none)
  tab,       \* [term, sess, launch]: the tab's terminal (0: none), the session its agent
             \* reported, and the one its launch reported
  desk,      \* the Restart in flight: [at |-> "idle" | "launch", sess]
  exited,    \* the tab shows an agent that exited on its own, until a Restart
  silent,    \* a Restart click did nothing the person could see
  told,      \* a Restart was refused, and the tab said why
  closed, restarts, clicks, crestarts

vars == <<up, proc, row, lock, held, pending, cur, replies, tab, desk, exited, silent, told, closed,
          restarts, clicks, crestarts>>

ReplyOf(s) == IF s \in Sess THEN replies[s] ELSE 0

RowType == [has: BOOLEAN, sess: 0..3, reply: 0..2, ex: BOOLEAN]
TypeOK ==
  /\ up \in BOOLEAN /\ proc \in [Terms -> BOOLEAN] /\ row \in [Terms -> RowType]
  /\ lock \in [Terms -> {"free", "srv"}] /\ held \in [Terms -> RowType]
  /\ pending \subseteq Terms /\ cur \in Sess /\ replies \in [Sess -> 0..2]
  /\ tab.term \in 0..2 /\ tab.sess \in 0..3 /\ tab.launch \in 0..3
  /\ desk.at \in {"idle", "launch"} /\ exited \in BOOLEAN /\ closed \in BOOLEAN
  /\ silent \in BOOLEAN /\ told \in BOOLEAN

Init ==
  /\ up = TRUE /\ proc = [t \in Terms |-> t = 1]
  /\ row = [t \in Terms |-> IF t = 1 THEN Row(1, 0) ELSE NoRow]
  /\ lock = [t \in Terms |-> "free"] /\ held = [t \in Terms |-> NoRow]
  /\ pending = {} /\ cur = 1 /\ replies = [s \in Sess |-> 0]
  /\ tab = [term |-> 1, sess |-> 1, launch |-> 1]
  /\ desk = [at |-> "idle", sess |-> 0]
  /\ exited = FALSE /\ silent = FALSE /\ told = FALSE /\ closed = FALSE /\ restarts = 0 /\ clicks = 0 /\ crestarts = 0

Free(t) == Locked => lock[t] = "free"

(* ---------------- the agent and its person ---------------- *)

\* A turn ends with a reply, in the conversation the agent is in.
Turn ==
  /\ up /\ \E t \in Terms:
       /\ proc[t] /\ row[t].sess \in Sess
       /\ replies' = [replies EXCEPT ![row[t].sess] = row[t].sess]
       /\ row' = [row EXCEPT ![t].reply = row[t].sess]
  /\ UNCHANGED <<up, proc, lock, held, pending, cur, tab, desk, exited, silent, told, closed, restarts, clicks,
                 crestarts>>

\* /clear in the tab: a new conversation with no reply; the tab hears the agent's report.
Clear ==
  /\ up /\ ~closed /\ desk.at = "idle" /\ cur = 1
  /\ \E t \in Terms:
       /\ proc[t] /\ tab.term = t /\ row[t].sess = 1
       /\ row' = [row EXCEPT ![t] = Row(2, 0)]
       /\ tab' = [tab EXCEPT !.sess = 2]
  /\ cur' = 2
  /\ UNCHANGED <<up, proc, lock, held, pending, replies, desk, exited, silent, told, closed, restarts, clicks,
                 crestarts>>

\* The person closes the tab: terminals.rs close, under the resume lock, kills it and drops its row.
CloseTab ==
  /\ up /\ ~closed /\ desk.at = "idle" /\ tab.term # 0 /\ Free(tab.term)
  /\ proc' = [proc EXCEPT ![tab.term] = FALSE]
  /\ row' = [row EXCEPT ![tab.term] = NoRow]
  /\ closed' = TRUE /\ tab' = [tab EXCEPT !.term = 0]
  /\ UNCHANGED <<up, lock, held, pending, cur, replies, desk, exited, silent, told, restarts, clicks, crestarts>>

\* The agent exits on its own (/exit, a crash): release keeps its row marked exited (before,
\* dropped it), and the tab stays open on it.
Exit ==
  /\ up /\ ~closed /\ desk.at = "idle" /\ tab.term # 0 /\ proc[tab.term] /\ Free(tab.term)
  /\ proc' = [proc EXCEPT ![tab.term] = FALSE]
  /\ row' = [row EXCEPT ![tab.term] = IF ExitKeeps THEN [@ EXCEPT !.ex = TRUE] ELSE NoRow]
  /\ exited' = TRUE
  /\ UNCHANGED <<up, lock, held, pending, cur, replies, tab, desk, silent, told, closed, restarts, clicks,
                 crestarts>>

(* ---------------- the desktop ---------------- *)

\* The desktop quits and starts again with its tabs. A running agent's tab learns its session as it
\* reattaches (agent.rs reconcile_agent); a stopped one's knows only what the tab kept.
ClientRestart ==
  /\ ~closed /\ desk.at = "idle" /\ crestarts < MaxClientRestarts
  /\ LET s == IF up /\ tab.term # 0 /\ proc[tab.term] THEN row[tab.term].sess
              ELSE IF TabKeeps THEN tab.sess ELSE 0
     IN tab' = [tab EXCEPT !.sess = s, !.launch = s]
  /\ crestarts' = crestarts + 1
  /\ UNCHANGED <<up, proc, row, lock, held, pending, cur, replies, desk, exited, silent, told, closed, restarts,
                 clicks>>

(* ---------------- the server ---------------- *)

\* A stop or a crash: every agent dies with it, its rows stay (server_stopping, release), and a
\* Restart's launch in flight fails.
Down ==
  /\ up /\ restarts < MaxRestarts
  /\ up' = FALSE /\ proc' = [t \in Terms |-> FALSE]
  /\ lock' = [t \in Terms |-> "free"] /\ held' = [t \in Terms |-> NoRow] /\ pending' = {}
  /\ desk' = [at |-> "idle", sess |-> 0] /\ restarts' = restarts + 1
  /\ UNCHANGED <<row, cur, replies, tab, exited, silent, told, closed, clicks, crestarts>>

\* resume_after_restart reads every stored row once, as the server starts (resume.rs:775), and
\* drops the exited ones there (:776); it waits for a client, then resumes the rest one at a time.
Up ==
  /\ ~up /\ up' = TRUE
  /\ pending' = {t \in Terms : row[t].has /\ ~(SkipsExited /\ row[t].ex)}
  /\ UNCHANGED <<proc, row, lock, held, cur, replies, tab, desk, exited, silent, told, closed, restarts, clicks,
                 crestarts>>

\* resume_pty takes the terminal's resume lock and reads its row (stored, resume.rs:171); a row gone (a closed
\* tab, a superseded agent) brings back nothing, and restart_skip (:80) leaves down a row exited
\* since the pass's first read (finding 24). Before the fix only a turn cut short came back,
\* and this model's agent is idle when the server stops (PtySessionRow covers the cut turn).
ServerReads(t) ==
  /\ up /\ t \in pending /\ Free(t)
  /\ pending' = pending \ {t}
  /\ IF row[t].has /\ ~proc[t] /\ ~IdleStays /\ ~(SkipsExited /\ row[t].ex)
     THEN lock' = [lock EXCEPT ![t] = "srv"] /\ held' = [held EXCEPT ![t] = row[t]]
     ELSE UNCHANGED <<lock, held>>
  /\ UNCHANGED <<up, proc, row, cur, replies, tab, desk, exited, silent, told, closed, restarts, clicks,
                 crestarts>>

\* relaunch: launch_agent under the same id, upserting the row it read, then the lock goes. The
\* tab showing it follows (agent.rs follow_agent → come_back) and hears its session. A conversation
\* the server can't find on disk, before RowResumes, started fresh with no reply.
ServerLaunches(t) ==
  /\ up /\ lock[t] = "srv"
  /\ LET launched == IF Unseen /\ ~RowResumes THEN Row(Fresh, 0) ELSE [held[t] EXCEPT !.ex = FALSE]
     IN /\ row' = [row EXCEPT ![t] = launched]
        /\ tab' = IF tab.term = t THEN [tab EXCEPT !.sess = launched.sess] ELSE tab
  /\ proc' = [proc EXCEPT ![t] = TRUE]
  /\ lock' = [lock EXCEPT ![t] = "free"] /\ held' = [held EXCEPT ![t] = NoRow]
  /\ UNCHANGED <<up, pending, cur, replies, desk, exited, silent, told, closed, restarts, clicks, crestarts>>

(* ---------------- the desktop's Restart ---------------- *)

\* The person clicks Restart, whatever the tab shows. It resumes the session the tab holds, and a
\* tab that holds none (0) starts a fresh conversation. With
\* HandOver it closes nothing yet; before, it closed the old PTY first (terminal_close, which
\* drops the row), under that terminal's resume lock.
Click ==
  /\ up /\ ~closed /\ desk.at = "idle" /\ clicks < MaxClicks /\ tab.term # 0 /\ ~Adopted
  /\ LET listed == proc[tab.term]
         s == IF Follows \/ listed THEN tab.sess ELSE tab.launch
     IN desk' = [at |-> "launch", sess |-> s]
  /\ IF HandOver
     THEN UNCHANGED <<proc, row, tab>>
     ELSE /\ Free(tab.term)
          /\ proc' = [proc EXCEPT ![tab.term] = FALSE]
          /\ row' = [row EXCEPT ![tab.term] = NoRow]
          /\ tab' = [tab EXCEPT !.term = 0]
  /\ clicks' = clicks + 1
  /\ UNCHANGED <<up, lock, held, pending, cur, replies, exited, silent, told, closed, restarts,
                 crestarts>>

\* An adopted tab's Restart on a stopped agent: restart_pty_agent, under the terminal's resume lock,
\* relaunches its row under the same id in its own conversation, or refuses with a reason the tab
\* shows (a toast). A running one's Restart kills and relaunches it the same way, so it changes
\* nothing here. Before Reaches, a stopped agent listed nowhere gave the tab no controls, and the
\* click did nothing.
ClickInPlace ==
  /\ up /\ ~closed /\ clicks < MaxClicks /\ tab.term # 0 /\ Adopted /\ Free(tab.term)
  /\ LET t == tab.term IN
     CASE proc[t] -> UNCHANGED <<proc, row, tab, exited, silent, told>>
       [] ~Reaches -> silent' = TRUE /\ UNCHANGED <<proc, row, tab, exited, told>>
       [] row[t].has ->
            /\ proc' = [proc EXCEPT ![t] = TRUE]
            /\ row' = [row EXCEPT ![t].ex = FALSE]
            /\ tab' = [tab EXCEPT !.sess = row[t].sess]
            /\ exited' = FALSE
            /\ UNCHANGED <<silent, told>>
       [] OTHER -> told' = TRUE /\ UNCHANGED <<proc, row, tab, exited, silent>>
  /\ clicks' = clicks + 1
  /\ UNCHANGED <<up, lock, held, pending, cur, replies, desk, closed, restarts, crestarts>>

\* launch_agent resuming desk.sess: supersede takes the lock of the stored agent holding that
\* conversation, kills it and drops its row, and the new launch takes its reply, or with no such
\* row the reply its transcript ends on; then the new terminal starts, and the tab shows it.
DeskLaunches ==
  /\ up /\ desk.at = "launch"
  /\ LET holders == {t \in Terms : desk.sess # 0 /\ row[t].has /\ row[t].sess = desk.sess}
         took(t) == IF t # 0 THEN row[t].reply
                    ELSE IF ReadsTranscript THEN ReplyOf(desk.sess) ELSE 0
     IN \E t \in IF holders = {} THEN {0} ELSE holders:
          /\ t # 0 => Free(t)
          /\ LET gone == IF t = 0 THEN {} ELSE {t}
             IN /\ proc' = [u \in Terms |-> IF u = New THEN TRUE ELSE IF u \in gone THEN FALSE ELSE proc[u]]
                /\ row' = [u \in Terms |-> IF u = New THEN Row(desk.sess, took(t))
                                           ELSE IF u \in gone THEN NoRow ELSE row[u]]
  /\ tab' = [term |-> New, sess |-> desk.sess, launch |-> desk.sess]
  /\ desk' = [at |-> "idle", sess |-> 0] /\ exited' = FALSE
  /\ UNCHANGED <<up, lock, held, pending, cur, replies, silent, told, closed, restarts, clicks,
                 crestarts>>

Next ==
  \/ Turn \/ Clear \/ CloseTab \/ Exit \/ ClientRestart \/ Down \/ Up \/ Click \/ DeskLaunches
  \/ ClickInPlace
  \/ \E t \in Terms: ServerReads(t) \/ ServerLaunches(t)
  \/ UNCHANGED vars

Spec == Init /\ [][Next]_vars

(* ---------------- The rules ---------------- *)

Settled == up /\ pending = {} /\ (\A t \in Terms: lock[t] = "free") /\ desk.at = "idle"

\* Never two agents for the one tab, whatever the server's resume and the tab's Restart do.
OneAgent == Cardinality({t \in Terms : proc[t]}) <= 1

\* Once the server is back and nothing is in flight, an open tab runs its agent: a server stop or
\* crash closes no tab. An agent that exited on its own stays so until its Restart.
OpenTabsComeBack == Settled /\ ~closed /\ ~exited => \E t \in Terms: proc[t] /\ tab.term = t

\* An agent that exited on its own stays down until a Restart brings it back: a server restart
\* does not (finding 23).
ExitedStaysDown == exited => \A t \in Terms: ~proc[t]

\* A Restart always does something the person sees: the agent comes back, or the tab says why.
RestartAnswers == ~silent

\* A Restart on an agent that exited on its own resumes it, rather than refusing (finding 23).
RestartResumes == ~told

\* A closed tab's agent never comes back.
ClosedStaysDown == closed => \A t \in Terms: ~proc[t]

\* Every agent that runs is in the conversation the person last had it in.
ResumesItsConversation == \A t \in Terms: proc[t] => row[t].sess = cur

\* Once settled, a running agent shows its conversation's last reply.
KeepsItsReply == Settled => \A t \in Terms: proc[t] => row[t].reply = ReplyOf(row[t].sess)

\* Not a rule: it must FAIL, which shows an agent runs again after a restart.
NeverBack == ~(restarts > 0 /\ \E t \in Terms: proc[t])
================================================================================
