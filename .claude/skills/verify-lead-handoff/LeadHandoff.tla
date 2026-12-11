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
  Resumes       \* a person resumes a Lead row and sends into it

Harnesses == {"claude", "codex"}
Designs == {"current", "seat_any", "archive_live", "no_adopt", "no_retire", "keep_from", "no_move"}
Rows == 1..MaxRows
Kids == 1..MaxKids
Phases == {"idle", "prepared", "stopped", "launching", "failed", "personSend", "redirect"}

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
  lastEngine, \* ghost: the engine of the Lead that last took a message
  unasked     \* ghost: a handoff began while the setting matched lastEngine

vars == <<rows, harness, archived, pstopped, live, convo, recs, holder, setting,
          changes, crashes, wake, pc, prev, new, kill, lastEngine, unasked>>

Max(S) == CHOOSE x \in S : \A y \in S : y <= x
Existing == 1..rows

(* lead_successor, lead_handoffs.rs:100: the latest unreverted handoff from r, to the chain's end.
   The to_session of a later handoff is always a newer row, so the latest seq is the highest. *)
Hop(r) == LET tos == {t \in Rows : <<r, t>> \in recs} IN IF tos = {} THEN 0 ELSE Max(tos)
RECURSIVE ChainEnd(_, _)
ChainEnd(r, fuel) == IF fuel = 0 \/ Hop(r) = 0 THEN r ELSE ChainEnd(Hop(r), fuel - 1)
Successor(r) == IF Hop(r) = 0 THEN 0 ELSE ChainEnd(r, MaxRows)

(* lead_replacement, lead_handoffs.rs:65: only a person-stopped Lead has been replaced. *)
Replacement(r) == IF pstopped[r] THEN Successor(r) ELSE 0

(* newest_lead, leads.rs:628 (through sitting_lead, :557): the Lead row with the latest
   started_at that is neither archived nor in replaced_leads (lead_handoffs.rs:73, the rows
   lead_replacement names a successor for). started_at is now_ms() at insert
   (store/sessions.rs:394), so the latest is the highest row. seat_any drops the replaced
   filter, as the code before it did. *)
NewestLead ==
  LET open == {r \in Existing : ~archived[r] /\ (Design = "seat_any" \/ Replacement(r) = 0)} IN
  IF open = {} THEN 0 ELSE Max(open)

(* lead_holds, lead_handoffs.rs:87 *)
Holds(r) == \E k \in Kids : holder[k] = r

(* archived_lead, leads.rs:564: the newest archived, unreplaced Lead that holds something.
   no_adopt takes over from nobody, as the code before it did. *)
Adoptee ==
  LET held == {r \in Existing : archived[r] /\ Replacement(r) = 0 /\ Holds(r)} IN
  IF Design = "no_adopt" \/ held = {} THEN 0 ELSE Max(held)

Stop(f, r) == IF r = 0 THEN f ELSE [f EXCEPT ![r] = FALSE]

(* send_session_message stops a replaced row after delivery whatever its result (:314);
   no_retire stops it only after a delivery that worked, as the code before it did. *)
StopOnFailure(f, k) == IF Design = "no_retire" THEN f ELSE Stop(f, k)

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
  /\ lastEngine = "none" /\ unasked = FALSE

(* deliver_lead, leads.rs:333, entered under the project's Lead lock (lock_lead, :459)
   with previous = p, from a person's send into row k (0 for message_lead). *)
Deliver(p, k) ==
  IF p # 0 /\ harness[p] = setting
  THEN
    (* :351 the previous Lead is on the configured engine: it is relaunched if it has
       exited (:356, resume: true clears person_stopped, sessions/service.rs:2205) and
       sent the message (:380); then send_session_message stops the row it was sent into (:314). *)
    \/ /\ live' = Stop([live EXCEPT ![p] = TRUE], k)
       /\ pstopped' = [pstopped EXCEPT ![p] = IF live[p] THEN @ ELSE FALSE]
       /\ convo' = [convo EXCEPT ![p] = TRUE]
       /\ lastEngine' = harness[p]
       /\ pc' = "idle" /\ prev' = 0 /\ kill' = 0
       /\ UNCHANGED <<rows, harness, archived, recs, holder, new, unasked>>
    (* :358 the relaunch fails; send_session_message still stops row k (:314). *)
    \/ /\ LaunchFails /\ ~live[p]
       /\ live' = StopOnFailure(live, k)
       /\ pc' = "idle" /\ prev' = 0 /\ kill' = 0
       /\ UNCHANGED <<rows, harness, archived, pstopped, convo, recs, holder,
                      new, lastEngine, unasked>>
  ELSE
    (* :391 prepare_start_with inserts a new Lead row on the configured engine
       (sessions/service.rs:1637, marked lead at :1657). It takes over from the previous
       Lead, or with none sitting from the archived Lead that still holds something (:385). *)
    LET from == IF p # 0 THEN p ELSE Adoptee IN
    /\ rows < MaxRows
    /\ rows' = rows + 1
    /\ harness' = [harness EXCEPT ![rows + 1] = setting]
    /\ new' = rows + 1 /\ prev' = from /\ kill' = k
    /\ pc' = IF from = 0 THEN "launching" ELSE "prepared"
    /\ unasked' = (unasked \/ (p # 0 /\ setting = lastEngine))
    /\ UNCHANGED <<archived, pstopped, live, convo, recs, holder, lastEngine>>

(* message_lead, leads.rs:202: previous is the sitting Lead (:225). *)
MessageLead ==
  /\ pc = "idle"
  /\ Deliver(NewestLead, 0)
  /\ UNCHANGED <<setting, changes, crashes, wake>>

(* A client resumes a Lead row to send into it (ResumeSession, hyprlayer-server
   streams.rs:1052, resume: true clears person_stopped, sessions/service.rs:2205). *)
PersonResumes(r) ==
  /\ Resumes /\ pc = "idle" /\ r \in Existing
  /\ live' = [live EXCEPT ![r] = TRUE]
  /\ pstopped' = [pstopped EXCEPT ![r] = IF live[r] THEN @ ELSE FALSE]
  /\ convo' = [convo EXCEPT ![r] = TRUE]
  /\ pc' = "personSend" /\ kill' = r
  /\ UNCHANGED <<rows, harness, archived, recs, holder, setting, changes, crashes,
                 wake, prev, new, lastEngine, unasked>>

(* send_session_message, leads.rs:242, under the Lead lock (:254). *)
PersonSends ==
  /\ pc = "personSend"
  /\ LET r == kill
         sitting == NewestLead                                        \* :256
         replaced == sitting # 0 /\ sitting # r
         switching == sitting = r /\ harness[r] # setting
     IN CASE replaced ->
          (* :282 a replaced row is marked person-stopped before delivery
             (no_retire leaves it unmarked, as before). *)
          /\ pstopped' = IF Design = "no_retire" THEN pstopped
                         ELSE [pstopped EXCEPT ![r] = TRUE]
          /\ pc' = "redirect" /\ prev' = sitting
          /\ UNCHANGED <<rows, harness, archived, live, convo, recs, holder, new, kill,
                         lastEngine, unasked>>
        [] switching -> Deliver(sitting, 0)                            \* :289
        (* :321 a plain send, which unarchives the row (sessions/service.rs:374). *)
        [] OTHER ->
          /\ archived' = [archived EXCEPT ![r] = FALSE]
          /\ lastEngine' = harness[r]
          /\ pc' = "idle" /\ kill' = 0
          /\ UNCHANGED <<rows, harness, pstopped, live, convo, recs, holder,
                         prev, new, unasked>>
  /\ UNCHANGED <<setting, changes, crashes, wake>>

(* :289 the replaced row's message goes to the Lead that sits. *)
Redirect ==
  /\ pc = "redirect"
  /\ Deliver(prev, kill)
  /\ UNCHANGED <<setting, changes, crashes, wake>>

(* hand_over_lead, leads.rs:517 (:520): the previous Lead is marked person-stopped. *)
MarkPrevStopped ==
  /\ pc = "prepared"
  /\ pstopped' = [pstopped EXCEPT ![prev] = TRUE]
  /\ pc' = "stopped"
  /\ UNCHANGED <<rows, harness, archived, live, convo, recs, holder, setting, changes,
                 crashes, wake, prev, new, kill, lastEngine, unasked>>

(* leads.rs:523 Db::hand_over_lead (lead_handoffs.rs:26), one transaction: the agents and
   worktrees move and the record is written. reassign_notices (:525) and relink (:526)
   follow with no state modeled here, so a crash after them is a crash at "launching".
   no_move breaks move_holdings (lead_handoffs.rs:127). *)
MoveHoldings ==
  /\ pc = "stopped"
  /\ holder' = IF Design = "no_move" THEN holder
               ELSE [k \in Kids |-> IF holder[k] = prev THEN new ELSE holder[k]]
  /\ recs' = recs \cup {<<prev, new>>}
  /\ pc' = "launching"
  /\ UNCHANGED <<rows, harness, archived, pstopped, live, convo, setting, changes,
                 crashes, wake, prev, new, kill, lastEngine, unasked>>

(* :421 launch_and_converse succeeds; :440 the previous Lead is stopped (keep_from leaves
   it running); send_session_message stops the row the person sent into (:314). *)
Launched ==
  /\ pc = "launching"
  /\ live' = Stop(Stop([live EXCEPT ![new] = TRUE],
                       IF Design = "keep_from" THEN 0 ELSE prev), kill)
  /\ convo' = [convo EXCEPT ![new] = TRUE]
  /\ lastEngine' = harness[new]
  /\ pc' = "idle" /\ prev' = 0 /\ new' = 0 /\ kill' = 0
  /\ UNCHANGED <<rows, harness, archived, pstopped, recs, holder, setting, changes,
                 crashes, wake, unasked>>

(* :421 the launch fails with the server up. With a handoff the new row is archived
   (:431); without one nothing is undone (:446), and send_session_message stops row k (:314). *)
LaunchFailed ==
  /\ LaunchFails /\ pc = "launching"
  /\ IF prev = 0
     THEN /\ live' = StopOnFailure(live, kill)
          /\ pc' = "idle" /\ new' = 0 /\ kill' = 0
          /\ UNCHANGED archived
     ELSE /\ archived' = [archived EXCEPT ![new] = TRUE]
          /\ pc' = "failed"
          /\ UNCHANGED <<live, new, kill>>
  /\ UNCHANGED <<rows, harness, pstopped, convo, recs, holder, setting, changes,
                 crashes, wake, prev, lastEngine, unasked>>

(* take_back_lead, leads.rs:530: one blocking call reverts the record and moves the
   holdings back (revert_lead_handoff, lead_handoffs.rs:50) and clears person_stopped;
   then send_session_message stops row k (:314). *)
TakeBack ==
  /\ pc = "failed"
  /\ recs' = recs \ {<<prev, new>>}
  /\ holder' = [k \in Kids |-> IF holder[k] = new THEN prev ELSE holder[k]]
  /\ pstopped' = [pstopped EXCEPT ![prev] = FALSE]
  /\ live' = StopOnFailure(live, kill)
  /\ pc' = "idle" /\ prev' = 0 /\ new' = 0 /\ kill' = 0
  /\ UNCHANGED <<rows, harness, archived, convo, setting, changes, crashes, wake,
                 lastEngine, unasked>>

(* The server dies at any await. Every harness dies with it, the Lead lock and the
   in-flight deliver_lead are gone, and settle_stale_sessions (store/sessions.rs:743)
   queues a wake for each row that was mid-turn: any live one may have been. *)
Crash ==
  /\ Crashes /\ crashes < MaxCrashes
  /\ crashes' = crashes + 1
  /\ wake' = {r \in Existing : live[r]}
  /\ live' = [r \in Rows |-> FALSE]
  /\ pc' = "idle" /\ prev' = 0 /\ new' = 0 /\ kill' = 0
  /\ UNCHANGED <<rows, harness, archived, pstopped, convo, recs, holder, setting,
                 changes, lastEngine, unasked>>

(* The restart waker (sessions/wake.rs): check (:159) skips an archived row or one with
   no conversation, wake_one (:207) one a person stopped. No Lead lock, no newest_lead. *)
RestartWake(r) ==
  /\ r \in wake
  /\ wake' = wake \ {r}
  /\ live' = IF ~archived[r] /\ convo[r] /\ ~pstopped[r]
             THEN [live EXCEPT ![r] = TRUE] ELSE live
  /\ UNCHANGED <<rows, harness, archived, pstopped, convo, recs, holder, setting,
                 changes, crashes, pc, prev, new, kill, lastEngine, unasked>>

(* set_lead_harness, leads.rs:136, or the global harness it falls back to. No Lead lock. *)
ChangeSetting(h) ==
  /\ h # setting /\ changes < MaxChanges
  /\ setting' = h /\ changes' = changes + 1
  /\ UNCHANGED <<rows, harness, archived, pstopped, live, convo, recs, holder, crashes,
                 wake, pc, prev, new, kill, lastEngine, unasked>>

(* A Lead's harness exits, or an agent stops it (kill_session, hyprlayer-server dispatch.rs:1811). *)
LeadExits(r) ==
  /\ live[r]
  /\ live' = [live EXCEPT ![r] = FALSE]
  /\ UNCHANGED <<rows, harness, archived, pstopped, convo, recs, holder, setting,
                 changes, crashes, wake, pc, prev, new, kill, lastEngine, unasked>>

(* A person stops a Lead: stop_by_person (sessions/service.rs:622) sets person_stopped (:631). *)
PersonStops(r) ==
  /\ live[r]
  /\ live' = [live EXCEPT ![r] = FALSE]
  /\ pstopped' = [pstopped EXCEPT ![r] = TRUE]
  /\ UNCHANGED <<rows, harness, archived, convo, recs, holder, setting, changes,
                 crashes, wake, pc, prev, new, kill, lastEngine, unasked>>

(* set_archived (sessions/service.rs:772), for a person (dispatch) or an agent (MCP
   archive_agent). No Lead lock. A starting row is working (store/sessions.rs:400) and a
   running Lead is refused (:780); archive_live drops that refusal, as the code before it did. *)
Archive(r) ==
  /\ Archives /\ r \in Existing /\ ~archived[r]
  /\ (Design = "archive_live" \/ ~live[r])
  /\ ~(pc \in {"prepared", "stopped", "launching"} /\ r = new)
  /\ archived' = [archived EXCEPT ![r] = TRUE]
  /\ UNCHANGED <<rows, harness, pstopped, live, convo, recs, holder, setting, changes,
                 crashes, wake, pc, prev, new, kill, lastEngine, unasked>>

(* A live Lead starts an agent or a worktree: hold_lead_seat (leads.rs:468) takes the Lead
   lock and refuses only a Lead with a lead_replacement (:482). *)
LeadSpawns(r, k) ==
  /\ pc = "idle" /\ live[r] /\ holder[k] = 0
  /\ Replacement(r) = 0
  /\ holder' = [holder EXCEPT ![k] = r]
  /\ UNCHANGED <<rows, harness, archived, pstopped, live, convo, recs, setting, changes,
                 crashes, wake, pc, prev, new, kill, lastEngine, unasked>>

(* A child reports to its spawner (Waiter::run, agent_control/wake.rs:952): after the Lead
   lock (:970), to the lead_replacement if there is one (:979), else it revives its own
   exited Lead (revive_with :1364 -> revive_session, agent_control/spawn.rs:532, which
   refuses an archived row, one with no conversation, or one a person stopped). *)
ChildReports(k) ==
  /\ pc = "idle" /\ holder[k] # 0
  /\ LET t == IF Replacement(holder[k]) # 0 THEN Replacement(holder[k]) ELSE holder[k] IN
     /\ ~live[t] /\ ~archived[t] /\ convo[t] /\ ~pstopped[t]
     /\ live' = [live EXCEPT ![t] = TRUE]
  /\ UNCHANGED <<rows, harness, archived, pstopped, convo, recs, holder, setting,
                 changes, crashes, wake, pc, prev, new, kill, lastEngine, unasked>>

Next ==
  \/ MessageLead \/ PersonSends \/ Redirect \/ MarkPrevStopped \/ MoveHoldings
  \/ Launched \/ LaunchFailed \/ TakeBack \/ Crash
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
  /\ lastEngine \in Harnesses \cup {"none"}
  /\ unasked \in BOOLEAN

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

(* The user's incident, as a rule that should fail: a handoff begins from a codex row
   to claude while the setting and the Lead last talked to are both claude, because the
   newer claude Lead was stopped and archived. Only the archive configs check it. *)
IncidentUnreachable ==
  ~(/\ pc = "prepared" /\ harness[prev] = "codex" /\ setting = "claude"
    /\ lastEngine = "claude"
    /\ \E r \in Existing : r > prev /\ harness[r] = "claude" /\ archived[r] /\ ~live[r])
=============================================================================
