----------------------------- MODULE PtySessionRow -----------------------------
(* One hooked PTY agent's per-session state and its stored row (pty_agents.rs:   *)
(* fold's SessionStart clear, publish/emit/save_entry/next_saved, the PtyStore   *)
(* writer; store/pty_agents.rs sync_pty_agent; resume.rs relaunch and            *)
(* terminals.rs's seed from the row), across a /clear that starts a new session, *)
(* late transcript reads and statusLine reports, a server stop or crash, and the *)
(* restart resume. Each datum is tagged with the session it came from (0: none). *)
(* A codex with its app-server (Remote) learns of /new's thread from thread/started *)
(* (codex_remote.rs notified → thread_started) and its context from tokenUsage.    *)
(* A codex launch, and an embedded one's resume, is seen up once its composer shows    *)
(* (watch_codex_tui).                                                                 *)
EXTENDS Integers, Sequences, FiniteSets

CONSTANTS
  Engine,       \* "claude" | "codex"
  Remote,       \* codex with its app-server (CodexRemote); FALSE: embedded (Windows, a long socket path)
  Async,        \* hooks reach the server in any order
  MaxSess,      \* sessions the process goes through (/clear or /new starts the next)
  MaxTurns,
  MaxRestarts,  \* server stops or crashes
  Crashes,      \* a restart may be a crash, which loses the writer's queue
  MaxSide,      \* transcript reads and statusLine reports in flight at once
  MaxPipe,
  Fixed         \* TRUE: finding 7's suggested crash-safe turn flag (see SKILL.md)

Claude == Engine = "claude"
Sess == 1..MaxSess
Tag == 0..MaxSess
MaxResumes == 3   \* MAX_PTY_RESUMES, resume.rs:36
Rec(w, p, r, t, c) == [working |-> w, psid |-> p, reply |-> r, tasks |-> t, ctx |-> c]

VARIABLES
  \* the agent process
  alive, sess, began, turn,
  owed,      \* codex: /new left its next prompt to send the new session's SessionStart
  \* the server and its live entry
  up, live, st, psid, reply, tasks, ctx, nudge, saved,
  pipe,      \* hooks in flight: [ev, s] with s the session the process was in
  side,      \* reads and reports in flight: [k |-> "read" | "rollout" | "status" | "usage" | "started" | "loaded" | "shown", s, tag]
  queue,     \* PtyStore's channel: syncs not yet written
  row,       \* the pty_agents row: Rec plus resumes
  resumes,
  \* history for the rules
  cutSess,   \* at the last stop or crash: the session the server knew it mid-turn in, or 0
  begun,     \* the session the server last learned the agent began (SessionStart, a first statusLine)
  lastSess,  \* at the last stop or crash: begun
  resumedSess, \* the session the restart resumed
  verdict,   \* after a restart: "resumed" (with the nudge), "reopened" (idle), "skipped", or "none" yet
  turns, restarts

vars == <<alive, sess, began, turn, owed, up, live, st, psid, reply, tasks, ctx, nudge, saved, pipe, side,
          queue, row, resumes, cutSess, begun, lastSess, resumedSess, verdict, turns, restarts>>

RecType == [working: BOOLEAN, psid: Tag, reply: Tag, tasks: Tag, ctx: Tag]
TypeOK ==
  /\ alive \in BOOLEAN /\ sess \in Sess /\ began \in BOOLEAN /\ turn \in {"idle", "running"}
  /\ owed \in BOOLEAN
  /\ up \in BOOLEAN /\ live \in BOOLEAN
  /\ st \in {"Starting", "Idle", "Working", "Exited"}
  /\ psid \in Tag /\ reply \in Tag /\ tasks \in Tag /\ ctx \in Tag
  /\ nudge \in BOOLEAN /\ saved \in RecType /\ row \in RecType
  /\ verdict \in {"none", "resumed", "reopened", "skipped"}

\* codex (0.174) fires no hook before its first prompt, so a launch's server watches its screen
\* for the composer (terminals.rs → watch_codex_tui → tui_up).
Launched(s) == IF ~Claude THEN {[k |-> "shown", s |-> s, tag |-> 0]} ELSE {}

Init ==
  /\ alive = TRUE /\ sess = 1 /\ began = FALSE /\ turn = "idle" /\ owed = FALSE
  /\ up = TRUE /\ live = TRUE /\ st = "Starting"
  /\ psid = 0 /\ reply = 0 /\ tasks = 0 /\ ctx = 0 /\ nudge = FALSE
  /\ saved = Rec(FALSE, 0, 0, 0, 0) /\ row = Rec(FALSE, 0, 0, 0, 0) /\ resumes = 0
  /\ pipe = <<>> /\ side = Launched(1) /\ queue = <<>>
  /\ cutSess = 0 /\ begun = 0 /\ lastSess = 0 /\ resumedSess = 0 /\ verdict = "none" /\ turns = 0 /\ restarts = 0

AgentReady == Async \/ pipe = <<>>
Emit(hs) == Len(pipe) + Len(hs) <= MaxPipe /\ pipe' = pipe \o hs
H(e, s) == [ev |-> e, s |-> s]

(* ---------------- save_entry and next_saved, pty_agents.rs:1551, :1680 ---------------- *)

\* What a change leaves the row: an Idle agent still owed its nudge, or one Starting or
\* Exited, keeps the stored turn. The session id falls back to the stored one (next_saved's
\* or_else); last_reply follows the live one, None included.
Next4(s, n, p, r, t, c) ==
  Rec(IF s \in {"Starting", "Exited"} \/ (s = "Idle" /\ n) THEN saved.working ELSE s = "Working",
      IF p # 0 THEN p ELSE saved.psid,
      r,
      t, c)

\* emit → save: clears an owed nudge once mid-turn, then queues a sync if the row would change.
Save(s, p, r, t, c) ==
  LET n == nudge /\ s # "Working"
      nx == Next4(s, n, p, r, t, c)
  IN /\ st' = s /\ psid' = p /\ reply' = r /\ tasks' = t /\ ctx' = c /\ nudge' = n
     /\ IF nx # saved
        THEN saved' = nx /\ queue' = Append(queue, [rec |-> nx, done |-> saved.working /\ ~nx.working])
        ELSE UNCHANGED <<saved, queue>>

\* The writer thread: sync_pty_agent, store/pty_agents.rs. COALESCE keeps a stored
\* provider_session_id when the sync carries none; last_reply is written as given (?6).
Write ==
  /\ queue # <<>>
  /\ LET q == Head(queue).rec
     IN row' = Rec(q.working,
                   IF q.psid # 0 THEN q.psid ELSE row.psid,
                   q.reply,
                   q.tasks, q.ctx)
  /\ resumes' = IF Head(queue).done THEN 0 ELSE resumes
  /\ queue' = Tail(queue)
  /\ UNCHANGED <<alive, sess, began, turn, owed, up, live, st, psid, reply, tasks, ctx, nudge, saved,
                 pipe, side, cutSess, begun, lastSess, resumedSess, verdict, turns, restarts>>

(* ---------------- apply and fold, pty_agents.rs:1058, :1871 ---------------- *)

\* A claude hook on UserPromptSubmit, PostToolUse or Stop starts a transcript read of its own
\* transcript_path, tagged with the session the hook names (signal_session); it lands only
\* while the entry is still in that session (read_claude_tasks). An embedded codex's hook starts a
\* rollout read, tagged the same way; one with its app-server starts none. A hook naming another
\* session than the entry is in once folded (speaks_for) starts no read.
Reads(h, p) ==
  IF h.s # p THEN {}
  ELSE IF Claude
  THEN IF h.ev \in {"UserPromptSubmit", "PostToolUse", "Stop"}
       THEN {[k |-> "read", s |-> h.s, tag |-> p]} ELSE {}
  ELSE IF Remote THEN {}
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
           \* A hook from a session the entry has left carries none of its data
           \* (without_session_data): only its turn folds.
           own == h.s = p1
           r1 == IF h.ev = "Stop" /\ own THEN h.s ELSE IF new THEN 0 ELSE reply
           \* codex's update_plan rides its PostToolUse (signal.plan).
           t1 == IF ~Claude /\ h.ev = "PostToolUse" /\ own THEN h.s ELSE IF new THEN 0 ELSE tasks
           c1 == IF new THEN 0 ELSE ctx
           rd == Reads(h, p1)
       IN /\ Cardinality(side \cup rd) <= MaxSide
          /\ side' = side \cup rd
          /\ Save(s1, p1, r1, t1, c1)
          /\ pipe' = SubSeq(pipe, 1, i - 1) \o SubSeq(pipe, i + 1, Len(pipe))
          /\ begun' = IF h.ev = "SessionStart" THEN h.s ELSE begun
  /\ UNCHANGED <<alive, sess, began, turn, owed, up, live, row, resumes, cutSess, lastSess, resumedSess,
                 verdict, turns, restarts>>

\* read_claude_tasks (:1346): the task list, only while the entry is in the session it read for.
\* read_rollout: codex's context, only while the entry is in the session it read for.
\* report_status: claude's statusLine names its session and context. stale_report drops one
\* naming another session than the hooks set; with no session yet, it sets it.
\* codex's app-server, codex_remote.rs notified (:493): tokenUsage lands only for the thread the
\* remote follows (`ours`, :581), here the entry's session. thread/started for a thread in place
\* of the one it follows (replaced_by, :129) is thread_started (pty_agents.rs:1166): apply with a
\* bare SessionStart, so fold's new-session clear and no read.
Land ==
  /\ up /\ live
  /\ \E x \in side:
       /\ side' = side \ {x}
       /\ CASE x.k = "read" ->
                 IF psid = x.tag THEN Save(st, psid, reply, x.s, ctx)
                 ELSE UNCHANGED <<st, psid, reply, tasks, ctx, nudge, saved, queue>>
            [] x.k = "rollout" /\ psid = x.tag -> Save(st, psid, reply, tasks, x.s)
            [] x.k = "status" /\ psid \in {0, x.s} -> Save(st, x.s, reply, tasks, x.s)
            [] x.k = "usage" /\ psid = x.s -> Save(st, psid, reply, tasks, x.s)
            [] x.k = "started" /\ psid # x.s ->
                 LET new == psid # 0
                 IN Save(IF st \in {"Starting", "Exited"} THEN "Idle" ELSE st, x.s,
                         IF new THEN 0 ELSE reply, IF new THEN 0 ELSE tasks, IF new THEN 0 ELSE ctx)
            \* A resume launch's thread, once the TUI loaded it (codex_remote.rs subscribe_loaded,
            \* loaded_resume): thread_started with the session it holds, so no clear.
            [] x.k = "loaded" /\ psid = x.s ->
                 Save(IF st \in {"Starting", "Exited"} THEN "Idle" ELSE st, psid, reply, tasks, ctx)
            \* A codex launch or an embedded one's resume, once its composer shows past any prompt
            \* over it (pty_agents.rs watch_codex_tui → tui_up): Starting goes Idle, nothing else.
            [] x.k = "shown" ->
                 Save(IF st = "Starting" THEN "Idle" ELSE st, psid, reply, tasks, ctx)
            [] OTHER -> UNCHANGED <<st, psid, reply, tasks, ctx, nudge, saved, queue>>
       \* The session the server learned: a new thread, a loaded one, or claude's statusLine
       \* naming the first session before its SessionStart folded.
       /\ begun' = IF (x.k = "started" /\ psid # x.s) \/ (x.k = "loaded" /\ psid = x.s)
                      \/ (x.k = "status" /\ psid = 0)
                   THEN x.s ELSE begun
  /\ UNCHANGED <<alive, sess, began, turn, owed, up, live, pipe, row, resumes, cutSess, lastSess, resumedSess,
                 verdict, turns, restarts>>

(* ---------------- the agent ---------------- *)

Unchanged_server == UNCHANGED <<up, live, st, psid, reply, tasks, ctx, nudge, saved, queue, row,
                                resumes, cutSess, begun, lastSess, resumedSess, verdict, restarts>>

\* claude starts its session at launch. codex (0.174) fires SessionStart only with a session's
\* first prompt (spawn.rs:1698), at launch, on a resume and after /new.
Boot ==
  /\ Claude /\ AgentReady /\ alive /\ ~began
  /\ Emit(<<H("SessionStart", sess)>>)
  /\ began' = TRUE
  /\ UNCHANGED <<alive, sess, turn, owed, side, turns>> /\ Unchanged_server

PromptHooks ==
  IF ~Claude /\ (~began \/ owed)
  THEN <<H("SessionStart", sess), H("UserPromptSubmit", sess)>>
  ELSE <<H("UserPromptSubmit", sess)>>

\* A prompt: the person's, or the restart nudge (send_first_prompt) once the agent reads Idle,
\* or for codex after a quiet spell while still Starting (spawn.rs:1698).
Prompt ==
  /\ AgentReady /\ alive /\ (began \/ ~Claude) /\ turn = "idle" /\ turns < MaxTurns
  /\ (nudge => st = "Idle" \/ (~Claude /\ st = "Starting"))
  /\ Emit(PromptHooks)
  /\ turn' = "running" /\ turns' = turns + 1 /\ began' = TRUE /\ owed' = FALSE
  /\ UNCHANGED <<alive, sess, side>> /\ Unchanged_server

\* A tool call that changes the task list: claude's TodoWrite, codex's update_plan.
ListTool ==
  /\ AgentReady /\ alive /\ turn = "running"
  /\ Emit(<<H("PostToolUse", sess)>>)
  /\ UNCHANGED <<alive, sess, began, turn, owed, side, turns>> /\ Unchanged_server

TurnEnds ==
  /\ AgentReady /\ alive /\ turn = "running"
  /\ Emit(<<H("Stop", sess)>>)
  /\ turn' = "idle"
  /\ UNCHANGED <<alive, sess, began, owed, side, turns>> /\ Unchanged_server

\* /clear (claude): SessionEnd, then SessionStart with the next session's id. /new or /clear
\* (codex 0.174, seen on a hooked TUI): no hook at all; the next prompt brings the new session's
\* SessionStart, and its rollout file appears only then. Its app-server sends thread/started for
\* the new thread at once, on the remote's own connection, which the TUI doesn't wait on.
NewSession ==
  /\ AgentReady /\ alive /\ began /\ turn = "idle" /\ sess < MaxSess
  /\ IF Claude
     THEN Emit(<<H("SessionEnd", sess), H("SessionStart", sess + 1)>>) /\ UNCHANGED <<owed, side>>
     ELSE /\ UNCHANGED pipe
          /\ owed' = TRUE
          /\ IF Remote
             THEN Cardinality(side) < MaxSide /\ side' = side \cup {[k |-> "started", s |-> sess + 1, tag |-> 0]}
             ELSE UNCHANGED side
  /\ sess' = sess + 1
  /\ UNCHANGED <<alive, began, turn, turns>> /\ Unchanged_server

\* claude runs its statusLine on its own schedule; the face reports it on its own connection.
StatusLine ==
  /\ Claude /\ alive /\ began /\ up /\ Cardinality(side) < MaxSide
  /\ side' = side \cup {[k |-> "status", s |-> sess, tag |-> 0]}
  /\ UNCHANGED <<alive, sess, began, turn, owed, pipe, turns>> /\ Unchanged_server

\* codex's app-server reports the context of the thread a turn runs in (thread/tokenUsage/updated).
Usage ==
  /\ Remote /\ alive /\ up /\ turn = "running" /\ Cardinality(side) < MaxSide
  /\ side' = side \cup {[k |-> "usage", s |-> sess, tag |-> 0]}
  /\ UNCHANGED <<alive, sess, began, turn, owed, pipe, turns>> /\ Unchanged_server

(* ---------------- stop, crash, restart and resume ---------------- *)

\* shutdown, runtime/mod.rs:774: server_stopping saves every entry and flushes the writer (:361),
\* then the PTYs are killed; their exits keep the rows (release, :555). A crash loses the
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
                                   q.reply,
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
  /\ UNCHANGED <<sess, began, turn, owed, st, psid, reply, tasks, ctx, nudge, saved, turns, begun>>

\* resume_after_restart → resume_pty → restart_skip (resume.rs:74): a row that was mid-turn,
\* with a conversation, under MAX_PTY_RESUMES, resumes its turn; an idle one comes back. relaunch (:269) bumps resumes
\* (record_pty_resume), launches `--resume <row's session>`, and terminals.rs:705-792 seeds the
\* entry from the row with the nudge owed. A codex with its app-server follows the thread it
\* resumes (CodexRemote::resume), and learns when the TUI has loaded it; an embedded one's
\* server watches its screen for the composer (terminals.rs → watch_codex_tui).
Resumed == IF Remote THEN "loaded" ELSE "shown"
Up ==
  /\ ~up
  /\ up' = TRUE
  /\ IF row.working /\ row.psid # 0 /\ resumes < MaxResumes
     THEN /\ live' = TRUE /\ alive' = TRUE /\ sess' = row.psid /\ began' = FALSE /\ owed' = FALSE
          /\ turn' = "idle" /\ st' = "Starting"
          /\ psid' = row.psid /\ reply' = row.reply /\ tasks' = row.tasks /\ ctx' = row.ctx
          /\ nudge' = TRUE /\ saved' = row /\ resumes' = resumes + 1
          /\ verdict' = "resumed" /\ resumedSess' = row.psid /\ begun' = 0
          /\ side' = IF ~Claude THEN {[k |-> Resumed, s |-> row.psid, tag |-> 0]} ELSE {}
     \* An idle row: a stop or crash closes no tab, so it comes back as a person's Restart brings
     \* it (ResumeCause::Reopen): its own conversation, or a fresh one if it never had one, with no
     \* nudge and no resume counted.
     ELSE IF ~row.working
     THEN /\ live' = TRUE /\ alive' = TRUE /\ sess' = IF row.psid # 0 THEN row.psid ELSE sess
          /\ began' = FALSE /\ owed' = FALSE /\ turn' = "idle" /\ st' = "Starting"
          /\ psid' = row.psid /\ reply' = row.reply /\ tasks' = row.tasks /\ ctx' = row.ctx
          /\ nudge' = FALSE /\ saved' = row /\ UNCHANGED resumes
          /\ verdict' = "reopened" /\ resumedSess' = row.psid /\ begun' = 0
          /\ side' = IF ~Claude /\ row.psid # 0
                     THEN {[k |-> Resumed, s |-> row.psid, tag |-> 0]} ELSE Launched(sess')
     ELSE /\ verdict' = "skipped"
          /\ UNCHANGED <<live, alive, sess, began, turn, owed, st, psid, reply, tasks, ctx, nudge, saved,
                         resumes, resumedSess, begun, side>>
  /\ UNCHANGED <<pipe, queue, row, cutSess, lastSess, turns, restarts>>

Next ==
  \/ Deliver \/ Land \/ Write
  \/ Boot \/ Prompt \/ ListTool \/ TurnEnds \/ NewSession \/ StatusLine \/ Usage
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
  verdict \in {"resumed", "reopened"} => resumedSess = lastSess

\* A resumed agent at rest whose TUI is up (claude sent SessionStart; codex's signals landed)
\* doesn't read Starting, so its tab and its spawner's waits see it ready.
ResumeSettles ==
  Quiescent /\ live /\ verdict \in {"resumed", "reopened"} /\ resumedSess # 0 /\ turn = "idle"
    /\ (Claude => began) => st # "Starting"

\* A launch at rest whose TUI is up (claude sent SessionStart; codex drew its composer) doesn't
\* read Starting: codex fires no hook until its first prompt.
LaunchSettles ==
  Quiescent /\ live /\ turn = "idle" /\ (Claude => began) => st # "Starting"

\* Not a rule: it must FAIL, which shows a restart resume is reachable, so the two rules above
\* do not pass for want of one.
NeverResumed == verdict # "resumed"
\* Not a rule either: it must FAIL, which shows an idle agent comes back after a restart.
NeverReopened == verdict # "reopened"
================================================================================
