----------------------------- MODULE PtySessionRow -----------------------------
(* One hooked PTY agent's per-session state and its stored row (pty_agents.rs:   *)
(* fold's SessionStart clear, publish/emit/save_entry/next_saved, the PtyStore   *)
(* writer; store/pty_agents.rs sync_pty_agent; resume.rs relaunch and            *)
(* terminals.rs's seed from the row), across a /clear that starts a new session, *)
(* late transcript reads and statusLine reports, a server stop or crash, and the *)
(* restart resume. Each datum is tagged with the session it came from (0: none). *)
EXTENDS Integers, Sequences, FiniteSets

CONSTANTS
  Engine,       \* "claude" | "codex"
  Async,        \* hooks reach the server in any order
  MaxSess,      \* sessions the process goes through (/clear or /new starts the next)
  MaxTurns,
  MaxRestarts,  \* server stops or crashes
  Crashes,      \* a restart may be a crash, which loses the writer's queue
  MaxSide,      \* transcript reads and statusLine reports in flight at once
  MaxPipe,
  Fixed         \* TRUE: the suggested fixes (see SKILL.md)

Claude == Engine = "claude"
Sess == 1..MaxSess
Tag == 0..MaxSess
MaxResumes == 3   \* MAX_PTY_RESUMES, resume.rs:34
Rec(w, p, r, t, c) == [working |-> w, psid |-> p, reply |-> r, tasks |-> t, ctx |-> c]

VARIABLES
  \* the agent process
  alive, sess, began, turn,
  \* the server and its live entry
  up, live, st, psid, reply, tasks, ctx, nudge, saved,
  pipe,      \* hooks in flight: [ev, s] with s the session the process was in
  side,      \* reads and reports in flight: [k |-> "read" | "rollout" | "status", s, tag]
  queue,     \* PtyStore's channel: syncs not yet written
  row,       \* the pty_agents row: Rec plus resumes
  resumes,
  \* history for the rules
  cutSess,   \* at the last stop or crash: the session the server knew it mid-turn in, or 0
  begun,     \* the session of the last SessionStart the server folded
  lastSess,  \* at the last stop or crash: begun
  resumedSess, \* the session the restart resumed
  verdict,   \* after a restart: "resumed", "skipped", or "none" yet
  turns, restarts

vars == <<alive, sess, began, turn, up, live, st, psid, reply, tasks, ctx, nudge, saved, pipe, side,
          queue, row, resumes, cutSess, begun, lastSess, resumedSess, verdict, turns, restarts>>

RecType == [working: BOOLEAN, psid: Tag, reply: Tag, tasks: Tag, ctx: Tag]
TypeOK ==
  /\ alive \in BOOLEAN /\ sess \in Sess /\ began \in BOOLEAN /\ turn \in {"idle", "running"}
  /\ up \in BOOLEAN /\ live \in BOOLEAN
  /\ st \in {"Starting", "Idle", "Working", "Exited"}
  /\ psid \in Tag /\ reply \in Tag /\ tasks \in Tag /\ ctx \in Tag
  /\ nudge \in BOOLEAN /\ saved \in RecType /\ row \in RecType
  /\ verdict \in {"none", "resumed", "skipped"}

Init ==
  /\ alive = TRUE /\ sess = 1 /\ began = FALSE /\ turn = "idle"
  /\ up = TRUE /\ live = TRUE /\ st = "Starting"
  /\ psid = 0 /\ reply = 0 /\ tasks = 0 /\ ctx = 0 /\ nudge = FALSE
  /\ saved = Rec(FALSE, 0, 0, 0, 0) /\ row = Rec(FALSE, 0, 0, 0, 0) /\ resumes = 0
  /\ pipe = <<>> /\ side = {} /\ queue = <<>>
  /\ cutSess = 0 /\ begun = 0 /\ lastSess = 0 /\ resumedSess = 0 /\ verdict = "none" /\ turns = 0 /\ restarts = 0

AgentReady == Async \/ pipe = <<>>
Emit(hs) == Len(pipe) + Len(hs) <= MaxPipe /\ pipe' = pipe \o hs
H(e, s) == [ev |-> e, s |-> s]

(* ---------------- save_entry and next_saved, pty_agents.rs:1136, :1227 ---------------- *)

\* What a change leaves the row: an Idle agent still owed its nudge, or one Starting or
\* Exited, keeps the stored turn. last_reply and the session id fall back to the stored
\* ones (next_saved's or_else); Fixed: last_reply follows the live one.
Next4(s, n, p, r, t, c) ==
  Rec(IF s \in {"Starting", "Exited"} \/ (s = "Idle" /\ n) THEN saved.working ELSE s = "Working",
      IF p # 0 THEN p ELSE saved.psid,
      IF r # 0 \/ Fixed THEN r ELSE saved.reply,
      t, c)

\* emit → save: clears an owed nudge once mid-turn, then queues a sync if the row would change.
Save(s, p, r, t, c) ==
  LET n == nudge /\ s # "Working"
      nx == Next4(s, n, p, r, t, c)
  IN /\ st' = s /\ psid' = p /\ reply' = r /\ tasks' = t /\ ctx' = c /\ nudge' = n
     /\ IF nx # saved
        THEN saved' = nx /\ queue' = Append(queue, [rec |-> nx, done |-> saved.working /\ ~nx.working])
        ELSE UNCHANGED <<saved, queue>>

\* The writer thread: sync_pty_agent, store/pty_agents.rs:179. COALESCE keeps a stored
\* provider_session_id and last_reply when the sync carries none; Fixed: last_reply = ?6.
Write ==
  /\ queue # <<>>
  /\ LET q == Head(queue).rec
     IN row' = Rec(q.working,
                   IF q.psid # 0 THEN q.psid ELSE row.psid,
                   IF q.reply # 0 \/ Fixed THEN q.reply ELSE row.reply,
                   q.tasks, q.ctx)
  /\ resumes' = IF Head(queue).done THEN 0 ELSE resumes
  /\ queue' = Tail(queue)
  /\ UNCHANGED <<alive, sess, began, turn, up, live, st, psid, reply, tasks, ctx, nudge, saved,
                 pipe, side, cutSess, begun, lastSess, resumedSess, verdict, turns, restarts>>

(* ---------------- apply and fold, pty_agents.rs:701, :1373 ---------------- *)

\* A claude hook on UserPromptSubmit, PostToolUse or Stop starts a transcript read of its own
\* transcript_path, tagged with the session the entry is in once folded (:764-777); it lands only
\* while the entry is still in that session (:965). A codex hook starts a rollout read (:759).
Reads(h, p) ==
  IF Claude
  THEN IF h.ev \in {"UserPromptSubmit", "PostToolUse", "Stop"}
       THEN {[k |-> "read", s |-> h.s, tag |-> p]} ELSE {}
  ELSE {[k |-> "rollout", s |-> h.s, tag |-> p]}

Deliver ==
  /\ up /\ live /\ pipe # <<>>
  /\ \E i \in IF Async THEN 1..Len(pipe) ELSE {1}:
       LET h == pipe[i]
           new == h.ev = "SessionStart" /\ psid # 0 /\ psid # h.s
           p1 == IF h.ev = "SessionStart" THEN h.s ELSE IF psid = 0 THEN h.s ELSE psid
           s1 == CASE h.ev = "SessionStart" ->
                        IF st \in {"Starting", "Exited"} THEN "Idle" ELSE st
                   [] h.ev \in {"UserPromptSubmit", "PostToolUse"} -> "Working"
                   [] h.ev = "Stop" -> "Idle"
                   [] h.ev = "SessionEnd" -> "Exited"
           r1 == IF h.ev = "Stop" THEN h.s ELSE IF new THEN 0 ELSE reply
           \* codex's update_plan rides its PostToolUse (signal.plan, :1438).
           t1 == IF ~Claude /\ h.ev = "PostToolUse" THEN h.s ELSE IF new THEN 0 ELSE tasks
           c1 == IF new THEN 0 ELSE ctx
           rd == Reads(h, p1)
       IN /\ Cardinality(side \cup rd) <= MaxSide
          /\ side' = side \cup rd
          /\ Save(s1, p1, r1, t1, c1)
          /\ pipe' = SubSeq(pipe, 1, i - 1) \o SubSeq(pipe, i + 1, Len(pipe))
          /\ begun' = IF h.ev = "SessionStart" THEN h.s ELSE begun
  /\ UNCHANGED <<alive, sess, began, turn, up, live, row, resumes, cutSess, lastSess, resumedSess, verdict,
                 turns, restarts>>

\* read_claude_tasks (:946): the task list, only while the entry is in the session it read for.
\* read_rollout (:918): codex's context, whatever session the entry is in now. Fixed: only
\* while the entry is in the session it read for, as read_claude_tasks.
\* report_status (:832): claude's statusLine names its session and context, and its session id
\* wins. Fixed: a report naming another session than a SessionStart set is dropped.
Land ==
  /\ up /\ live
  /\ \E x \in side:
       /\ side' = side \ {x}
       /\ CASE x.k = "read" ->
                 IF psid = x.tag THEN Save(st, psid, reply, x.s, ctx)
                 ELSE UNCHANGED <<st, psid, reply, tasks, ctx, nudge, saved, queue>>
            [] x.k = "rollout" /\ (~Fixed \/ psid = x.tag) -> Save(st, psid, reply, tasks, x.s)
            [] x.k = "status" /\ (~Fixed \/ psid \in {0, x.s}) -> Save(st, x.s, reply, tasks, x.s)
            [] OTHER -> UNCHANGED <<st, psid, reply, tasks, ctx, nudge, saved, queue>>
  /\ UNCHANGED <<alive, sess, began, turn, up, live, pipe, row, resumes, cutSess, begun, lastSess, resumedSess, verdict,
                 turns, restarts>>

(* ---------------- the agent ---------------- *)

Unchanged_server == UNCHANGED <<up, live, st, psid, reply, tasks, ctx, nudge, saved, queue, row,
                                resumes, cutSess, begun, lastSess, resumedSess, verdict, restarts>>

Boot ==
  /\ AgentReady /\ alive /\ ~began
  /\ Emit(<<H("SessionStart", sess)>>)
  /\ began' = TRUE
  /\ UNCHANGED <<alive, sess, turn, side, turns>> /\ Unchanged_server

\* A prompt: the person's, or the restart nudge once the agent reads Idle (send_first_prompt).
Prompt ==
  /\ AgentReady /\ alive /\ began /\ turn = "idle" /\ turns < MaxTurns
  /\ (nudge => st = "Idle")
  /\ Emit(<<H("UserPromptSubmit", sess)>>)
  /\ turn' = "running" /\ turns' = turns + 1
  /\ UNCHANGED <<alive, sess, began, side>> /\ Unchanged_server

\* A tool call that changes the task list: claude's TodoWrite, codex's update_plan.
ListTool ==
  /\ AgentReady /\ alive /\ turn = "running"
  /\ Emit(<<H("PostToolUse", sess)>>)
  /\ UNCHANGED <<alive, sess, began, turn, side, turns>> /\ Unchanged_server

TurnEnds ==
  /\ AgentReady /\ alive /\ turn = "running"
  /\ Emit(<<H("Stop", sess)>>)
  /\ turn' = "idle"
  /\ UNCHANGED <<alive, sess, began, side, turns>> /\ Unchanged_server

\* /clear (claude) or /new (codex): SessionEnd, then SessionStart with the next session's id.
NewSession ==
  /\ AgentReady /\ alive /\ began /\ turn = "idle" /\ sess < MaxSess
  /\ Emit(<<H("SessionEnd", sess), H("SessionStart", sess + 1)>>)
  /\ sess' = sess + 1
  /\ UNCHANGED <<alive, began, turn, side, turns>> /\ Unchanged_server

\* claude runs its statusLine on its own schedule; the face reports it on its own connection.
StatusLine ==
  /\ Claude /\ alive /\ began /\ up /\ Cardinality(side) < MaxSide
  /\ side' = side \cup {[k |-> "status", s |-> sess, tag |-> 0]}
  /\ UNCHANGED <<alive, sess, began, turn, pipe, turns>> /\ Unchanged_server

(* ---------------- stop, crash, restart and resume ---------------- *)

\* shutdown, runtime/mod.rs:754: server_stopping saves every entry and flushes the writer (:267),
\* then the PTYs are killed; their exits keep the rows (release, :430). A crash loses the
\* writer's queue. Either way the agent dies with the server, and hooks in flight are lost.
Down(graceful) ==
  /\ up /\ restarts < MaxRestarts
  \* Fixed: the turn flag is written before the change is published, so a crash keeps it too.
  /\ IF graceful \/ Fixed
     THEN \* the flush writes the whole queue, in order
          LET fold[i \in 0..Len(queue)] ==
                IF i = 0 THEN [r |-> row, n |-> resumes]
                ELSE LET prev == fold[i - 1]
                         q == queue[i].rec
                     IN [r |-> Rec(q.working,
                                   IF q.psid # 0 THEN q.psid ELSE prev.r.psid,
                                   IF q.reply # 0 \/ Fixed THEN q.reply ELSE prev.r.reply,
                                   q.tasks, q.ctx),
                         n |-> IF queue[i].done THEN 0 ELSE prev.n]
          IN row' = fold[Len(queue)].r /\ resumes' = fold[Len(queue)].n
     ELSE UNCHANGED <<row, resumes>>
  /\ queue' = <<>>
  /\ UNCHANGED resumedSess
  /\ up' = FALSE /\ live' = FALSE /\ alive' = FALSE /\ pipe' = <<>> /\ side' = {}
  \* Mid-turn as the server knew it: a turn whose UserPromptSubmit never landed is the server's
  \* to miss, not the row's.
  /\ cutSess' = IF live /\ (st = "Working" \/ (nudge /\ saved.working)) THEN sess ELSE 0
  /\ lastSess' = begun
  /\ restarts' = restarts + 1 /\ verdict' = "none"
  /\ UNCHANGED <<sess, began, turn, st, psid, reply, tasks, ctx, nudge, saved, turns, begun>>

\* resume_after_restart → resume_pty → restart_skip (resume.rs:72): only a row that was
\* mid-turn, with a conversation, under MAX_PTY_RESUMES. relaunch (:260) bumps resumes
\* (record_pty_resume), launches `--resume <row's session>`, and terminals.rs:695-731 seeds the
\* entry from the row with the nudge owed.
Up ==
  /\ ~up
  /\ up' = TRUE
  /\ IF row.working /\ row.psid # 0 /\ resumes < MaxResumes
     THEN /\ live' = TRUE /\ alive' = TRUE /\ sess' = row.psid /\ began' = FALSE
          /\ turn' = "idle" /\ st' = "Starting"
          /\ psid' = row.psid /\ reply' = row.reply /\ tasks' = row.tasks /\ ctx' = row.ctx
          /\ nudge' = TRUE /\ saved' = row /\ resumes' = resumes + 1
          /\ verdict' = "resumed" /\ resumedSess' = row.psid /\ begun' = 0
     ELSE /\ verdict' = "skipped"
          /\ UNCHANGED <<live, alive, sess, began, turn, st, psid, reply, tasks, ctx, nudge, saved,
                         resumes, resumedSess, begun>>
  /\ UNCHANGED <<pipe, side, queue, row, cutSess, lastSess, turns, restarts>>

Next ==
  \/ Deliver \/ Land \/ Write
  \/ Boot \/ Prompt \/ ListTool \/ TurnEnds \/ NewSession \/ StatusLine
  \/ Down(TRUE) \/ (Crashes /\ Down(FALSE)) \/ Up
  \/ UNCHANGED vars

Spec == Init /\ [][Next]_vars

(* ---------------- The rules ---------------- *)

Quiescent == up /\ pipe = <<>> /\ side = {}

\* Once everything in flight has landed, what the agent shows (its session id, last reply,
\* task list and context) comes from the session it is in.
SessionDataFresh ==
  Quiescent /\ live /\ began =>
    /\ psid = sess
    /\ reply \in {0, sess} /\ tasks \in {0, sess} /\ ctx \in {0, sess}

\* Once the writer is idle too, the stored row says what the live agent shows.
RowMatchesLive ==
  Quiescent /\ live /\ began /\ queue = <<>> =>
    /\ row.psid = psid /\ row.reply = reply /\ row.tasks = tasks /\ row.ctx = ctx
    /\ (~nudge /\ st \in {"Idle", "Working"} => row.working = (st = "Working"))

\* A restart resumes the agent exactly when the stop or crash cut a turn, into the
\* conversation it was in.
ResumeMatchesCut ==
  verdict # "none" => ((verdict = "resumed") <=> (cutSess # 0))
ResumesItsConversation ==
  verdict = "resumed" => resumedSess = lastSess

\* Not a rule: it must FAIL, which shows a restart resume is reachable, so the two rules above
\* do not pass for want of one.
NeverResumed == verdict # "resumed"
================================================================================
