----------------------------- MODULE MergeLine -----------------------------
(* One merge line: the pull requests of one project that merge into one target
   branch. Its rows in the database, the one runner that tests and merges the
   front of it, GitHub, the people and agents who change things meanwhile, and
   server crashes. SKILL.md maps every action to the code.

   A tree is the set of changes in it: <<p, v, m>> is version v of pull request p, merged by
   method m, and <<0, k, 0>> somebody's push to the target. Version 1 of a pull request can carry
   the flaw picked in Init; a push to its branch makes a version without it. *)
EXTENDS Integers, Sequences, FiniteSets

CONSTANTS
  Design,      \* "current" is the design; each other breaks one step of it
  N,           \* pull requests
  Base(_),     \* the pull request p is stacked on, or 0
  Flaws,       \* the kinds of flaw Init may pick
  Modes,       \* the Lead's permission modes in play: "bypass", "ask" (no Lead reads as "ask")
  MaxGroup,    \* how many entries are tested together
  MaxActs,     \* what people do to the line: take out, move, archive, change the mode, start again
  MaxOutside,  \* what happens at GitHub: a push to the target, a close, a merge by hand
  MaxPushes,   \* pushes to the pull requests' branches
  MaxCrashes,
  MaxLost,     \* merge requests GitHub never gets
  RacePush,    \* the target may move between the runner's last look and GitHub's merge
  Methods,     \* people may change how a pull request merges
  MaxEdits,    \* changes to the check command in the settings file that the user didn't make
  MaxTroubles, \* checks cut short by something that passes, such as a full disk
  Strangers    \* somebody other than the user may push to a pull request's branch

PRs == 1..N
Designs == {"current", "no_look", "no_pin", "no_retarget", "no_settle", "blind_ok", "lost_wake",
            "free_order", "no_lock", "no_verify", "blame_last", "save_blind",
            "void_named", "any_push", "no_last_run", "no_unblock",
            "late_method", "begin_blind", "keep_group", "trust_file", "old_check", "resume_any",
            "lead_approves", "stuck_test", "stale_target", "check_apart", "trust_name", "pass_red", "stay_red", "early_back"}
ASSUME Design \in Designs

Flat(p) == 0
Pair(p) == IF p = 2 THEN 1 ELSE 0
Chain(p) == p - 1

VARIABLES
  \* GitHub
  target,    \* the target branch's tree
  gh,        \* each pull request's state
  head,      \* each pull request's version
  onTarget,  \* its base is the target branch, not the branch of the one below
  landTree,  \* the tree of its merge commit
  flight,    \* merge requests sent and not yet done or refused
  \* the database
  line, st, outHead,
  plan,      \* the front group: its entries and heads, the target tree they go onto, and the OK
  intent,    \* the merge about to be asked for, saved first
  stopped,
  owe,       \* a check the target is owed: "now", or "later" if nothing in line gets to test it
  meth,      \* how each pull request is to merge
  check,     \* the check command: in the file, as the user approved it, and as a stopped line shows it
  \* the server's memory
  made,      \* what was combined, before it is saved as the group
  drivers, pc, lo, hi, cur, answer,
  kick,      \* the registry owes the line a runner
  \* people
  mode, seen, removed,
  flaw, acts, outside, pushes, crashes, lost,
  edits, troubles,
  \* ghosts
  agreed,    \* check commands the user approved after seeing them
  good,      \* trees a passing test covered
  ran,       \* trees the check itself ran on and passed
  strange,   \* heads somebody else pushed, as <<pull request, version>>
  okd,       \* what the user said OK to, as <<changes, final tree>>
  left,      \* entries whose take-out was accepted
  surprise,  \* the line merged into a tree nobody tested, and it has neither passed nor been started again
  bad        \* broken rules

github == <<target, gh, head, onTarget, landTree>>
rows == <<line, st, outHead>>
local == <<lo, hi, cur, answer>>
people == <<mode, seen, removed, strange>>
counts == <<flaw, acts, outside, pushes, crashes, lost>>
ghosts == <<good, ran, okd, left, surprise, bad>>
rule == <<check, agreed, edits>>
draft == <<made, troubles>>
vars == <<rule, draft, meth, github, flight, rows, plan, intent, stopped, owe, drivers, pc, local, kick, people, counts, ghosts>>

NoPlan == [phase |-> "none", es |-> <<>>, vs |-> <<>>, ms |-> <<>>, onto |-> {}, c |-> 0, ok |-> FALSE]
NoAsk == [p |-> 0, v |-> 0, m |-> 0, c |-> 0, want |-> {}]
NoToken == <<{}, {}, 0>>
NoCheck == 0
NotShown == -1
Elsewhere == {<<9, 9, 9>>}

Range(s) == {s[i] : i \in 1..Len(s)}
Without(s, D) == LET keep(x) == x \notin D IN SelectSeq(s, keep)
Min(a, b) == IF a < b THEN a ELSE b
Max(a, b) == IF a > b THEN a ELSE b

Items(pl, k) == {<<pl.es[i], pl.vs[i], pl.ms[i]>> : i \in 1..k}
Tree(pl, k) == pl.onto \cup Items(pl, k)
Size == Len(plan.es)
Token(pl) == <<Items(pl, Len(pl.es)), Tree(pl, Len(pl.es)), pl.c>>

(* What a tree does, by the flaw. *)
FlawSet ==
  LET one(k) == IF k \in Flaws THEN {[k |-> k, p |-> p, q |-> 0] : p \in PRs} ELSE {}
      two(k) == IF k \in Flaws THEN {[k |-> k, p |-> p, q |-> q] : p, q \in PRs} ELSE {}
      any(k) == IF k \in Flaws THEN {[k |-> k, p |-> 0, q |-> 0]} ELSE {}
  IN any("none") \cup any("target") \cup one("bad") \cup one("refused")
     \cup any("push") \cup any("remote") \cup one("red") \cup {f \in one("squash") : Base(f.p) # 0}
     \cup {f \in two("pair") \cup two("conflict") : f.p < f.q}
Has(T, p) == \E x \in T : x[1] = p /\ x[2] = 1
Passes(T) ==
  CASE flaw.k = "bad" -> ~Has(T, flaw.p)
    [] flaw.k = "pair" -> ~(Has(T, flaw.p) /\ Has(T, flaw.q))
    [] flaw.k = "target" -> <<0, 1, 0>> \in T
    [] flaw.k = "push" -> <<0, 1, 0>> \notin T
    [] OTHER -> TRUE
Above(q, p) == IF Base(q) = 0 THEN FALSE ELSE Base(q) = p \/ Base(Base(q)) = p
(* One below was squashed, not always the one right below, so p's branch still carries its commits. *)
Unsquashed(T, p, v) == flaw.k = "squash" /\ flaw.p = p /\ v = 1 /\ \E x \in T : Above(p, x[1])
Conflicts(T, p, v) ==
  Unsquashed(T, p, v) \/
  /\ flaw.k = "conflict" /\ v = 1
  /\ \/ p = flaw.p /\ Has(T, flaw.q)
     \/ p = flaw.q /\ Has(T, flaw.p)

(* What a fetch brings as the target. The project's remotes can lead to another repository, whatever
   their names say, so it counts only when it is the commit GitHub names. *)
Fetched == IF flaw.k = "remote" THEN Elsewhere ELSE target
RightRemote == Fetched = target \/ Design = "trust_name"

Stranger(pl) == \E i \in 1..Len(pl.es) : <<pl.es[i], pl.vs[i]>> \in strange
Go == plan.ok \/ (mode = "bypass" /\ (Design = "any_push" \/ ~Stranger(plan)))
(* One of p's own checks at GitHub fails, or none does and one still runs. *)
Red(p) == flaw.k = "red" /\ flaw.p = p
Running(p) == flaw.k = "running" /\ flaw.p = p
InLine == {"wait", "fix", "red"}
Out == {"out", "block", "held"}
Merging(p) == intent.p = p
Stacked(p) == {q \in PRs : st[q] \in InLine /\ Above(q, p) /\ ~Merging(q)}
BaseFine(p) == IF Base(p) = 0 THEN TRUE ELSE gh[Base(p)] = "merged" \/ st[Base(p)] \in InLine
InOrder(s) == \A i, j \in 1..Len(s) : Above(s[j], s[i]) => i < j

(* p leaves the line as `to`. What is stacked on it leaves too: for good when a person took p out,
   else held until p is back. *)
Leave(p, to) ==
  LET deps == Stacked(p)
      theirs == IF to = "none" THEN "none" ELSE "held" IN
  /\ line' = Without(line, {p} \cup deps)
  /\ st' = [q \in PRs |-> IF q = p THEN to ELSE IF q \in deps THEN theirs ELSE st[q]]
  /\ outHead' = [outHead EXCEPT ![p] = IF to \in {"out", "block"} THEN head[p] ELSE 0]
(* A group is void as soon as anything in it leaves; void_named looks only at the entry named. *)
VoidIf(p) ==
  LET gone == {p} \cup (IF Design = "void_named" THEN {} ELSE Stacked(p)) IN
  plan' = IF gone \cap Range(plan.es) # {} THEN NoPlan ELSE plan

(* The entries that can be tested now. One that needs its branch brought up to date, or whose own
   checks fail, keeps its place, and it and what is stacked on it are passed over. *)
Ready == LET ok(p) == st[p] = "wait" /\ ~\E q \in PRs : Above(p, q) /\ st[q] \in {"fix", "red"}
         IN SelectSeq(line, ok)
FirstFree == Len(line) + 1 - Len(SelectSeq(line, LAMBDA p : \A i \in 1..Size :
               \E a, b \in 1..Len(line) : line[a] = plan.es[i] /\ line[b] = p /\ a < b))

Broke(name, when) == IF when THEN {name} ELSE {}

(* The command a check runs, and whether it may: the file holds what the user approved. *)
Command == IF Design = "trust_file" THEN check.file ELSE check.approved
CheckFine == check.file = check.approved \/ Design = "trust_file"
Current(pl) == pl.c = Command \/ Design = "old_check"
(* What a check says counts only while its command is the one the user approves. A save in the app
   can't get between that look and what is saved because of it. *)
Counts(pl) == CheckFine /\ Current(pl)
Good(T, c) == c = NoCheck \/ Passes(T)
RanOn(T, c) == IF c = NoCheck THEN {} ELSE {T}
Unseen(c) == Broke("unseen", c # NoCheck /\ c \notin agreed)

Init ==
  /\ target = {} /\ gh = [p \in PRs |-> "open"] /\ head = [p \in PRs |-> 1]
  /\ onTarget = [p \in PRs |-> Base(p) = 0]
  /\ landTree = [p \in PRs |-> {}] /\ flight = {}
  /\ line = <<>> /\ st = [p \in PRs |-> "none"] /\ outHead = [p \in PRs |-> 0]
  /\ plan = NoPlan /\ intent = NoAsk /\ stopped = FALSE /\ owe = "none"
  /\ drivers = {} /\ pc = "off" /\ lo = -1 /\ hi = 0 /\ cur = NoAsk /\ answer = "none"
  /\ kick = FALSE
  /\ meth = [p \in PRs |-> 1] /\ made = NoPlan /\ edits = 0 /\ troubles = 0
  /\ check \in {[file |-> 1, approved |-> c, shown |-> NotShown] : c \in IF MaxEdits > 0 THEN {NoCheck, 1} ELSE {1}}
  /\ agreed = {check.approved}
  /\ mode \in Modes /\ seen = NoToken /\ removed = FALSE
  /\ flaw \in FlawSet
  /\ acts = 0 /\ outside = 0 /\ pushes = 0 /\ crashes = 0 /\ lost = 0
  /\ good = {} /\ ran = {} /\ strange = {} /\ okd = {} /\ left = {} /\ surprise = FALSE /\ bad = {}

-----------------------------------------------------------------------------
(* The runner *)

(* The registry starts one when it owes the line one and none runs. The first server to take the
   checkout's lock file is the only one that drives; no_lock lets a second in. A test cut off by a
   crash starts over, and a merge cut off is settled before anything else. *)
Start ==
  /\ kick /\ drivers = {}
  /\ drivers' = {1} /\ kick' = FALSE
  /\ pc' = IF intent = NoAsk THEN "top" ELSE "settle"
  /\ plan' = IF plan.phase = "test" THEN NoPlan ELSE plan
  /\ UNCHANGED <<rule, draft, meth, github, flight, rows, intent, stopped, owe, local, people, counts, ghosts>>

SecondServer ==
  /\ Design = "no_lock" /\ drivers = {1}
  /\ drivers' = {1, 2}
  /\ UNCHANGED <<rule, draft, meth, github, flight, rows, plan, intent, stopped, owe, pc, local, kick, people, counts, ghosts>>

Gone(p) == st[p] \in InLine /\ gh[p] # "open"
AnyGone == \E p \in PRs : Gone(p)

(* Somebody merged or closed it at GitHub. *)
TopGone ==
  /\ pc = "top" /\ AnyGone
  /\ LET p == CHOOSE x \in PRs : Gone(x) IN
     /\ IF gh[p] = "merged"
        THEN /\ line' = Without(line, {p}) /\ st' = [st EXCEPT ![p] = "gone"]
             /\ UNCHANGED outHead
        ELSE Leave(p, "gone")
     /\ VoidIf(p)
  /\ UNCHANGED <<rule, draft, meth, github, flight, intent, stopped, owe, drivers, pc, local, kick, people, counts, ghosts>>

(* Every look reads the entries' own checks, also while a group is tested. One that fails is held in
   place, and a group it is in is void. pass_red goes on as if they passed. *)
AnyRed == \E p \in PRs : st[p] = "wait" /\ Red(p) /\ Design # "pass_red"
TopRed ==
  /\ pc \in {"top", "test"} /\ ~AnyGone /\ AnyRed
  /\ LET p == CHOOSE x \in PRs : st[x] = "wait" /\ Red(x) IN
     /\ st' = [st EXCEPT ![p] = "red"]
     /\ plan' = IF p \in Range(plan.es) THEN NoPlan ELSE plan
  /\ UNCHANGED <<rule, draft, meth, github, flight, line, outHead, intent, stopped, owe, drivers, pc, local, kick, people,
                 counts, ghosts>>

Fresh ==
  /\ Fetched = plan.onto
  /\ \A i \in 1..Size : gh[plan.es[i]] = "open" /\ head[plan.es[i]] = plan.vs[i]

TopStale ==
  /\ pc = "top" /\ ~AnyGone /\ plan.phase = "ready" /\ RightRemote /\ ~Fresh /\ Design # "no_look"
  /\ plan' = NoPlan
  /\ UNCHANGED <<rule, draft, meth, github, flight, rows, intent, stopped, owe, drivers, pc, local, kick, people, counts, ghosts>>

(* Combine the front of the line with the target. The first entry that doesn't combine goes out.
   One that conflicts only because the entry below it is squashed isn't at fault: the group ends
   before it, and once the one below has merged it keeps its place until its branch is brought up
   to date. *)
TopCombine ==
  /\ pc = "top" /\ ~AnyGone /\ ~AnyRed /\ ~stopped /\ RightRemote /\ CheckFine /\ owe # "now" /\ plan.phase = "none" /\ Ready # <<>>
  /\ LET k == Min(MaxGroup, Len(Ready)) IN
     made' = [phase |-> "test", es |-> SubSeq(Ready, 1, k), vs |-> [i \in 1..k |-> head[Ready[i]]],
              ms |-> [i \in 1..k |-> meth[Ready[i]]], onto |-> Fetched, c |-> Command, ok |-> FALSE]
  /\ pc' = "begin"
  /\ UNCHANGED <<rule, troubles, meth, github, flight, rows, plan, intent, stopped, owe, drivers, local, kick,
                 people, counts, ghosts>>

(* Combining takes a while, and the line can change meanwhile. The outcome is saved in one
   transaction, and only if the first n are still the front of the line, to be merged the same way. *)
SameFront(n) == /\ Len(Ready) >= n /\ SubSeq(Ready, 1, n) = SubSeq(made.es, 1, n)
                /\ \A i \in 1..n : meth[made.es[i]] = made.ms[i]
Still(n) ==
  IF Design \in {"begin_blind", "late_method"}
  THEN LET mine(p) == p \in Range(SubSeq(made.es, 1, n)) IN SelectSeq(Ready, mine) = SubSeq(made.es, 1, n)
  ELSE SameFront(n)
Begin ==
  /\ pc = "begin" /\ made' = NoPlan
  /\ LET k == Len(made.es)
         upTo(n) == [made EXCEPT !.es = SubSeq(@, 1, n), !.vs = SubSeq(@, 1, n), !.ms = SubSeq(@, 1, n)]
         clash == {i \in 1..k : Conflicts(Tree(made, i - 1), made.es[i], made.vs[i])}
         first == CHOOSE i \in clash : \A j \in clash : i <= j
         p == made.es[first]
         no == pc' = "top" /\ UNCHANGED <<rows, plan, lo, hi, bad>>
         test(n) == IF ~Still(n) THEN no
                    ELSE /\ plan' = upTo(n) /\ pc' = "test" /\ lo' = -1 /\ hi' = n + 1
                         /\ bad' = bad \cup Broke("front", ~SameFront(n))
                         /\ UNCHANGED rows
     IN IF clash = {} THEN test(k)
        ELSE IF Unsquashed(Tree(made, first - 1), p, made.vs[first]) /\ gh[Base(p)] # "merged"
        THEN test(first - 1)
        ELSE IF ~Still(first) THEN no
        ELSE /\ pc' = "top" /\ UNCHANGED <<plan, lo, hi, bad>>
             /\ IF ~Unsquashed(Tree(made, first - 1), p, made.vs[first])
                THEN Leave(p, "out")
                ELSE /\ st' = [st EXCEPT ![p] = "fix"] /\ outHead' = [outHead EXCEPT ![p] = made.vs[first]]
                     /\ UNCHANGED line
  /\ UNCHANGED <<rule, troubles, meth, github, flight, intent, stopped, owe, drivers, cur, answer, kick, people,
                 counts, good, ran, okd, left, surprise>>

(* The settings file holds another command than the one the user approved, or none: the line stops
   and shows it. It goes on by itself once the two are the same again. *)
CheckChanged ==
  /\ pc \in {"top", "test"} /\ ~stopped /\ ~CheckFine
  /\ plan.phase # "none" \/ owe # "none" \/ Ready # <<>>
  /\ stopped' = TRUE /\ plan' = NoPlan /\ check' = [check EXCEPT !.shown = check.file]
  /\ UNCHANGED <<agreed, edits, draft, meth, github, flight, rows, intent, owe, drivers, pc, local, kick, people,
                 counts, ghosts>>
CheckSettled ==
  /\ pc = "top" /\ stopped /\ check.shown # NotShown /\ check.file = check.approved
  /\ stopped' = FALSE /\ check' = [check EXCEPT !.shown = NotShown]
  /\ UNCHANGED <<agreed, edits, draft, meth, github, flight, rows, plan, intent, owe, drivers, pc, local, kick,
                 people, counts, ghosts>>
(* The file changed again while the line shows a command: it shows the new one. *)
CheckShown ==
  /\ pc = "top" /\ stopped /\ check.shown # NotShown /\ ~CheckFine /\ check.file # check.shown
  /\ check' = [check EXCEPT !.shown = check.file]
  /\ UNCHANGED <<agreed, edits, draft, meth, github, flight, rows, plan, intent, stopped, owe, drivers, pc, local,
                 kick, people, counts, ghosts>>
TopOldCheck ==
  /\ pc = "top" /\ plan.phase = "ready" /\ CheckFine /\ ~Current(plan)
  /\ plan' = NoPlan
  /\ UNCHANGED <<rule, draft, meth, github, flight, rows, intent, stopped, owe, drivers, pc, local, kick, people,
                 counts, ghosts>>

(* Run the check on the target itself: at once when a merge gave a tree nobody tested, and when a
   group was cut short and nothing left in line would test what it merged. A target that fails
   stops the line and is checked again when a person starts it. A verdict of a command that was
   replaced while it ran counts for nothing: the target is still owed its check. *)
TopTarget ==
  /\ pc = "top" /\ ~AnyGone /\ ~AnyRed /\ ~stopped /\ RightRemote /\ CheckFine /\ plan.phase = "none"
  /\ owe = "now" \/ (owe = "later" /\ Ready = <<>> /\ Design # "no_last_run")
  /\ pc' = "target" /\ made' = [NoPlan EXCEPT !.onto = Fetched, !.c = Command]
  /\ bad' = bad \cup Unseen(Command)
  /\ UNCHANGED <<rule, troubles, meth, github, flight, rows, plan, intent, stopped, owe, drivers, local, kick, people,
                 counts, good, ran, okd, left, surprise>>
TargetChecked ==
  /\ pc = "target" /\ pc' = "top" /\ made' = NoPlan
  /\ IF ~Counts(made) /\ Design # "stale_target"
     THEN UNCHANGED <<stopped, owe, good, ran, surprise, bad>>
     ELSE IF Good(made.onto, made.c)
     THEN /\ owe' = "none" /\ good' = good \cup {made.onto} /\ ran' = ran \cup RanOn(made.onto, made.c)
          /\ surprise' = FALSE /\ UNCHANGED stopped
          /\ bad' = bad \cup Broke("check", owe # "none" /\ (made.c # check.approved \/ check.file # check.approved))
     ELSE stopped' = TRUE /\ UNCHANGED <<owe, good, ran, surprise, bad>>
  /\ UNCHANGED <<rule, troubles, meth, github, flight, rows, plan, intent, drivers, local, kick, people, counts, okd,
                 left>>

(* The entries 1..lo passed together and 1..hi failed: test the group, then halve. The bare
   target is tested only when the first entry is the one left. *)
Probe == IF hi = Size + 1 THEN Size ELSE IF hi = 1 THEN 0 ELSE Max(1, (Max(lo, 0) + hi) \div 2)
Found == IF Design = "blame_last" THEN hi = Size ELSE hi = lo + 1

TestStep ==
  /\ pc = "test" /\ plan.phase = "test" /\ Counts(plan) /\ ~Found
  /\ bad' = bad \cup Unseen(plan.c)
  /\ IF Good(Tree(plan, Probe), plan.c)
     THEN /\ good' = good \cup {Tree(plan, k) : k \in 1..Probe}
          /\ ran' = ran \cup RanOn(Tree(plan, Probe), plan.c)
          /\ lo' = Probe /\ hi' = hi
          /\ IF Probe = Size
             THEN plan' = [plan EXCEPT !.phase = "ready"] /\ pc' = "top"
             ELSE UNCHANGED <<plan, pc>>
     ELSE hi' = Probe /\ UNCHANGED <<good, ran, lo, plan, pc>>
  /\ UNCHANGED <<rule, draft, meth, github, flight, rows, intent, stopped, owe, drivers, cur, answer, kick, people, counts,
                 okd, left, surprise>>

(* The entry at hi goes out; the ones before it have just passed and are ready. With nothing left
   to blame but the target, the line stops. *)
Blame ==
  /\ pc = "test" /\ plan.phase = "test" /\ Counts(plan) /\ Found
  /\ pc' = "top"
  /\ IF hi = 0
     THEN plan' = NoPlan /\ stopped' = TRUE /\ UNCHANGED <<rows, bad>>
     ELSE LET p == plan.es[hi] IN
          /\ Leave(p, "out")
          /\ plan' = IF lo < 1 THEN NoPlan
                     ELSE [plan EXCEPT !.phase = "ready", !.es = SubSeq(@, 1, lo), !.vs = SubSeq(@, 1, lo),
                                        !.ms = SubSeq(@, 1, lo)]
          /\ bad' = bad \cup Broke("unfair", Passes(Tree(plan, hi)) \/ ~Passes(Tree(plan, hi - 1)))
          /\ UNCHANGED stopped
  /\ UNCHANGED <<rule, draft, meth, github, flight, intent, owe, drivers, local, kick, people, counts, good, ran, okd, left, surprise>>

TestCancelled ==
  /\ pc = "test" /\ (plan.phase # "test" \/ ~Counts(plan))
  /\ pc' = "top" /\ plan' = IF plan.phase = "test" THEN NoPlan ELSE plan
  /\ UNCHANGED <<rule, draft, meth, github, flight, rows, intent, stopped, owe, drivers, local, kick, people, counts, ghosts>>

(* Something that passes, such as a full disk, ends the test and blames nobody: it starts over. *)
TestTrouble ==
  /\ pc = "test" /\ plan.phase = "test" /\ troubles < MaxTroubles
  /\ troubles' = troubles + 1 /\ pc' = "top"
  /\ plan' = IF Design = "stuck_test" THEN plan ELSE NoPlan
  /\ UNCHANGED <<rule, made, meth, github, flight, rows, intent, stopped, owe, drivers, local, kick, people,
                 counts, ghosts>>

(* The last look: fetch the target and read the heads. A stacked entry whose base has merged is
   moved onto the target first (gh pr edit --base). *)
TopGo ==
  /\ pc = "top" /\ ~AnyGone /\ ~AnyRed /\ ~stopped /\ RightRemote /\ CheckFine /\ plan.phase = "ready" /\ Current(plan) /\ Go
  /\ Fresh \/ Design = "no_look"
  /\ LET p == plan.es[1] IN
     IF ~onTarget[p] /\ gh[Base(p)] = "merged" /\ Design # "no_retarget"
     THEN onTarget' = [onTarget EXCEPT ![p] = TRUE] /\ UNCHANGED <<pc, cur>>
     ELSE /\ cur' = [p |-> p, v |-> plan.vs[1], c |-> plan.c, want |-> Tree(plan, 1),
                      m |-> IF Design = "late_method" THEN meth[p] ELSE plan.ms[1]]
          /\ pc' = "save" /\ UNCHANGED onTarget
  /\ UNCHANGED <<rule, draft, meth, target, gh, head, landTree, flight, rows, plan, intent, stopped, owe, drivers, lo, hi,
                 answer, kick, people, counts, ghosts>>

Covered == \E o \in okd : Items(plan, Size) \subseteq o[1] /\ Tree(plan, Size) = o[2] /\ plan.c = o[3]

(* One transaction: the group still stands and may go, so save what is about to be asked. The check
   is read again with it; check_apart goes by the last look. *)
Save ==
  /\ pc = "save"
  /\ IF Design # "save_blind" /\ (plan.phase # "ready" \/ ~Go \/ (~Counts(plan) /\ Design # "check_apart"))
     THEN pc' = "top" /\ cur' = NoAsk /\ UNCHANGED <<intent, bad>>
     ELSE /\ intent' = cur /\ pc' = "ask" /\ cur' = NoAsk
          /\ bad' = bad \cup Broke("noOk", (mode # "bypass" \/ Stranger(plan)) /\ plan.phase = "ready" /\ ~Covered)
                        \cup Broke("check", cur.c # check.approved \/ check.file # check.approved)
                        \cup Broke("chosen", cur.m # meth[cur.p])
  /\ UNCHANGED <<rule, draft, meth, github, flight, rows, plan, stopped, owe, drivers, lo, hi, answer, kick, people, counts,
                 good, ran, okd, left, surprise>>

Ask ==
  /\ pc = "ask"
  /\ LET p == intent.p IN
     /\ flight' = flight \cup {<<p, intent.v, intent.m>>}
     /\ bad' = bad \cup Broke("repeat", \E f \in flight : f[1] = p)
                   \cup Broke("early", Base(p) # 0 /\ gh[Base(p)] # "merged")
                   \cup Broke("after", surprise)
                   \cup Broke("left", p \in left)
                   \cup Broke("red", Red(p))
  /\ pc' = "settle" /\ answer' = "none"
  /\ UNCHANGED <<rule, draft, meth, github, rows, plan, intent, stopped, owe, drivers, lo, hi, cur, kick, people, counts,
                 good, ran, okd, left, surprise>>

(* Read the pull request at GitHub once no request of ours can still land: gh has ended, or after
   a crash the gh left behind was killed. It is the only thing that says merged; gh's answer never
   is. Then check the merge commit's tree. *)
Settle ==
  /\ pc = "settle"
  /\ flight = {} \/ (Design = "no_settle" /\ answer = "none")
  /\ pc' = "top" /\ intent' = NoAsk /\ answer' = "none"
  /\ LET p == intent.p IN
     IF gh[p] = "merged"
     THEN /\ line' = Without(line, {p}) /\ st' = [st EXCEPT ![p] = "done"] /\ UNCHANGED outHead
          /\ IF landTree[p] = intent.want \/ Design = "no_verify"
             THEN /\ plan' = IF plan.phase = "ready" /\ plan.es[1] = p /\ Size > 1
                             THEN [plan EXCEPT !.es = Tail(@), !.vs = Tail(@), !.ms = Tail(@), !.onto = intent.want]
                             ELSE NoPlan
                  /\ owe' = IF intent.c = NoCheck \/ landTree[p] \in ran THEN "none" ELSE "later"
             ELSE plan' = NoPlan /\ owe' = IF intent.c = NoCheck THEN "none" ELSE "now"
     ELSE IF answer = "refused" /\ gh[p] = "open" /\ head[p] = intent.v /\ st[p] = "wait"
     THEN Leave(p, "block") /\ plan' = NoPlan /\ UNCHANGED owe
     ELSE UNCHANGED <<rows, plan, owe>>
  /\ UNCHANGED <<rule, draft, meth, github, flight, stopped, drivers, lo, hi, cur, kick, people, counts, ghosts>>

(* An empty line needs no runner. It reads the line, then lets go under the registry's lock,
   which tells it about an entry that joined in between. *)
Leaving ==
  /\ pc = "top" /\ line = <<>>
  /\ owe = "none" \/ stopped \/ Design = "no_last_run"
  /\ pc' = "leaving"
  /\ UNCHANGED <<rule, draft, meth, github, flight, rows, plan, intent, stopped, owe, drivers, local, kick, people, counts, ghosts>>
Exit ==
  /\ pc = "leaving" /\ kick' = FALSE
  /\ IF kick /\ Design # "lost_wake"
     THEN pc' = "top" /\ UNCHANGED drivers
     ELSE pc' = "off" /\ drivers' = {}
  /\ UNCHANGED <<rule, draft, meth, github, flight, rows, plan, intent, stopped, owe, local, people, counts, ghosts>>

Runner == TopGone \/ TopRed \/ TopStale \/ TopCombine \/ Begin \/ CheckChanged \/ CheckSettled \/ CheckShown \/ TopOldCheck
          \/ TopTarget \/ TargetChecked \/ TestStep \/ TestTrouble \/ Blame \/ TestCancelled \/ TopGo \/ Save
          \/ Ask \/ Settle \/ Leaving \/ Exit

(* The server dies at any point and comes back. What it asked GitHub for goes on. *)
Crash ==
  /\ crashes < MaxCrashes /\ drivers # {}
  /\ crashes' = crashes + 1
  /\ drivers' = {} /\ pc' = "off" /\ lo' = -1 /\ hi' = 0 /\ cur' = NoAsk /\ answer' = "none"
  /\ kick' = TRUE /\ made' = NoPlan
  /\ UNCHANGED <<rule, troubles, meth, github, flight, rows, plan, intent, stopped, owe, people, flaw, acts, outside, pushes,
                 lost, ghosts>>

-----------------------------------------------------------------------------
(* The watcher. What is out rejoins at the back: a failed or conflicting entry once its head has
   changed, one GitHub refused also once the reason is gone, a held one once the entry below is
   back. One that kept its place waits there again once its head has changed, or its checks have all ended and
   none failed; early_back doesn't wait for one that runs again. *)
Refused(p) == flaw.k = "refused" /\ flaw.p = p
Moved(p) == head[p] # outHead[p]
Rejoins(p) == gh[p] = "open" /\ CASE st[p] \in {"out", "fix"} -> Moved(p)
                                    [] st[p] = "block" -> Moved(p) \/ ~Refused(p)
                                    [] st[p] = "held" -> BaseFine(p)
                                    [] st[p] = "red" -> ~Red(p) /\ (~Running(p) \/ Design = "early_back")
                                    [] OTHER -> FALSE
WatchBack(p) ==
  /\ Rejoins(p) /\ (Design = "no_unblock" /\ st[p] = "block" => Moved(p))
  /\ ~(Design = "stay_red" /\ st[p] = "red")
  /\ outHead' = [outHead EXCEPT ![p] = 0]
  /\ IF st[p] \in {"fix", "red"} THEN st' = [st EXCEPT ![p] = "wait"] /\ UNCHANGED <<line, kick>>
     ELSE IF BaseFine(p)
     THEN line' = Append(line, p) /\ st' = [st EXCEPT ![p] = "wait"] /\ kick' = TRUE
     ELSE st' = [st EXCEPT ![p] = "held"] /\ UNCHANGED <<line, kick>>
  /\ UNCHANGED <<rule, draft, meth, github, flight, plan, intent, stopped, owe, drivers, pc, local, people, counts, ghosts>>
WatchGone(p) ==
  /\ st[p] \in Out /\ gh[p] # "open"
  /\ st' = [st EXCEPT ![p] = "gone"] /\ outHead' = [outHead EXCEPT ![p] = 0]
  /\ UNCHANGED <<rule, draft, meth, github, flight, line, plan, intent, stopped, owe, drivers, pc, local, kick, people, counts, ghosts>>
Watch(p) == WatchBack(p) \/ WatchGone(p)

-----------------------------------------------------------------------------
(* GitHub *)
CanLand(p, v) ==
  /\ gh[p] = "open" /\ (head[p] = v \/ Design = "no_pin")
  /\ ~Refused(p) /\ ~Conflicts(target, p, head[p])

Land(f) ==
  LET p == f[1]
      after == IF onTarget[p] THEN target \cup {<<p, head[p], f[3]>>} ELSE Elsewhere
      untested == after \notin good
  IN
  /\ f \in flight /\ CanLand(p, f[2])
  /\ flight' = flight \ {f}
  /\ gh' = [gh EXCEPT ![p] = "merged"]
  /\ target' = IF onTarget[p] THEN after ELSE target
  /\ landTree' = [landTree EXCEPT ![p] = after]
  /\ surprise' = (surprise \/ untested)
  /\ bad' = bad \cup Broke("untested", untested)
  /\ UNCHANGED <<rule, draft, meth, head, onTarget, rows, plan, intent, stopped, owe, drivers, pc, local, kick, people, counts,
                 good, ran, okd, left>>
Refuse(f) ==
  /\ f \in flight /\ ~CanLand(f[1], f[2])
  /\ flight' = flight \ {f}
  /\ answer' = IF pc = "settle" /\ intent.p = f[1] THEN "refused" ELSE answer
  /\ UNCHANGED <<rule, draft, meth, github, rows, plan, intent, stopped, owe, drivers, pc, lo, hi, cur, kick, people, counts, ghosts>>
Lose(f) ==
  /\ f \in flight /\ lost < MaxLost
  /\ flight' = flight \ {f} /\ lost' = lost + 1
  /\ UNCHANGED <<rule, draft, meth, github, rows, plan, intent, stopped, owe, drivers, pc, local, kick, people, flaw, acts,
                 outside, pushes, crashes, ghosts>>
GitHub == \E f \in flight : Land(f) \/ Refuse(f) \/ Lose(f)

(* gh can pin a pull request's head and not the target, so a target that moves in this window is
   out of the runner's hands. RacePush opens the window. *)
Window == flight # {} \/ pc \in {"save", "ask"}
Outside == outside < MaxOutside /\ outside' = outside + 1

PushTarget ==
  /\ Outside /\ (RacePush \/ ~Window)
  /\ target' = target \cup {<<0, outside + 1, 0>>}
  /\ UNCHANGED <<rule, draft, meth, gh, head, onTarget, landTree, flight, rows, plan, intent, stopped, owe, drivers, pc, local,
                 kick, people, flaw, acts, pushes, crashes, lost, ghosts>>
MergeByHand(p) ==
  /\ Outside /\ (RacePush \/ ~Window)
  /\ gh[p] = "open" /\ onTarget[p] /\ ~Conflicts(target, p, head[p])
  /\ target' = target \cup {<<p, head[p], 1>>}
  /\ gh' = [gh EXCEPT ![p] = "merged"] /\ landTree' = [landTree EXCEPT ![p] = target']
  /\ UNCHANGED <<rule, draft, meth, head, onTarget, flight, rows, plan, intent, stopped, owe, drivers, pc, local, kick, people,
                 flaw, acts, pushes, crashes, lost, ghosts>>
Close(p) ==
  /\ Outside /\ gh[p] = "open"
  /\ gh' = [gh EXCEPT ![p] = "closed"]
  /\ UNCHANGED <<rule, draft, meth, target, head, onTarget, landTree, flight, rows, plan, intent, stopped, owe, drivers, pc,
                 local, kick, people, flaw, acts, pushes, crashes, lost, ghosts>>
(* A push starts the pull request's own checks over. *)
PushHead(p) ==
  /\ pushes < MaxPushes /\ gh[p] = "open"
  /\ pushes' = pushes + 1 /\ head' = [head EXCEPT ![p] = @ + 1]
  /\ \/ UNCHANGED strange
     \/ Strangers /\ strange' = strange \cup {<<p, head[p] + 1>>}
  /\ flaw' = IF "red" \in Flaws /\ (flaw.k = "none" \/ Red(p)) THEN [k |-> "running", p |-> p, q |-> 0] ELSE flaw
  /\ UNCHANGED <<rule, draft, meth, target, gh, onTarget, landTree, flight, rows, plan, intent, stopped, owe, drivers, pc,
                 local, kick, mode, seen, removed, acts, outside, crashes, lost, ghosts>>

(* A pull request's own check fails after all. Nothing pins the checks, as nothing pins the target. *)
TurnsRed(p) ==
  /\ "red" \in Flaws /\ Outside /\ ~Window /\ flaw.k = "none" /\ gh[p] = "open"
  /\ flaw' = [k |-> "red", p |-> p, q |-> 0]
  /\ UNCHANGED <<rule, draft, meth, github, flight, rows, plan, intent, stopped, owe, drivers, pc, local, kick, people,
                 acts, pushes, crashes, lost, ghosts>>
Rerun(p) ==
  /\ Outside /\ Red(p) /\ gh[p] = "open" /\ flaw' = [flaw EXCEPT !.k = "running"]
  /\ UNCHANGED <<rule, draft, meth, github, flight, rows, plan, intent, stopped, owe, drivers, pc, local, kick, people,
                 acts, pushes, crashes, lost, ghosts>>
(* They end, or run for ever. *)
ChecksEnd(p) ==
  /\ Running(p)
  /\ \/ flaw' = [k |-> "none", p |-> 0, q |-> 0]
     \/ ~Window /\ flaw' = [flaw EXCEPT !.k = "red"]
  /\ UNCHANGED <<rule, draft, meth, github, flight, rows, plan, intent, stopped, owe, drivers, pc, local, kick, people,
                 acts, outside, pushes, crashes, lost, ghosts>>
(* The review came in, the branch's rule changed, or a remote leads to the repository again. *)
ReasonGone ==
  /\ Outside /\ flaw.k \in {"refused", "remote"} /\ flaw' = [k |-> "none", p |-> 0, q |-> 0]
  /\ UNCHANGED <<rule, draft, meth, github, flight, rows, plan, intent, stopped, owe, drivers, pc, local, kick, people,
                 acts, pushes, crashes, lost, ghosts>>

-----------------------------------------------------------------------------
(* People: every one is one RPC and one transaction, and the server refuses the rest. *)
Insert(s, i, p) == SubSeq(s, 1, i - 1) \o <<p>> \o SubSeq(s, i, Len(s))
Join(p, i) ==
  /\ st[p] = "none" /\ gh[p] = "open" /\ BaseFine(p) /\ ~removed
  /\ i \in FirstFree..(Len(line) + 1)
  /\ i <= Len(line) => MaxActs > 0
  /\ InOrder(Insert(line, i, p))
  /\ line' = Insert(line, i, p) /\ st' = [st EXCEPT ![p] = "wait"] /\ kick' = TRUE
  /\ left' = left \ {p}
  /\ UNCHANGED <<rule, draft, meth, github, flight, outHead, plan, intent, stopped, owe, drivers, pc, local, people, counts,
                 good, ran, okd, surprise, bad>>

Act == acts < MaxActs /\ acts' = acts + 1
TakeOut(p) ==
  /\ Act /\ st[p] \in InLine \cup Out /\ ~Merging(p)
  /\ Leave(p, "none") /\ VoidIf(p) /\ left' = left \cup {p} \cup Stacked(p)
  /\ UNCHANGED <<rule, draft, meth, github, flight, intent, stopped, owe, drivers, pc, local, kick, people, flaw, outside,
                 pushes, crashes, lost, good, ran, okd, surprise, bad>>
(* Archiving the workstream, or changing or detaching its pull request. Neither waits: an entry
   whose merge was asked for is settled as any other. *)
Archive(p) ==
  /\ Act /\ st[p] \in InLine \cup Out
  /\ IF Merging(p) THEN UNCHANGED <<rows, plan>> ELSE Leave(p, "gone") /\ VoidIf(p)
  /\ UNCHANGED <<rule, draft, meth, github, flight, intent, stopped, owe, drivers, pc, local, kick, people, flaw, outside,
                 pushes, crashes, lost, ghosts>>
Move(p, i) ==
  /\ Act /\ st[p] \in InLine /\ p \notin Range(plan.es) /\ ~Merging(p)
  /\ i \in FirstFree..Len(line) /\ line[i] # p
  /\ LET moved == Insert(Without(line, {p}), i, p) IN
     /\ InOrder(moved) \/ Design = "free_order"
     /\ line' = moved
  /\ UNCHANGED <<rule, draft, meth, github, flight, st, outHead, plan, intent, stopped, owe, drivers, pc, local, kick, people,
                 flaw, outside, pushes, crashes, lost, ghosts>>
ChangeMode ==
  /\ Act /\ mode' \in Modes \ {mode}
  /\ UNCHANGED <<rule, draft, meth, github, flight, rows, plan, intent, stopped, owe, drivers, pc, local, kick, seen, removed,
                 strange,                  flaw, outside, pushes, crashes, lost, ghosts>>
(* Lining it up again with another method. *)
ChangeMethod(p) ==
  /\ Methods /\ Act /\ st[p] \in InLine /\ ~Merging(p)
  /\ meth' = [meth EXCEPT ![p] = 3 - @]
  /\ plan' = IF p \in Range(plan.es) /\ Design # "keep_group" THEN NoPlan ELSE plan
  /\ UNCHANGED <<rule, draft, github, flight, rows, intent, stopped, owe, drivers, pc, local, kick, people, flaw,
                 outside, pushes, crashes, lost, ghosts>>

(* An agent's edit or a merged pull request changes the file; the user saves it in the settings. *)
EditCheck ==
  /\ edits < MaxEdits /\ edits' = edits + 1
  /\ \E c \in 0..2 : c # check.file /\ check' = [check EXCEPT !.file = c]
  /\ UNCHANGED <<agreed, draft, meth, github, flight, rows, plan, intent, stopped, owe, drivers, pc, local, kick,
                 people, counts, ghosts>>
SaveCheck ==
  /\ MaxEdits > 0 /\ Act
  /\ \E c \in 0..2 : /\ c # check.approved
                     /\ check' = [check EXCEPT !.file = c, !.approved = c] /\ agreed' = agreed \cup {c}
  /\ UNCHANGED <<edits, draft, meth, github, flight, rows, plan, intent, stopped, owe, drivers, pc, local, kick,
                 people, flaw, outside, pushes, crashes, lost, ghosts>>

(* Starting again approves the command the line showed, and no other, and only while the file holds it. *)
StartAgain ==
  /\ check.shown \in {NotShown, check.file} \/ Design = "resume_any"
  /\ IF check.shown = NotShown THEN UNCHANGED <<check, agreed>>
     ELSE /\ agreed' = agreed \cup {check.shown}
          /\ check' = [check EXCEPT !.shown = NotShown,
                                    !.approved = IF Design = "resume_any" THEN check.file ELSE check.shown]
  /\ Act /\ stopped /\ stopped' = FALSE /\ surprise' = FALSE /\ kick' = TRUE
  /\ UNCHANGED <<edits, draft, meth, github, flight, rows, plan, intent, owe, drivers, pc, local, people, flaw, outside, pushes,
                 crashes, lost, good, ran, okd, left, bad>>
(* The Lead starts it again, in bypass only and never with another command in the file, so it approves
   none. A target it left untested still has to pass first: only the user's start waives that. *)
LeadStarts ==
  /\ mode = "bypass" /\ (check.file = check.approved \/ Design = "lead_approves")
  /\ check' = [check EXCEPT !.shown = NotShown,
                            !.approved = IF Design = "lead_approves" THEN check.file ELSE @]
  /\ Act /\ stopped /\ stopped' = FALSE /\ kick' = TRUE
  /\ UNCHANGED <<agreed, edits, draft, meth, github, flight, rows, plan, intent, owe, drivers, pc, local, people, flaw,
                 outside, pushes, crashes, lost, ghosts>>
RemoveProject ==
  /\ Act /\ intent = NoAsk /\ ~removed /\ removed' = TRUE
  /\ line' = <<>> /\ st' = [p \in PRs |-> "gone"] /\ outHead' = [p \in PRs |-> 0]
  /\ plan' = NoPlan /\ stopped' = FALSE /\ owe' = "none"
  /\ UNCHANGED <<rule, draft, meth, github, flight, intent, drivers, pc, local, kick, mode, seen, strange, flaw, outside, pushes,
                 crashes, lost, ghosts>>

(* The user reads the group, and their OK names what they read. *)
See ==
  /\ plan.phase = "ready" /\ ~Go /\ seen' = Token(plan) /\ seen' # seen
  /\ UNCHANGED <<rule, draft, meth, github, flight, rows, plan, intent, stopped, owe, drivers, pc, local, kick, mode, removed,
                 strange, counts, ghosts>>
Approve ==
  /\ seen # NoToken /\ plan.phase = "ready" /\ ~plan.ok
  /\ Token(plan) = seen \/ Design = "blind_ok"
  /\ plan' = [plan EXCEPT !.ok = TRUE] /\ okd' = okd \cup {seen} /\ seen' = NoToken
  /\ UNCHANGED <<rule, draft, meth, github, flight, rows, intent, stopped, owe, drivers, pc, local, kick, mode, removed, strange,
                 counts,                  good, ran, left, surprise, bad>>

World ==
  \/ PushTarget \/ ReasonGone \/ EditCheck \/ SaveCheck \/ ChangeMode \/ StartAgain \/ LeadStarts \/ RemoveProject \/ See \/ Approve \/ Crash \/ SecondServer
  \/ \E p \in PRs : TurnsRed(p) \/ Rerun(p) \/ ChecksEnd(p) \/ MergeByHand(p) \/ Close(p) \/ PushHead(p) \/ TakeOut(p) \/ Archive(p) \/ ChangeMethod(p)
                    \/ \E i \in 1..N : Move(p, i) \/ Join(p, i)

Next == Start \/ Runner \/ GitHub \/ World \/ \E p \in PRs : Watch(p)
Spec == Init /\ [][Next]_vars
Fair == Spec /\ WF_vars(Start) /\ WF_vars(Runner) /\ WF_vars(GitHub) /\ \A p \in PRs : WF_vars(Watch(p))

-----------------------------------------------------------------------------
TypeOK ==
  /\ \A p \in PRs : gh[p] \in {"open", "merged", "closed"}
  /\ \A p \in PRs : st[p] \in {"none", "wait", "fix", "red", "gone", "done"} \cup Out
  /\ Range(line) = {p \in PRs : st[p] \in InLine} /\ Len(line) = Cardinality(Range(line))
  /\ plan.phase \in {"none", "test", "ready"}
  /\ plan.phase # "none" => Size > 0 /\ SelectSeq(line, LAMBDA p : p \in Range(plan.es)) = plan.es
  /\ owe \in {"none", "now", "later"}
  /\ pc \in {"off", "top", "begin", "test", "target", "save", "ask", "settle", "leaving"}
  /\ (pc = "off") = (drivers = {})

TestedAsMerged == "untested" \notin bad
StopsAfterUntested == "after" \notin bad
MergedOnce == "repeat" \notin bad
OkWhereNeeded == "noOk" \notin bad
BaseFirst == "early" \notin bad
TestsTheFront == "front" \notin bad
MergesAsChosen == "chosen" \notin bad
OnlyApprovedRuns == "unseen" \notin bad
CheckedAsApproved == "check" \notin bad
OneRunner == Cardinality(drivers) <= 1
RightOneOut == "unfair" \notin bad
TakenOutStaysOut == "left" \notin bad
NoneRed == "red" \notin bad
TargetTried ==
  pc = "off" /\ ~kick /\ ~stopped /\ (\E p \in PRs : st[p] = "done" /\ landTree[p] = target) => target \in ran

(* Nothing is left that the server should do: each entry has merged or left, or waits for a person
   (the OK, a stopped line, a remote) or an agent (a fix). *)
Settled ==
  /\ intent = NoAsk /\ flight = {}
  /\ \A p \in PRs : st[p] = "wait" => \/ stopped \/ ~RightRemote \/ (plan.phase = "ready" /\ ~Go /\ Fresh /\ CheckFine /\ Current(plan))
                                      \/ \E q \in PRs : Above(p, q) /\ st[q] \in {"fix", "red"}
  /\ ~AnyRed
  /\ \A p \in PRs : ~Rejoins(p) /\ ~(st[p] \in Out \cup {"fix", "red"} /\ gh[p] # "open")
NeverStuck == []<>Settled
(* One held for its checks goes on once they have ended and none failed, and not before. *)
Checked(p) == ~Red(p) /\ ~Running(p)
HeldGoesOn == \A p \in PRs : (st[p] = "red" /\ Checked(p)) ~> (st[p] # "red" \/ ~Checked(p))
HeldUntilDone == [][\A p \in PRs : st[p] = "red" /\ st'[p] = "wait" => Checked(p)]_vars
=============================================================================
