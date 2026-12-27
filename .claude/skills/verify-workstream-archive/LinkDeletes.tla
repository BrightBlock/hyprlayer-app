---------------------------- MODULE LinkDeletes ----------------------------
(* Deleting inside a worktree that holds links to folders outside it, on Windows.
   Git takes a junction for a folder, so a delete git runs can empty the folder the
   junction points to. Two routes delete: archive's prune of ignored files, and the
   removal of a whole worktree (a create that is rolled back, claude's own worktree).
   See SKILL.md for the coverage map. *)
EXTENDS Naturals, FiniteSets

CONSTANTS Design, MaxCrashes

(* git_deletes: git deletes on both routes, with every link in place. app_deletes: the app
   prunes, holding each folder open, and takes links out before git removes a worktree.
   unheld: the same without the hold. unchecked: the same without asking first whether git
   would refuse the worktree. *)
Designs == {"git_deletes", "unheld", "unchecked", "app_deletes"}

(* Where a link can stand: outside every ignored folder, or inside one. *)
Places == {"outside", "inside"}
Routes == {"prune", "remove"}

VARIABLES route, locked, gitFollows, at, began, files, stuck, step, pc, crashes, metLink

vars == <<route, locked, gitFollows, at, began, files, stuck, step, pc, crashes, metLink>>

(* `files` is whether the outside folder a link at that place points to still has its
   files. `gitFollows` is the git version: which places its delete walks through. `locked`
   is a worktree git refuses to remove. *)
Init ==
  /\ route \in Routes /\ locked \in BOOLEAN
  /\ gitFollows \in SUBSET Places
  /\ at \in [Places -> {"link", "folder"}]
  /\ began = at
  /\ files = [p \in Places |-> TRUE]
  /\ stuck \in SUBSET Places
  /\ step = [p \in Places |-> "todo"]
  /\ pc = "running" /\ crashes = 0 /\ metLink = FALSE

GitRefuses == route = "remove" /\ locked

GitDeletes(ps) ==
  /\ files' = [p \in Places |->
       files[p] /\ ~(p \in ps /\ at[p] = "link" /\ p \in gitFollows)]
  /\ metLink' = (metLink \/ \E p \in ps : at[p] = "link")
  /\ at' = [p \in Places |->
       IF p \in ps /\ (at[p] = "folder" \/ p \in gitFollows) THEN "gone" ELSE at[p]]
  /\ pc' = "done"

(* `git clean -X`, or `git worktree remove --force` with every link still there. *)
GitDeletesAll ==
  /\ Design = "git_deletes" /\ pc = "running"
  /\ IF GitRefuses
       THEN pc' = "stopped" /\ UNCHANGED <<at, files, metLink>>
       ELSE GitDeletes(Places)
  /\ UNCHANGED <<route, locked, gitFollows, began, stuck, step, crashes>>

(* prune_listed, hold: look at one place, and hold it if it is a folder. *)
Look(p) ==
  /\ Design # "git_deletes" /\ route = "prune" /\ pc = "running"
  /\ step[p] = "todo"
  /\ step' = [step EXCEPT ![p] = IF at[p] = "folder" THEN "folder" ELSE "link"]
  /\ UNCHANGED <<route, locked, gitFollows, at, began, files, stuck, pc, crashes, metLink>>

(* prune: empty a folder that was seen as one, unlink a link inside an ignored folder,
   and leave a link outside one. A link that can't be removed stays, and the prune goes on. *)
Prune(p) ==
  /\ Design # "git_deletes" /\ route = "prune" /\ pc = "running"
  /\ \/ /\ step[p] = "folder"
        /\ files' = [files EXCEPT ![p] = @ /\ at[p] # "link"]
        /\ at' = [at EXCEPT ![p] = "gone"]
     \/ /\ step[p] = "link"
        /\ files' = files
        /\ at' = IF p = "inside" /\ p \notin stuck THEN [at EXCEPT ![p] = "gone"] ELSE at
  /\ step' = [step EXCEPT ![p] = "past"]
  /\ UNCHANGED <<route, locked, gitFollows, began, stuck, pc, crashes, metLink>>

PruneDone ==
  /\ Design # "git_deletes" /\ route = "prune" /\ pc = "running"
  /\ \A p \in Places : step[p] = "past"
  /\ pc' = "done"
  /\ UNCHANGED <<route, locked, gitFollows, at, began, files, stuck, step, crashes, metLink>>

(* Another process swaps a folder for a link; an open handle that shares no delete stops it. *)
Swap(p) ==
  /\ route = "prune" /\ pc = "running"
  /\ at[p] = "folder"
  /\ ~(Design \in {"app_deletes", "unchecked"} /\ step[p] = "folder")
  /\ at' = [at EXCEPT ![p] = "link"]
  /\ UNCHANGED <<route, locked, gitFollows, began, files, stuck, step, pc, crashes, metLink>>

(* ensure_git_removes: nothing is taken out of a worktree git would refuse. *)
Refuse ==
  /\ Design \in {"unheld", "app_deletes"} /\ GitRefuses /\ pc = "running"
  /\ pc' = "stopped"
  /\ UNCHANGED <<route, locked, gitFollows, at, began, files, stuck, step, crashes, metLink>>

(* take_out_links: every link goes first, and one that can't ends the removal. *)
TakeOut(p) ==
  /\ Design # "git_deletes" /\ route = "remove" /\ pc = "running"
  /\ GitRefuses => Design = "unchecked"
  /\ at[p] = "link"
  /\ IF p \in stuck
       THEN pc' = "stopped" /\ at' = at
       ELSE pc' = pc /\ at' = [at EXCEPT ![p] = "gone"]
  /\ UNCHANGED <<route, locked, gitFollows, began, files, stuck, step, crashes, metLink>>

Remove ==
  /\ Design # "git_deletes" /\ route = "remove" /\ pc = "running"
  /\ \A p \in Places : at[p] # "link"
  /\ GitRefuses => Design = "unchecked"
  /\ IF GitRefuses
       THEN pc' = "stopped" /\ UNCHANGED <<at, files, metLink>>
       ELSE GitDeletes(Places)
  /\ UNCHANGED <<route, locked, gitFollows, began, stuck, step, crashes>>

(* The server dies halfway and the next try starts over on what is left. *)
Crash ==
  /\ pc \in {"running", "stopped"} /\ crashes < MaxCrashes
  /\ crashes' = crashes + 1
  /\ step' = [p \in Places |-> "todo"]
  /\ pc' = "running"
  /\ UNCHANGED <<route, locked, gitFollows, at, began, files, stuck, metLink>>

Done == pc \in {"done", "stopped"} /\ UNCHANGED vars

Next ==
  \/ GitDeletesAll \/ PruneDone \/ Refuse \/ Remove \/ Crash \/ Done
  \/ \E p \in Places : Look(p) \/ Prune(p) \/ Swap(p) \/ TakeOut(p)

Spec == Init /\ [][Next]_vars

----------------------------------------------------------------------------
TypeOK ==
  /\ Design \in Designs /\ route \in Routes /\ locked \in BOOLEAN
  /\ gitFollows \subseteq Places /\ stuck \subseteq Places
  /\ at \in [Places -> {"link", "folder", "gone"}]
  /\ began \in [Places -> {"link", "folder"}]
  /\ files \in [Places -> BOOLEAN]
  /\ step \in [Places -> {"todo", "folder", "link", "past"}]
  /\ pc \in {"running", "stopped", "done"}
  /\ crashes \in 0..MaxCrashes /\ metLink \in BOOLEAN

(* No delete reaches a file outside the worktree. *)
OutsideFilesStay == \A p \in Places : files[p]

(* Git never deletes in a worktree that still holds a link. *)
GitMeetsNoLink == ~metLink

(* A link outside every ignored folder is still there after a prune, so a restore has it. *)
PruneKeepsLinks ==
  (route = "prune" /\ began["outside"] = "link") => at["outside"] = "link"

(* A worktree git refuses to remove keeps every link it had. *)
RefusedKeepsLinks == GitRefuses => at = began
=============================================================================
