---------------------------- MODULE LeadHandoff ----------------------------
(* One project's Lead seat: which Lead session row sits, when a message hands
   the seat to a new row on another engine, and who holds the agents and
   worktrees a Lead started. Rows are the project's Lead rows in its main
   workstream, numbered in insert order. Paths are crates/hyprlayer-core/src/
   unless they name another crate; SKILL.md maps every action to its code. *)
EXTENDS Naturals, FiniteSets

CONSTANTS
  Design,       \* "current" is the code; the others each break one step of it
  MaxRows, MaxKids, MaxChanges, MaxCrashes,
  Archives,     \* a person or an agent archives a Lead row
  Crashes,      \* the server dies at any await, then restart wakes run
  LaunchFails,  \* a harness fails to start while the server stays up
  Resumes       \* a person resumes a Lead row and sends into it, or restarts the Lead that sits

Harnesses == {"claude", "codex"}
Designs == {"current", "seat_any", "archive_live", "no_adopt", "no_retire", "keep_from", "no_move",
            "split_start", "from_unlaunched", "drop_stopped"}
Rows == 1..MaxRows
Kids == 1..MaxKids
Phases == {"idle", "prepared", "stopped", "launching", "failed", "personSend", "redirect", "retired"}

VARIABLES
  rows,       \* Lead rows inserted so far: 1..rows
  harness,    \* sessions.harness
  archived,   \* sessions.archived_at IS NOT NULL
  pstopped,   \* sessions.person_stopped_at IS NOT NULL
  live,       \* a running harness (SessionService::is_live)
  convo,      \* sessions.provider_session_id IS NOT NULL: it has launched once
  recs,       \* unreverted lead_handoffs rows, as <<from_session, to_session>>
  holder,     \* the Lead a child agent and its worktree belong to (parent_session_id,
              \* pty_agents.spawned_by, lead_worktree_owners); 0 before it is spawned
  setting,    \* settings.harness(project): the Lead engine setting
  changes, crashes,
  wake,       \* pending_wakes left by the last crash
  pc,         \* where the project's one deliver_lead (or a person's send) is
  prev, new,  \* deliver_lead's previous and the row it started
  kill,       \* the row a person resumed to send into
  held,       \* the rows with a child's report held for them (held_messages by hyprlayer)
  lastEngine, \* ghost: the engine of the Lead that last took a message
  unasked,    \* ghost: a handoff began while the setting matched lastEngine
  lost        \* ghost: a child's report to a Lead was thrown away

vars == <<rows, harness, archived, pstopped, live, convo, recs, holder, setting,
          changes, crashes, wake, pc, prev, new, kill, held, lastEngine, unasked, lost>>

Max(S) == CHOOSE x \in S : \A y \in S : y <= x
Existing == 1..rows

(* lead_successor, lead_handoffs.rs:118: the latest unreverted handoff from r, to the chain's end.
   The to_session of a later handoff is always a newer row, so the latest seq is the highest. *)
Hop(r) == LET tos == {t \in Rows : <<r, t>> \in recs} IN IF tos = {} THEN 0 ELSE Max(tos)
RECURSIVE ChainEnd(_, _)
ChainEnd(r, fuel) == IF fuel = 0 \/ Hop(r) = 0 THEN r ELSE ChainEnd(Hop(r), fuel - 1)
Successor(r) == IF Hop(r) = 0 THEN 0 ELSE ChainEnd(r, MaxRows)

(* lead_replacement, lead_handoffs.rs:71: only a person-stopped Lead has been replaced. *)
Replacement(r) == IF pstopped[r] THEN Successor(r) ELSE 0

(* newest_lead, leads.rs:739 (through sitting_lead, :656): the Lead row with the latest
   started_at that is neither archived nor in replaced_leads (lead_handoffs.rs:79, the rows
   lead_replacement names a successor for). started_at is now_ms() at insert
   (store/sessions.rs:385), so the latest is the highest row. seat_any drops the replaced
   filter, as the code before it did. *)
NewestLead ==
  LET open == {r \in Existing : ~archived[r] /\ (Design = "seat_any" \/ Replacement(r) = 0)} IN
  IF open = {} THEN 0 ELSE Max(open)

(* lead_holds, lead_handoffs.rs:105 *)
Holds(r) == \E k \in Kids : holder[k] = r

(* archived_lead, leads.rs:663: the newest archived, unreplaced Lead that holds something.
   no_adopt takes over from nobody, as the code before it did. *)
Adoptee ==
  LET holding == {r \in Existing : archived[r] /\ Replacement(r) = 0 /\ Holds(r)} IN
  IF Design = "no_adopt" \/ holding = {} THEN 0 ELSE Max(holding)

Stop(f, r) == IF r = 0 THEN f ELSE [f EXCEPT ![r] = FALSE]

(* send_session_message stops a replaced row after delivery whatever its result, unless the
   delivery seated it again (:315); no_retire stops it only after a delivery that worked, as
   the code before it did. *)
StopOnFailure(f, k) == IF Design = "no_retire" THEN f ELSE Stop(f, k)

(* A row that runs has been given what was held for it: held::resend at a relaunch
   (sessions/held.rs), deliver_held_notices after a takeover (leads.rs:430). *)
Given(r) == held \ {r}

(* Whatever a Lead holds moves to another row with it, in one write (move_holdings,
   lead_handoffs.rs:195, which moves hyprlayer's held_messages too). *)
MoveAll(f, t) ==
  /\ holder' = IF Design = "no_move" THEN holder
               ELSE [k \in Kids |-> IF holder[k] = f THEN t ELSE holder[k]]
  /\ held' = IF f \in held THEN (held \ {f}) \cup {t} ELSE held

(* A Lead row that never ran: no conversation and no harness. *)
NeverRan(r) == ~convo[r] /\ ~live[r]

Init ==
  /\ rows = 0
  /\ harness = [r \in Rows |-> "claude"]
  /\ archived = [r \in Rows |-> FALSE]
  /\ pstopped = [r \in Rows |-> FALSE]
  /\ live = [r \in Rows |-> FALSE]
  /\ convo = [r \in Rows |-> FALSE]
  /\ recs = {}
  /\ holder = [k \in Kids |-> 0]
  /\ setting \in Harnesses
  /\ changes = 0 /\ crashes = 0 /\ wake = {}
  /\ pc = "idle" /\ prev = 0 /\ new = 0 /\ kill = 0
  /\ held = {}
  /\ lastEngine = "none" /\ unasked = FALSE /\ lost = FALSE

(* deliver_lead, leads.rs:338, entered under the project's Lead lock (lock_lead, :504)
   with previous = p, from a person's send into row k (0 for message_lead). *)
Deliver(p, k) ==
  IF p # 0 /\ harness[p] # setting /\ NeverRan(p) /\ Design # "from_unlaunched"
  THEN
    (* :358 a Lead that never ran is no handoff source: retire (:562) archives it and takes
       back the handoff that seated it (retire_unlaunched_lead, lead_handoffs.rs:49, one
       transaction), then the seat is read again (:366). from_unlaunched skips this, as the
       code before it did. *)
    LET back == {f \in Existing : <<f, p>> \in recs} IN
    /\ archived' = [archived EXCEPT ![p] = TRUE]
    /\ recs' = {rec \in recs : rec[2] # p}
    /\ pstopped' = [r \in Rows |-> IF r \in back THEN FALSE ELSE pstopped[r]]
    /\ IF back = {} THEN UNCHANGED <<holder, held>>
       ELSE MoveAll(p, CHOOSE f \in back : TRUE)
    /\ pc' = "retired" /\ kill' = k
    /\ UNCHANGED <<rows, harness, live, convo, prev, new, lastEngine, unasked, lost>>
  ELSE IF p # 0 /\ harness[p] = setting
  THEN
    (* :368 the previous Lead is on the configured engine: it is relaunched if it has
       exited (resume: true clears person_stopped, sessions/service.rs:2371) and sent the
       message; then send_session_message stops the row it was sent into unless that row
       is the one that sits (:315). *)
    \/ /\ live' = Stop([live EXCEPT ![p] = TRUE], IF k = p THEN 0 ELSE k)
       /\ pstopped' = [pstopped EXCEPT ![p] = IF live[p] THEN @ ELSE FALSE]
       /\ convo' = [convo EXCEPT ![p] = TRUE]
       /\ held' = Given(p)
       /\ lastEngine' = harness[p]
       /\ pc' = "idle" /\ prev' = 0 /\ kill' = 0
       /\ UNCHANGED <<rows, harness, archived, recs, holder, new, unasked, lost>>
    (* the relaunch fails; send_session_message still stops row k (:315). *)
    \/ /\ LaunchFails /\ ~live[p]
       /\ live' = StopOnFailure(live, IF k = p THEN 0 ELSE k)
       /\ pc' = "idle" /\ prev' = 0 /\ kill' = 0
       /\ UNCHANGED <<rows, harness, archived, pstopped, convo, recs, holder, held,
                      new, lastEngine, unasked, lost>>
  ELSE
    (* :389 prepare_start_with inserts a new Lead row on the configured engine. It takes
       over from the previous Lead, or with none sitting from the archived Lead that still
       holds something (:383). insert_started_session (store/sessions.rs:453) writes the
       row, marks it lead, marks the old Lead person-stopped and moves what it holds, in
       one transaction (take_over, lead_handoffs.rs:151). split_start writes the row first
       and the handoff after two awaits, as the code before it did. *)
    LET from == IF p # 0 THEN p ELSE Adoptee
        n == rows + 1 IN
    /\ rows < MaxRows
    /\ rows' = rows + 1
    /\ harness' = [harness EXCEPT ![n] = setting]
    /\ new' = n /\ prev' = from /\ kill' = k
    /\ unasked' = (unasked \/ (p # 0 /\ setting = lastEngine))
    /\ IF from # 0 /\ Design # "split_start"
       THEN /\ pstopped' = [pstopped EXCEPT ![from] = TRUE]
            /\ MoveAll(from, n)
            /\ recs' = recs \cup {<<from, n>>}
            /\ pc' = "launching"
       ELSE /\ pc' = IF from = 0 THEN "launching" ELSE "prepared"
            /\ UNCHANGED <<pstopped, recs, holder, held>>
    /\ UNCHANGED <<archived, live, convo, lastEngine, lost>>

(* message_lead, leads.rs:203: previous is the sitting Lead (:226). *)
MessageLead ==
  /\ pc = "idle"
  /\ Deliver(NewestLead, 0)
  /\ UNCHANGED <<setting, changes, crashes, wake>>

(* After a retire, deliver_lead goes on with the Lead that sits now (:366). *)
Redeliver ==
  /\ pc = "retired"
  /\ Deliver(NewestLead, kill)
  /\ UNCHANGED <<setting, changes, crashes, wake>>

(* A client resumes a Lead row to send into it (ResumeSession, hyprlayer-server
   streams.rs:961, resume: true clears person_stopped, sessions/service.rs:2371). *)
PersonResumes(r) ==
  /\ Resumes /\ pc = "idle" /\ r \in Existing
  /\ live' = [live EXCEPT ![r] = TRUE]
  /\ pstopped' = [pstopped EXCEPT ![r] = IF live[r] THEN @ ELSE FALSE]
  /\ convo' = [convo EXCEPT ![r] = TRUE]
  /\ held' = Given(r)
  /\ pc' = "personSend" /\ kill' = r
  /\ UNCHANGED <<rows, harness, archived, recs, holder, setting, changes, crashes,
                 wake, prev, new, lastEngine, unasked, lost>>

(* A person's Restart of the Lead that sits: restart_lead (leads.rs:471) under the Lead lock
   (:472) and the row's op lock. An exited row resumes on its own engine, whatever the
   setting says (resume_exited_lead, :438): the launch clears person_stopped and resends its
   held reports (sessions/service.rs launch_driver). A running one relaunches in place, a
   stutter step. Under Resumes, the other person-resume gesture. *)
RestartLead ==
  /\ Resumes /\ pc = "idle"
  /\ LET r == NewestLead IN
     /\ r # 0 /\ ~live[r]
     /\ live' = [live EXCEPT ![r] = TRUE]
     /\ pstopped' = [pstopped EXCEPT ![r] = FALSE]
     /\ convo' = [convo EXCEPT ![r] = TRUE]
     /\ held' = Given(r)
  /\ UNCHANGED <<rows, harness, archived, recs, holder, setting, changes, crashes,
                 wake, pc, prev, new, kill, lastEngine, unasked, lost>>

(* send_session_message, leads.rs:243, under the Lead lock (:255). *)
PersonSends ==
  /\ pc = "personSend"
  /\ LET r == kill
         sitting == NewestLead                                        \* :258
         replaced == sitting # 0 /\ sitting # r
         switching == sitting = r /\ harness[r] # setting
     IN CASE replaced ->
          (* :286 a replaced row is marked person-stopped before delivery
             (no_retire leaves it unmarked, as before). *)
          /\ pstopped' = IF Design = "no_retire" THEN pstopped
                         ELSE [pstopped EXCEPT ![r] = TRUE]
          /\ pc' = "redirect" /\ prev' = sitting
          /\ UNCHANGED <<rows, harness, archived, live, convo, recs, holder, held, new,
                         kill, lastEngine, unasked, lost>>
        [] switching -> Deliver(sitting, 0)                            \* :290
        (* :325 a plain send, which unarchives the row (sessions/service.rs:434). *)
        [] OTHER ->
          /\ archived' = [archived EXCEPT ![r] = FALSE]
          /\ lastEngine' = harness[r]
          /\ pc' = "idle" /\ kill' = 0
          /\ UNCHANGED <<rows, harness, pstopped, live, convo, recs, holder, held,
                         prev, new, unasked, lost>>
  /\ UNCHANGED <<setting, changes, crashes, wake>>

(* :290 the replaced row's message goes to the Lead that sits. *)
Redirect ==
  /\ pc = "redirect"
  /\ Deliver(prev, kill)
  /\ UNCHANGED <<setting, changes, crashes, wake>>

(* split_start only: the old hand_over_lead marked the previous Lead person-stopped. *)
MarkPrevStopped ==
  /\ pc = "prepared"
  /\ pstopped' = [pstopped EXCEPT ![prev] = TRUE]
  /\ pc' = "stopped"
  /\ UNCHANGED <<rows, harness, archived, live, convo, recs, holder, held, setting,
                 changes, crashes, wake, prev, new, kill, lastEngine, unasked, lost>>

(* split_start only: then Db::hand_over_lead moved the holdings and wrote the record. *)
MoveHoldings ==
  /\ pc = "stopped"
  /\ MoveAll(prev, new)
  /\ recs' = recs \cup {<<prev, new>>}
  /\ pc' = "launching"
  /\ UNCHANGED <<rows, harness, archived, pstopped, live, convo, setting, changes,
                 crashes, wake, prev, new, kill, lastEngine, unasked, lost>>

(* :419 launch_and_converse succeeds; :426 the previous Lead is stopped (keep_from leaves
   it running) and the new one is given what was held for it (:430); send_session_message
   stops the row the person sent into (:315). *)
Launched ==
  /\ pc = "launching"
  /\ live' = Stop(Stop([live EXCEPT ![new] = TRUE],
                       IF Design = "keep_from" THEN 0 ELSE prev), kill)
  /\ convo' = [convo EXCEPT ![new] = TRUE]
  /\ held' = Given(new)
  /\ lastEngine' = harness[new]
  /\ pc' = "idle" /\ prev' = 0 /\ new' = 0 /\ kill' = 0
  /\ UNCHANGED <<rows, harness, archived, pstopped, recs, holder, setting, changes,
                 crashes, wake, unasked, lost>>

(* :419 the launch fails with the server up. Without a handoff nothing is undone (:432),
   and send_session_message stops row k (:315). With one, retire (:423 -> :562) archives
   the new row and takes the handoff back in one transaction. split_start archives first
   and takes back in a second write, as the code before it did. *)
LaunchFailed ==
  /\ LaunchFails /\ pc = "launching"
  /\ archived' = IF prev = 0 THEN archived ELSE [archived EXCEPT ![new] = TRUE]
  /\ IF prev = 0
     THEN /\ live' = StopOnFailure(live, kill)
          /\ pc' = "idle" /\ new' = 0 /\ kill' = 0 /\ prev' = 0
          /\ UNCHANGED <<recs, holder, held, pstopped>>
     ELSE IF Design = "split_start"
     THEN /\ pc' = "failed"
          /\ UNCHANGED <<live, new, kill, prev, recs, holder, held, pstopped>>
     ELSE /\ recs' = recs \ {<<prev, new>>}
          /\ MoveAll(new, prev)
          /\ pstopped' = [pstopped EXCEPT ![prev] = FALSE]
          /\ live' = StopOnFailure(live, kill)
          /\ pc' = "idle" /\ prev' = 0 /\ new' = 0 /\ kill' = 0
  /\ UNCHANGED <<rows, harness, convo, setting, changes, crashes, wake, lastEngine,
                 unasked, lost>>

(* split_start only: the old take_back_lead's revert and person_stopped clear. *)
TakeBack ==
  /\ pc = "failed"
  /\ recs' = recs \ {<<prev, new>>}
  /\ MoveAll(new, prev)
  /\ pstopped' = [pstopped EXCEPT ![prev] = FALSE]
  /\ live' = StopOnFailure(live, kill)
  /\ pc' = "idle" /\ prev' = 0 /\ new' = 0 /\ kill' = 0
  /\ UNCHANGED <<rows, harness, archived, convo, setting, changes, crashes, wake,
                 lastEngine, unasked, lost>>

(* The server dies at any await. Every harness dies with it, the Lead lock and the
   in-flight deliver_lead are gone. settle_stale_sessions (store/sessions.rs:828) queues
   a wake for each row that was mid-turn, and sweep_after_restart (sessions/held.rs) then
   resumes each that an agent's message or a report waits for: any row may be either. *)
Crash ==
  /\ Crashes /\ crashes < MaxCrashes
  /\ crashes' = crashes + 1
  /\ wake' = Existing
  /\ live' = [r \in Rows |-> FALSE]
  /\ pc' = "idle" /\ prev' = 0 /\ new' = 0 /\ kill' = 0
  /\ UNCHANGED <<rows, harness, archived, pstopped, convo, recs, holder, held, setting,
                 changes, lastEngine, unasked, lost>>

(* The restart waker (sessions/wake.rs): check (:159) skips an archived row or one with
   no conversation, wake_one (:197) one a person stopped. No Lead lock, no newest_lead.
   The sweep's revive_session (agent_control/spawn.rs) skips the same rows. *)
RestartWake(r) ==
  /\ r \in wake
  /\ wake' = wake \ {r}
  /\ LET up == ~archived[r] /\ convo[r] /\ ~pstopped[r] IN
     /\ live' = IF up THEN [live EXCEPT ![r] = TRUE] ELSE live
     /\ held' = IF up THEN Given(r) ELSE held
  /\ UNCHANGED <<rows, harness, archived, pstopped, convo, recs, holder, setting,
                 changes, crashes, pc, prev, new, kill, lastEngine, unasked, lost>>

(* set_lead_harness, leads.rs:137, or the global harness it falls back to. No Lead lock. *)
ChangeSetting(h) ==
  /\ h # setting /\ changes < MaxChanges
  /\ setting' = h /\ changes' = changes + 1
  /\ UNCHANGED <<rows, harness, archived, pstopped, live, convo, recs, holder, held,
                 crashes, wake, pc, prev, new, kill, lastEngine, unasked, lost>>

(* A Lead's harness exits, or an agent stops it (kill_session, hyprlayer-server dispatch.rs:1863). *)
LeadExits(r) ==
  /\ live[r]
  /\ live' = [live EXCEPT ![r] = FALSE]
  /\ UNCHANGED <<rows, harness, archived, pstopped, convo, recs, holder, held, setting,
                 changes, crashes, wake, pc, prev, new, kill, lastEngine, unasked, lost>>

(* A person stops a Lead: stop_by_person (sessions/service.rs:718) sets person_stopped. *)
PersonStops(r) ==
  /\ live[r]
  /\ live' = [live EXCEPT ![r] = FALSE]
  /\ pstopped' = [pstopped EXCEPT ![r] = TRUE]
  /\ UNCHANGED <<rows, harness, archived, convo, recs, holder, held, setting, changes,
                 crashes, wake, pc, prev, new, kill, lastEngine, unasked, lost>>

(* set_archived (sessions/service.rs:876), for a person (dispatch) or an agent (MCP
   archive_agent). No Lead lock. A starting row is working (store/sessions.rs:391) and a
   running Lead is refused (:884); archive_live drops that refusal, as the code before it did. *)
Archive(r) ==
  /\ Archives /\ r \in Existing /\ ~archived[r]
  /\ (Design = "archive_live" \/ ~live[r])
  /\ ~(pc \in {"prepared", "stopped", "launching"} /\ r = new)
  /\ archived' = [archived EXCEPT ![r] = TRUE]
  /\ UNCHANGED <<rows, harness, pstopped, live, convo, recs, holder, held, setting, changes,
                 crashes, wake, pc, prev, new, kill, lastEngine, unasked, lost>>

(* A live Lead starts an agent or a worktree: hold_lead_seat (leads.rs:513) takes the Lead
   lock and refuses only a Lead with a lead_replacement (:527). *)
LeadSpawns(r, k) ==
  /\ pc = "idle" /\ live[r] /\ holder[k] = 0
  /\ Replacement(r) = 0
  /\ holder' = [holder EXCEPT ![k] = r]
  /\ UNCHANGED <<rows, harness, archived, pstopped, live, convo, recs, held, setting, changes,
                 crashes, wake, pc, prev, new, kill, lastEngine, unasked, lost>>

(* lead_heir, leads.rs:605: who hears in place of Lead row h. The lead_replacement if there
   is one; else nobody for the Lead that sits or one that runs; else the Lead that sits
   (lead_seat, :620, through sitting_lead), which is nobody when none sits. *)
Heir(h) ==
  IF Replacement(h) # 0 THEN Replacement(h)
  ELSE IF h = NewestLead \/ live[h] THEN 0
  ELSE NewestLead

(* A notice forwarded to an heir runs its own Waiter, which asks lead_heir again
   (forward_to, agent_control/wake.rs:1027 -> notify_spawner_guarded): the end of a handoff
   chain has no replacement, and the Lead that sits has no heir, so two hops reach the row
   that hears. *)
Hearer(h) ==
  LET a == Heir(h) IN
  IF a = 0 THEN h ELSE IF Heir(a) = 0 THEN a ELSE Heir(a)

(* A child reports to its spawner (Waiter::run, agent_control/wake.rs:952): after the Lead
   lock (:976), to its Hearer (successor, :985 -> lead_heir), which revive_with (:1396 ->
   revive_session, agent_control/spawn.rs:541) relaunches when it has exited, unless it is
   archived, has no conversation, or a person stopped it. Then keep_notice (:902) holds the
   report for the Lead's next relaunch, or for whoever takes over from it; drop_stopped throws it away when a person stopped the Lead, as the code
   before it did. The heir the notice resolved when it was raised (hearer,
   agent_control/notices.rs:914) is left out: the Waiter resolves it again under the Lead
   lock, and while holdings follow the seat both name the row that holds the child. *)
ChildReports(k) ==
  /\ pc = "idle" /\ holder[k] # 0
  /\ LET t == Hearer(holder[k]) IN
     /\ ~live[t]
     /\ IF ~archived[t] /\ convo[t] /\ ~pstopped[t]
        THEN /\ live' = [live EXCEPT ![t] = TRUE]
             /\ held' = Given(t)
             /\ UNCHANGED lost
        ELSE IF Design = "drop_stopped" /\ pstopped[t]
        THEN /\ lost' = TRUE
             /\ UNCHANGED <<live, held>>
        ELSE /\ t \notin held
             /\ held' = held \cup {t}
             /\ UNCHANGED <<live, lost>>
  /\ UNCHANGED <<rows, harness, archived, pstopped, convo, recs, holder, setting,
                 changes, crashes, wake, pc, prev, new, kill, lastEngine, unasked>>

Next ==
  \/ MessageLead \/ Redeliver \/ PersonSends \/ Redirect \/ MarkPrevStopped \/ MoveHoldings
  \/ Launched \/ LaunchFailed \/ TakeBack \/ Crash \/ RestartLead
  \/ \E r \in Rows : PersonResumes(r) \/ RestartWake(r) \/ LeadExits(r)
                     \/ PersonStops(r) \/ Archive(r)
  \/ \E h \in Harnesses : ChangeSetting(h)
  \/ \E r \in Rows, k \in Kids : LeadSpawns(r, k)
  \/ \E k \in Kids : ChildReports(k)

Spec == Init /\ [][Next]_vars

----------------------------------------------------------------------------
TypeOK ==
  /\ Design \in Designs
  /\ Archives \in BOOLEAN
  /\ rows \in 0..MaxRows
  /\ harness \in [Rows -> Harnesses]
  /\ archived \in [Rows -> BOOLEAN] /\ pstopped \in [Rows -> BOOLEAN]
  /\ live \in [Rows -> BOOLEAN] /\ convo \in [Rows -> BOOLEAN]
  /\ recs \subseteq Rows \X Rows
  /\ holder \in [Kids -> 0..MaxRows]
  /\ setting \in Harnesses
  /\ wake \subseteq Rows
  /\ pc \in Phases
  /\ {prev, new, kill} \subseteq 0..MaxRows
  /\ held \subseteq Rows
  /\ lastEngine \in Harnesses \cup {"none"}
  /\ unasked \in BOOLEAN /\ lost \in BOOLEAN

(* A project's Lead changes engine only when the Lead engine setting has changed: no
   handoff begins while the setting names the engine of the Lead that last took a message. *)
NoUnaskedHandoff == ~unasked

(* At most one Lead runs per project, once no handoff or send is in flight. *)
OneLiveLead == pc = "idle" => Cardinality({r \in Existing : live[r]}) <= 1

(* Every child and worktree a Lead started belongs to the row newest_lead returns,
   once no handoff or send is in flight. *)
HoldingsFollowSeat == pc = "idle" => \A k \in Kids : holder[k] \in {0, NewestLead}

(* Once a Lead sits and nothing is in flight, everything a Lead started belongs to it:
   the next Lead takes over what an archived one left. HoldingsFollowSeat also counts the
   time between archiving the Lead that sits and the next message. *)
SeatedLeadHolds ==
  (pc = "idle" /\ NewestLead # 0) => \A k \in Kids : holder[k] \in {0, NewestLead}

(* A child's report to a Lead is never thrown away: one the Lead could not take waits on a
   row nobody has taken over from, so the next Lead to sit with it, or this one relaunched,
   reads it. Once nothing is in flight, no running row still has a report waiting. *)
ReportsKept ==
  /\ ~lost
  /\ pc = "idle" => \A r \in held : Replacement(r) = 0 /\ ~live[r]

(* The user's incident, as a rule that should fail: a handoff begins from a codex row
   to claude while the setting and the Lead last talked to are both claude, because the
   newer claude Lead was stopped and archived. Only the archive configs check it. *)
IncidentUnreachable ==
  ~(/\ pc \in {"prepared", "launching"} /\ prev # 0
    /\ harness[prev] = "codex" /\ setting = "claude"
    /\ lastEngine = "claude"
    /\ \E r \in Existing : r > prev /\ harness[r] = "claude" /\ archived[r] /\ ~live[r])
=============================================================================
