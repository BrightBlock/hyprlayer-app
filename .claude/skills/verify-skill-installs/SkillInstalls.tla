---------------------------- MODULE SkillInstalls ----------------------------
(* One skill folder in one scope: its store dir, its two link paths, and its
   lock entry, under install, update (replace), remove, restore and repair. Every
   filesystem step can fail (the operation's undo runs) or be cut off by a
   crash (nothing runs). The person or another tool may delete the store or a
   link, or put their own entry at a free link path. Operations hold the
   scope mutex, so they never overlap, and each starts by sweeping the store's
   leftovers (storeJunk' = 0); install, remove and restore also sweep beside the
   links (update does it in ReplaceSweep).
   See SKILL.md for the coverage map. *)
EXTENDS Naturals, FiniteSets, Sequences

CONSTANTS Windows, MaxCrashes, MaxFaults, MaxDamage

Targets == {"claude", "agents"}
Order == <<"claude", "agents">>
Versions == {"A", "B"}
Copy(v) == "copy" \o v

VARIABLES
  store, link, lock,
  storeJunk, linkJunk,
  pc, ver, idx, made, states, oldStore, swapped, tmpLink,
  owned0,
  foreign,
  crashes, faults, damage,
  justDone,
  committed, aside, purged, edited, repairOf,
  stuck, owed, lookalike, journal

vars == <<store, link, lock, storeJunk, linkJunk, pc, ver, idx, made, states,
          oldStore, swapped, tmpLink, owned0, foreign, crashes, faults, damage,
          justDone, committed, aside, purged, edited, repairOf, stuck, owed, lookalike, journal>>
(* committed: link paths the index tracks; aside: Windows stubs set aside by a swap recorded in the git dir;
   purged: committed links the person or Remove deleted; edited: committed stubs the person
   changed ("mine"); repairOf: whose repair is running; stuck: this operation's sweep met a held
   file and kept its records; owed: a launch skipped its repair while an operation held the mutex;
   lookalike: a file of the person's beside the links named like a swap's leftover; journal: the
   scope's swaps can be recorded (FALSE where the git dir won't take a record). A record is written
   whole and renamed in, so a crash leaves a complete one or none. *)
gitVars == <<committed, aside, purged, edited, repairOf>>
opVars == <<pc, ver, idx, made, states, oldStore, swapped, tmpLink, owned0>>
fsVars == <<store, link, lock, storeJunk, linkJunk>>

(* layout::link_state with the lock as it is now. Every copy the app makes carries
   COPY_MARKER, so one that isn't the lock's content is stale, never foreign. *)
StateIn(l, t) ==
  CASE l[t] = "none" -> "absent"
    [] l[t] = "foreign" -> "foreign"
    [] l[t] \in {"text", "mine"} -> "text"
    [] l[t] = "sym" -> IF store # "none" THEN "healthy" ELSE "dangling"
    [] OTHER -> IF lock # "none" /\ l[t] = Copy(lock) THEN "healthy" ELSE "stale"

State(t) == StateIn(link, t)

Owned(t) == State(t) \notin {"absent", "foreign"}

(* Layout::sweep_swaps: a stub a recorded swap set aside before its symlink moved in goes back if its
   link path is free, and is dropped if not; every other recorded leftover beside the links goes. It
   acts only on recorded swaps, so the person's lookalike file is never taken for one. A held file
   (Windows) stops a put-back or a removal: that swap keeps its record and temp link, and the next
   sweep tries again. With no journal nothing is recorded, so nothing beside the links is touched.
   j is the leftover count the sweep starts from. *)
Unaside == [t \in Targets |-> IF t \in aside /\ link[t] = "none" THEN "text" ELSE link[t]]
Unpurged == purged \ {t \in aside : link[t] = "none"}
Sweep(j) ==
  \/ /\ journal /\ link' = Unaside /\ aside' = {} /\ purged' = Unpurged
     /\ linkJunk' = 0 /\ stuck' = FALSE /\ UNCHANGED faults
  \/ /\ journal /\ aside # {} /\ faults < MaxFaults /\ faults' = faults + 1 /\ stuck' = TRUE
     /\ \/ UNCHANGED <<link, aside, purged>> /\ linkJunk' = j
        \/ link' = Unaside /\ aside' = {} /\ purged' = Unpurged /\ linkJunk' = j
  \/ /\ ~journal /\ linkJunk' = j /\ stuck' = FALSE /\ UNCHANGED <<link, aside, purged, faults>>

(* layout::link_skill: a symlink; on Windows the symlink may be refused and a marked copy
   of the store made (tmp beside, mark, rename: one step here) *)
Linked == IF Windows THEN {"sym", Copy(store)} ELSE {"sym"}

(* A committed skill checks out as its store and lock, with each link a text file
   where the checkout has no symlinks. *)
Init ==
  /\ link \in [Targets -> {"none", "foreign", "text"}]
  /\ IF \E t \in Targets : link[t] = "text"
     THEN store \in {"none", "A"} /\ lock \in {"none", "A"}
     ELSE store = "none" /\ lock = "none"
  /\ foreign = {t \in Targets : link[t] = "foreign"}
  /\ storeJunk = 0 /\ linkJunk = 0
  /\ pc = "idle" /\ ver = "A" /\ idx = 1 /\ made = {} /\ states = [t \in Targets |-> "absent"]
  /\ oldStore = "none" /\ swapped = {} /\ tmpLink = FALSE /\ owned0 = {}
  /\ crashes = 0 /\ faults = 0 /\ damage = 0
  /\ justDone = "none"
  /\ committed = {t \in Targets : link[t] = "text"}
  /\ aside = {} /\ purged = {} /\ edited = {} /\ repairOf = "launch"
  /\ stuck = FALSE /\ owed = FALSE /\ lookalike = TRUE
  /\ journal \in BOOLEAN

Finish(op) == /\ pc' = "idle" /\ justDone' = op

----------------------------------------------------------------------------
(* install::commit, the fresh-install branch *)

InstallStart(v) ==
  /\ pc = "idle"
  /\ ver' = v
  /\ justDone' = "none"
  /\ Sweep(linkJunk)
  /\ IF \E t \in Targets : link'[t] # "none" \/ lock # "none"
     THEN pc' = "idle"
     ELSE pc' = "i_clear"
  /\ storeJunk' = 0
  /\ made' = {} /\ swapped' = {} /\ tmpLink' = FALSE /\ idx' = 1
  /\ UNCHANGED <<store, lock, states, oldStore, owned0, foreign,
                 crashes, damage>>
  /\ UNCHANGED <<committed, edited, repairOf>>

(* `if store_dir.exists() { remove_dir_all }`, then the tmp copy *)
InstallClear ==
  /\ pc = "i_clear"
  /\ store' = "none"
  /\ storeJunk' = storeJunk + 1
  /\ pc' = "i_store" /\ idx' = 1 /\ made' = {}
  /\ UNCHANGED <<link, lock, linkJunk, ver, states, oldStore, swapped, tmpLink,
                 owned0, foreign, crashes, faults, damage, justDone>>

(* rename(tmp, store_dir) *)
InstallStore ==
  /\ pc = "i_store"
  /\ store' = ver /\ storeJunk' = storeJunk - 1
  /\ pc' = "i_link"
  /\ UNCHANGED <<link, lock, linkJunk, ver, idx, made, states, oldStore, swapped,
                 tmpLink, owned0, foreign, crashes, faults, damage, justDone>>

InstallLink ==
  /\ pc = "i_link"
  /\ LET t == Order[idx] IN
       /\ link[t] = "none"
       /\ \E l \in Linked : link' = [link EXCEPT ![t] = l]
       /\ made' = made \cup {t}
       /\ purged' = purged \ {t}
  /\ IF idx = 2 THEN pc' = "i_lock" /\ UNCHANGED idx ELSE idx' = idx + 1 /\ UNCHANGED pc
  /\ UNCHANGED <<store, lock, storeJunk, linkJunk, ver, states, oldStore, swapped,
                 tmpLink, owned0, foreign, crashes, faults, damage, justDone>>
  /\ UNCHANGED <<committed, aside, edited, repairOf>>

(* lock::write, tmp + rename, then the repair EndRepair runs *)
InstallLock ==
  /\ pc = "i_lock"
  /\ lock' = ver
  /\ pc' = "p_record" /\ idx' = 1 /\ repairOf' = "install"
  /\ UNCHANGED <<store, link, storeJunk, linkJunk, ver, made, states, justDone,
                 oldStore, swapped, tmpLink, owned0, foreign, crashes, faults, damage>>
  /\ UNCHANGED <<committed, aside, purged, edited>>

(* Undo::run *)
InstallUndo ==
  /\ pc \in {"i_store", "i_link", "i_lock"}
  /\ faults < MaxFaults
  /\ faults' = faults + 1
  /\ link' = [t \in Targets |-> IF t \in made THEN "none" ELSE link[t]]
  /\ store' = IF pc = "i_store" THEN store ELSE "none"
  /\ storeJunk' = IF pc = "i_store" THEN storeJunk - 1 ELSE storeJunk
  /\ pc' = "idle"
  /\ purged' = purged \cup (made \cap committed)
  /\ UNCHANGED <<lock, linkJunk, ver, idx, made, states, oldStore, swapped, tmpLink,
                 owned0, foreign, crashes, damage, justDone>>
  /\ UNCHANGED <<committed, aside, edited, repairOf>>

----------------------------------------------------------------------------
(* install::replace: an update, or an approved restore *)

ReplaceStart(v) ==
  /\ pc = "idle"
  /\ ver' = v
  /\ justDone' = "none"
  /\ IF lock = "none" THEN pc' = "idle" ELSE pc' = "r_sweep"
  /\ storeJunk' = 0
  /\ made' = {} /\ swapped' = {} /\ tmpLink' = FALSE /\ idx' = 1
  /\ UNCHANGED <<store, link, lock, linkJunk, states, oldStore, owned0, foreign,
                 crashes, faults, damage>>

(* sweep_swaps (SkillService::install, before install::commit), then the link states by the old lock *)
ReplaceSweep ==
  /\ pc = "r_sweep"
  /\ Sweep(linkJunk)
  /\ states' = [t \in Targets |-> StateIn(link', t)]
  /\ pc' = "r_aside"
  /\ UNCHANGED <<store, lock, storeJunk, ver, idx, made, oldStore, swapped,
                 tmpLink, owned0, foreign, crashes, damage, justDone>>
  /\ UNCHANGED <<committed, edited, repairOf>>

(* rename(store_dir, .old-<token>), then the tmp copy *)
ReplaceAside ==
  /\ pc = "r_aside"
  /\ oldStore' = store
  /\ store' = "none"
  /\ storeJunk' = storeJunk + (IF store # "none" THEN 1 ELSE 0) + 1
  /\ pc' = "r_store"
  /\ UNCHANGED <<link, lock, linkJunk, ver, idx, made, states, swapped, tmpLink,
                 owned0, foreign, crashes, faults, damage, justDone>>

ReplaceStore ==
  /\ pc = "r_store"
  /\ store' = ver /\ storeJunk' = storeJunk - 1
  /\ pc' = "r_link" /\ idx' = 1 /\ made' = {} /\ swapped' = {}
  /\ UNCHANGED <<link, lock, linkJunk, ver, states, oldStore, tmpLink, owned0,
                 foreign, crashes, faults, damage, justDone>>

NextLink == IF idx = 2 THEN pc' = "r_lock" /\ UNCHANGED idx
            ELSE pc' = "r_link" /\ idx' = idx + 1

(* One link: an owned copy (healthy or stale) is refreshed (tmp, set aside, rename); an absent or
   text-file one is (re)made unless the index tracks it; anything else is left. *)
ReplaceLink ==
  /\ pc = "r_link"
  /\ LET t == Order[idx] IN
       CASE states[t] \in {"healthy", "stale"} /\ link[t] \notin {"sym", "none"} ->
              /\ linkJunk' = linkJunk + 1 /\ tmpLink' = TRUE
              /\ pc' = "r_refresh_aside"
              /\ UNCHANGED <<link, made, swapped, idx>>
         [] states[t] = "text" /\ t \notin committed ->
              /\ link' = [link EXCEPT ![t] = "none"]
              /\ linkJunk' = linkJunk + 1 /\ swapped' = swapped \cup {<<t, "text">>}
              /\ pc' = "r_make"
              /\ UNCHANGED <<made, tmpLink, idx>>
         [] states[t] = "absent" /\ link[t] = "none" /\ t \notin committed ->
              /\ pc' = "r_make"
              /\ UNCHANGED <<link, linkJunk, made, swapped, tmpLink, idx>>
         [] OTHER ->
              /\ NextLink
              /\ UNCHANGED <<link, linkJunk, made, swapped, tmpLink>>
  /\ UNCHANGED <<store, lock, storeJunk, ver, states, oldStore, owned0, foreign,
                 crashes, faults, damage, justDone>>

ReplaceMake ==
  /\ pc = "r_make"
  /\ LET t == Order[idx] IN
       /\ \E l \in Linked : link' = [link EXCEPT ![t] = l]
       /\ made' = IF states[t] = "absent" THEN made \cup {t} ELSE made
  /\ NextLink
  /\ UNCHANGED <<store, lock, storeJunk, linkJunk, ver, states, oldStore, swapped,
                 tmpLink, owned0, foreign, crashes, faults, damage, justDone>>

(* refresh_copy: set_aside(link), then rename(tmp, link) *)
ReplaceRefreshAside ==
  /\ pc = "r_refresh_aside"
  /\ LET t == Order[idx] IN link' = [link EXCEPT ![t] = "none"]
  /\ linkJunk' = linkJunk + 1
  /\ swapped' = swapped \cup {<<Order[idx], link[Order[idx]]>>}
  /\ pc' = "r_refresh_in"
  /\ UNCHANGED <<store, lock, storeJunk, ver, idx, made, states, oldStore, tmpLink,
                 owned0, foreign, crashes, faults, damage, justDone>>

ReplaceRefreshIn ==
  /\ pc = "r_refresh_in"
  /\ LET t == Order[idx] IN link' = [link EXCEPT ![t] = Copy(store)]
  /\ linkJunk' = linkJunk - 1 /\ tmpLink' = FALSE
  /\ NextLink
  /\ UNCHANGED <<store, lock, storeJunk, ver, states, made, oldStore, swapped,
                 owned0, foreign, crashes, faults, damage, justDone>>

ReplaceLock ==
  /\ pc = "r_lock"
  /\ lock' = ver
  /\ pc' = "r_clean"
  /\ UNCHANGED <<store, link, storeJunk, linkJunk, ver, idx, made, states,
                 oldStore, swapped, tmpLink, owned0, foreign, crashes, faults,
                 damage, justDone>>

(* remove_any on the old store and every set-aside link, then the repair *)
ReplaceClean ==
  /\ pc = "r_clean"
  /\ storeJunk' = storeJunk - (IF oldStore # "none" THEN 1 ELSE 0)
  /\ Sweep(linkJunk - Cardinality(swapped))
  /\ pc' = "p_record" /\ idx' = 1 /\ repairOf' = "replace"
  /\ UNCHANGED <<store, lock, ver, made, states, oldStore, swapped,
                 tmpLink, owned0, foreign, crashes, damage, justDone>>
  /\ UNCHANGED <<committed, edited>>

(* ReplaceUndo::run: new links out, set-asides back, tmps and new store out, old store back *)
ReplaceUndo ==
  /\ pc \in {"r_store", "r_link", "r_make", "r_refresh_aside", "r_refresh_in", "r_lock"}
  /\ faults < MaxFaults
  /\ faults' = faults + 1
  /\ LET restored(t) ==
           IF t \in made THEN "none"
           ELSE IF \E p \in swapped : p[1] = t
                THEN (CHOOSE p \in swapped : p[1] = t)[2]
                ELSE link[t]
     IN link' = [t \in Targets |-> restored(t)]
  /\ linkJunk' = linkJunk - Cardinality(swapped) - (IF tmpLink THEN 1 ELSE 0)
  /\ store' = oldStore
  /\ storeJunk' = storeJunk - (IF oldStore # "none" THEN 1 ELSE 0)
                  - (IF pc = "r_store" THEN 1 ELSE 0)
  /\ tmpLink' = FALSE
  /\ pc' = "idle"
  /\ UNCHANGED <<lock, ver, idx, made, states, oldStore, swapped, owned0, foreign,
                 crashes, damage, justDone>>

----------------------------------------------------------------------------
(* install::remove *)

RemoveStart ==
  /\ pc = "idle"
  /\ justDone' = "none"
  /\ Sweep(linkJunk)
  /\ owned0' = {t \in Targets : StateIn(link', t) \notin {"absent", "foreign"}}
  /\ IF owned0' = {} /\ lock = "none" /\ store = "none"
     THEN pc' = "idle"
     ELSE pc' = "m_links"
  /\ storeJunk' = 0
  /\ made' = {} /\ swapped' = {} /\ tmpLink' = FALSE /\ idx' = 1
  /\ UNCHANGED <<store, lock, ver, states, oldStore, foreign, crashes, damage>>
  /\ UNCHANGED <<committed, edited, repairOf>>

RemoveLinks ==
  /\ pc = "m_links"
  /\ IF owned0 = {}
     THEN pc' = "m_store" /\ UNCHANGED <<link, owned0>>
     ELSE \E t \in owned0 :
            /\ link' = [link EXCEPT ![t] = "none"]
            /\ owned0' = owned0 \ {t}
            /\ UNCHANGED pc
  /\ purged' = purged \cup ((owned0 \ owned0') \cap committed)
  /\ edited' = edited \ (owned0 \ owned0')
  /\ UNCHANGED <<store, lock, storeJunk, linkJunk, ver, idx, made, states, oldStore,
                 swapped, tmpLink, foreign, crashes, faults, damage, justDone>>
  /\ UNCHANGED <<committed, aside, repairOf>>

RemoveStore ==
  /\ pc = "m_store"
  /\ store' = "none"
  /\ pc' = "m_lock"
  /\ UNCHANGED <<link, lock, storeJunk, linkJunk, ver, idx, made, states, oldStore,
                 swapped, tmpLink, owned0, foreign, crashes, faults, damage, justDone>>

(* lock::write, then the repair EndRepair runs *)
RemoveLock ==
  /\ pc = "m_lock"
  /\ lock' = "none"
  /\ pc' = "p_record" /\ idx' = 1 /\ repairOf' = "remove"
  /\ UNCHANGED <<store, link, storeJunk, linkJunk, ver, made, states, oldStore, justDone,
                 swapped, tmpLink, owned0, foreign, crashes, faults, damage>>
  /\ UNCHANGED <<committed, aside, purged, edited>>

(* A step of remove fails: it returns the error with no undo, and EndRepair still runs the repair *)
RemoveFails ==
  /\ pc \in {"m_links", "m_store", "m_lock"}
  /\ faults < MaxFaults
  /\ faults' = faults + 1
  /\ pc' = "p_record" /\ idx' = 1 /\ repairOf' = "launch"
  /\ UNCHANGED <<fsVars, ver, made, states, oldStore, swapped, tmpLink, owned0,
                 foreign, crashes, damage, justDone>>
  /\ UNCHANGED <<committed, aside, purged, edited>>

----------------------------------------------------------------------------
(* SkillService::restore_entry: a store whose content_hash differs from the lock's
   (missing or stale) is refetched at the locked commit; its hash matches the lock,
   so adopt_into_store sets any stale store aside, renames the copy in and removes
   the old one. Then Layout::relink. *)

RestoreStart ==
  /\ pc = "idle"
  /\ lock # "none"
  /\ justDone' = "none"
  /\ pc' = CASE store = lock -> "s_relink"
            [] store = "none" -> "s_adopt"
            [] OTHER -> "s_aside"
  /\ oldStore' = "none"
  /\ storeJunk' = 0
  /\ made' = {} /\ swapped' = {} /\ tmpLink' = FALSE /\ idx' = 1
  /\ Sweep(linkJunk)
  /\ UNCHANGED <<store, lock, ver, states, owned0, foreign, crashes, damage>>
  /\ UNCHANGED <<committed, repairOf, edited>>

(* rename(store_dir, .old-<token>) *)
RestoreAside ==
  /\ pc = "s_aside"
  /\ oldStore' = store
  /\ store' = "none"
  /\ storeJunk' = storeJunk + 1
  /\ pc' = "s_adopt"
  /\ UNCHANGED <<link, lock, linkJunk, ver, idx, made, states, swapped, tmpLink,
                 owned0, foreign, crashes, faults, damage, justDone>>

(* rename(tmp, store_dir) *)
RestoreAdopt ==
  /\ pc = "s_adopt"
  /\ store' = lock
  /\ pc' = IF oldStore # "none" THEN "s_clean" ELSE "s_relink"
  /\ UNCHANGED <<link, lock, storeJunk, linkJunk, ver, idx, made, states, oldStore,
                 swapped, tmpLink, owned0, foreign, crashes, faults, damage, justDone>>

(* remove_any(.old-<token>), its error ignored *)
RestoreClean ==
  /\ pc = "s_clean"
  /\ storeJunk' = storeJunk - 1
  /\ pc' = "s_relink"
  /\ UNCHANGED <<store, link, lock, linkJunk, ver, idx, made, states, oldStore,
                 swapped, tmpLink, owned0, foreign, crashes, faults, damage, justDone>>

(* healthy, foreign, and absent or text where the index tracks the link, are left; absent is
   made; dangling, text and stale are removed then made. Then the repair runs, and finishing it finishes the restore. *)
RestoreRelink ==
  /\ pc = "s_relink"
  /\ LET t == Order[idx] IN
       IF \/ State(t) \in {"healthy", "foreign"}
          \/ t \in committed /\ State(t) \in {"absent", "text"}
       THEN UNCHANGED link
       ELSE \E l \in Linked : link' = [link EXCEPT ![t] = l]
  /\ IF idx = 2 THEN pc' = "p_record" /\ idx' = 1 /\ repairOf' = "restore"
     ELSE idx' = idx + 1 /\ UNCHANGED <<pc, repairOf>>
  /\ UNCHANGED <<store, lock, storeJunk, linkJunk, ver, made, states, oldStore,
                 swapped, tmpLink, owned0, foreign, crashes, faults, damage, justDone>>
  /\ UNCHANGED <<committed, aside, purged, edited>>

(* A failed rename(tmp, store_dir) renames the set-aside store back *)
RestoreFails ==
  /\ pc \in {"s_aside", "s_adopt", "s_relink"}
  /\ faults < MaxFaults
  /\ faults' = faults + 1
  /\ IF pc = "s_adopt" /\ oldStore # "none"
     THEN store' = oldStore /\ storeJunk' = storeJunk - 1
     ELSE UNCHANGED <<store, storeJunk>>
  /\ pc' = "idle"
  /\ UNCHANGED <<link, lock, linkJunk, ver, idx, made, states, oldStore, swapped,
                 tmpLink, owned0, foreign, crashes, damage, justDone>>

----------------------------------------------------------------------------
(* runtime::skills::repair_now: Layout::sweep_swaps, repair::find, then repair::link_stubs. Each
   operation publishes one manifest covering every selected stub before it starts any swap.
   Each swap makes a symlink beside the stub and moves it over the stub. On Unix the move is one rename; on Windows the stub is first set
   aside beside it, renamed back if the move fails, and removed after. Windows may refuse the symlink, leaving the text
   file. Any other error is recorded and the next stub tried. Never a junction or a copy. A
   launch starts one only when the scope mutex is free (try_lock); an install, update or
   Restore runs one last, on every way out. *)

RepairStart ==
  /\ pc = "idle"
  /\ justDone' = "none"
  /\ pc' = "p_record" /\ idx' = 1
  /\ Sweep(linkJunk) /\ repairOf' = "launch"
  /\ UNCHANGED <<store, lock, storeJunk, ver, made, states, oldStore, swapped,
                 tmpLink, owned0, foreign, crashes, damage, committed, edited>>

RepairNext == IF idx = 2
              THEN /\ pc' = "idle" /\ UNCHANGED idx /\ owed' = FALSE
                   /\ justDone' = IF repairOf = "launch" THEN justDone ELSE repairOf
              ELSE pc' = "p_tmp" /\ idx' = idx + 1 /\ UNCHANGED <<justDone, owed>>

RepairKeep == <<store, lock, storeJunk, ver, made, states, oldStore, swapped, tmpLink,
                owned0, foreign, crashes, faults, damage>>

HasStubs == store # "none" /\ \E t \in Targets : link[t] = "text"

(* A complete manifest is published before any swap. A partial manifest has no leftovers. *)
RepairPublish ==
  /\ pc = "p_record"
  /\ journal \/ ~HasStubs
  /\ pc' = "p_tmp"
  /\ UNCHANGED <<RepairKeep, link, linkJunk, idx, justDone, owed, gitVars>>

(* symlink(target, .<f>.tmp-<uuid>), or Windows' refusal *)
RepairTmp ==
  /\ pc = "p_tmp"
  /\ IF link[Order[idx]] = "text" /\ store # "none"
     THEN \/ linkJunk' = linkJunk + 1 /\ pc' = (IF Windows THEN "p_aside" ELSE "p_in")
             /\ UNCHANGED <<idx, justDone, owed>>
          \/ Windows /\ RepairNext /\ UNCHANGED linkJunk
     ELSE RepairNext /\ UNCHANGED linkJunk
  /\ UNCHANGED <<link>> /\ UNCHANGED RepairKeep /\ UNCHANGED gitVars

(* Windows: rename(stub, .<f>.old-<uuid>) *)
RepairAside ==
  /\ pc = "p_aside"
  /\ link' = [link EXCEPT ![Order[idx]] = "none"]
  /\ aside' = aside \cup {Order[idx]}
  /\ pc' = "p_in"
  /\ UNCHANGED <<idx, justDone, linkJunk>> /\ UNCHANGED RepairKeep
  /\ UNCHANGED <<committed, purged, repairOf, edited>>

(* rename(tmp, link); on Windows the stub at .<f>.old-<uuid> is now plain junk *)
RepairIn ==
  /\ pc = "p_in"
  /\ link' = [link EXCEPT ![Order[idx]] = "sym"]
  /\ IF Windows
     THEN /\ pc' = "p_drop" /\ UNCHANGED <<idx, justDone, linkJunk, owed>>
          /\ aside' = aside \ {Order[idx]}
     ELSE RepairNext /\ linkJunk' = linkJunk - 1 /\ UNCHANGED aside
  /\ UNCHANGED RepairKeep /\ UNCHANGED <<committed, purged, repairOf, edited>>

(* Windows: remove_file(.<f>.old-<uuid>) *)
RepairDrop ==
  /\ pc = "p_drop"
  /\ linkJunk' = linkJunk - 1
  /\ RepairNext
  /\ UNCHANGED link /\ UNCHANGED RepairKeep /\ UNCHANGED gitVars

(* A failed step: Windows renames the stub back and the tmp link is removed; the next stub is
   tried, and the operation the repair ends isn't counted settled, since the failure is reported *)
RepairFails ==
  /\ pc \in {"p_tmp", "p_aside", "p_in"}
  /\ faults < MaxFaults
  /\ faults' = faults + 1
  /\ repairOf' = "launch"
  /\ IF idx = 2 THEN pc' = "idle" /\ UNCHANGED idx ELSE pc' = "p_tmp" /\ idx' = idx + 1
  /\ CASE pc = "p_in" /\ Windows ->
            /\ link' = [link EXCEPT ![Order[idx]] = "text"] /\ linkJunk' = linkJunk - 1
            /\ aside' = aside \ {Order[idx]}
        [] pc \in {"p_aside", "p_in"} ->
            linkJunk' = linkJunk - 1 /\ UNCHANGED <<link, aside>>
        [] OTHER -> UNCHANGED <<link, linkJunk, aside>>
  /\ UNCHANGED <<store, lock, storeJunk, ver, made, states, oldStore, swapped, tmpLink,
                 owned0, foreign, crashes, damage, justDone, committed, purged, edited>>

(* When publication fails, every stub stays and the repair reports the failure. *)
RepairUnrecorded ==
  /\ pc = "p_record" /\ ~journal /\ HasStubs
  /\ repairOf' = "launch" /\ pc' = "idle"
  /\ UNCHANGED <<fsVars, idx, ver, made, states, oldStore, swapped, tmpLink, owned0, foreign,
                 crashes, faults, damage, justDone, committed, aside, purged, edited>>

(* A launch while an operation holds the scope mutex skips its repair (try_lock) *)
LaunchSkipped ==
  /\ pc \notin {"idle", "p_record", "p_tmp", "p_aside", "p_in", "p_drop"}
  /\ ~owed
  /\ owed' = TRUE
  /\ UNCHANGED <<fsVars, opVars, foreign, crashes, faults, damage, justDone, gitVars,
                 stuck, lookalike, journal>>

----------------------------------------------------------------------------
(* The server is killed mid-operation: no undo runs. A committed link path an update left
   empty reads as the person's deletion from then on: nothing can tell the two apart. *)
Crash ==
  /\ pc # "idle"
  /\ crashes < MaxCrashes
  /\ crashes' = crashes + 1
  /\ pc' = "idle" /\ tmpLink' = FALSE
  /\ purged' = purged \cup {t \in committed \ aside : link[t] = "none"}
  /\ UNCHANGED <<fsVars, ver, idx, made, states, oldStore, swapped, owned0, foreign,
                 faults, damage, justDone>>
  /\ UNCHANGED <<committed, aside, edited, repairOf>>

(* Someone else deletes the store or a link, or puts their own entry at a free link path *)
Damage ==
  /\ pc = "idle"
  /\ damage < MaxDamage
  /\ damage' = damage + 1
  /\ justDone' = "none"
  /\ \/ store # "none" /\ store' = "none" /\ UNCHANGED <<link, foreign, purged, edited>>
     \/ \E t \in Targets :
          /\ link[t] # "none"
          /\ link' = [link EXCEPT ![t] = "none"]
          /\ foreign' = foreign \ {t}
          /\ purged' = IF t \in committed /\ link[t] # "foreign" THEN purged \cup {t} ELSE purged
          /\ edited' = edited \ {t}
          /\ UNCHANGED store
     \/ \E t \in Targets :
          /\ link[t] = "none"
          /\ link' = [link EXCEPT ![t] = "foreign"]
          /\ foreign' = foreign \cup {t}
          /\ purged' = IF t \in committed THEN purged \cup {t} ELSE purged
          /\ UNCHANGED <<store, edited>>
     \/ \E t \in committed :
          /\ link[t] = "text"
          /\ link' = [link EXCEPT ![t] = "mine"]
          /\ edited' = edited \cup {t}
          /\ UNCHANGED <<store, foreign, purged>>
  /\ UNCHANGED <<lock, storeJunk, linkJunk, opVars, crashes, faults>>
  /\ UNCHANGED <<committed, aside, repairOf>>

Done == pc = "idle" /\ UNCHANGED vars

Next ==
  \/ /\ \/ /\ \/ \E v \in Versions : ReplaceStart(v)
              \/ InstallClear \/ InstallStore
              \/ ReplaceAside \/ ReplaceStore \/ ReplaceLink \/ ReplaceMake
              \/ ReplaceRefreshAside \/ ReplaceRefreshIn \/ ReplaceLock \/ ReplaceUndo
              \/ RemoveStore
              \/ RestoreAside \/ RestoreAdopt \/ RestoreClean \/ RestoreFails
           /\ UNCHANGED gitVars
        \/ InstallLock \/ RemoveLock \/ RemoveFails
        \/ InstallLink \/ InstallUndo \/ RemoveLinks \/ RestoreRelink
        \/ RepairAside \/ RepairFails \/ RepairUnrecorded \/ Crash \/ Damage
     /\ UNCHANGED <<stuck, owed, lookalike, journal>>
  \/ /\ \/ \E v \in Versions : InstallStart(v)
        \/ ReplaceSweep \/ ReplaceClean \/ RemoveStart \/ RestoreStart \/ RepairStart
     /\ UNCHANGED <<owed, lookalike, journal>>
  \/ /\ RepairPublish \/ RepairTmp \/ RepairIn \/ RepairDrop
     /\ UNCHANGED <<stuck, lookalike, journal>>
  \/ LaunchSkipped
  \/ Done

Spec == Init /\ [][Next]_vars

----------------------------------------------------------------------------
(* The rules *)

TypeOK ==
  /\ store \in {"none"} \cup Versions
  /\ lock \in {"none"} \cup Versions
  /\ storeJunk \in Nat /\ linkJunk \in Nat
  /\ stuck \in BOOLEAN /\ owed \in BOOLEAN /\ lookalike \in BOOLEAN /\ journal \in BOOLEAN

(* A swap cannot touch a stub until its manifest has been published. *)
RepairRecorded == pc \in {"p_aside", "p_in", "p_drop"} => journal

(* An entry someone else put at a link path is never deleted or replaced. *)
ForeignUntouched == \A t \in foreign : link[t] = "foreign"

(* Between operations, every entry the app made at a link path is one it still owns, so it can
   remove, update and restore it. *)
AppEntriesOwned ==
  pc = "idle" => \A t \in Targets \ foreign : link[t] # "none" => Owned(t)

(* A finished install, update or restore leaves the store matching the lock and
   every link resolving to it (or someone else's entry left alone). An update or restore
   leaves a committed link to the repair: a symlink, never a copy, or a text file Windows
   refused, or still set aside where a held file stopped the sweep. *)
Consistent ==
  /\ lock # "none" /\ store = lock
  /\ \A t \in Targets : link[t] \in {"sym", Copy(lock), "foreign"}

Settled ==
  /\ lock # "none" /\ store = lock
  /\ \A t \in Targets \ committed : link[t] \in {"sym", Copy(lock), "foreign"}
  /\ \A t \in committed :
       \/ link[t] \in {"sym", Copy(lock), "foreign", "mine"} \cup (IF Windows THEN {"text"} ELSE {})
       \/ link[t] = "none" /\ (t \in purged \/ (stuck /\ t \in aside))

(* A finished remove leaves nothing of the skill but other people's entries. *)
Clean ==
  /\ lock = "none" /\ store = "none"
  /\ \A t \in Targets : link[t] \in {"none", "foreign"}

FinishedOpsConsistent ==
  /\ justDone = "install" => Consistent
  /\ justDone \in {"replace", "restore"} => Settled
  /\ justDone = "remove" => Clean

(* A finished operation leaves no `.tmp-` or `.old-` dirs from earlier crashes, unless a held file
   stopped its sweep, which keeps their records for the next one, or the journal couldn't record
   them, which leaves them where they are rather than guess which are the app's. *)
LeftoversSwept ==
  /\ justDone # "none" => (storeJunk = 0 /\ (linkJunk = 0 \/ stuck \/ ~journal))
  /\ justDone \in {"replace", "restore"} => (aside = {} \/ stuck)

(* A file of the person's beside the links, named like a swap's leftover, is never removed. *)
LookalikesKept == lookalike

(* A launch that skipped its repair while an operation held the mutex is covered by the repair that
   operation runs when it ends, so no finished operation leaves a launch's stubs unlinked. *)
LaunchesRepaired == justDone # "none" => ~owed

(* A committed stub the person edited is never replaced or moved by the app. *)
EditsKept == \A t \in edited : link[t] = "mine"

(* A committed link the person or Remove deleted, or the person replaced with their own entry,
   is made again only by the person's install, which takes it off purged, as does git's own stub
   coming back from where a swap set it aside. *)
DeletionsKept == \A t \in purged : link[t] \in {"none", "foreign"}

(* A committed link is only ever absent because the person or Remove deleted it, or for the
   moment a crash left its stub set aside, which the next repair puts back. *)
StubKept ==
  pc = "idle" => \A t \in committed : link[t] = "none" => t \in purged \/ t \in aside

=============================================================================
