----------------------------- MODULE MergeLine -----------------------------
(* One merge line: the pull requests of one project that merge into one target
   branch. Its rows in the database, the one runner that tests and merges the
   front of it, GitHub, the people and agents who change things meanwhile, and
   server crashes. SKILL.md maps every action to the code.

   A tree is the set of changes in it: <<p, v>> is version v of pull request p,
   <<0, k>> somebody's push to the target. Version 1 of a pull request can carry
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
  Strangers    \* somebody other than the user may push to a pull request's branch

PRs == 1..N
Designs == {"current", "no_look", "no_pin", "no_retarget", "no_settle", "blind_ok", "lost_wake",
            "free_order", "no_lock", "no_verify", "blame_last", "save_blind",
            "void_named", "any_push", "no_last_run", "no_unblock"}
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
  \* the server's memory
  drivers, pc, lo, hi, cur, answer,
  kick,      \* the registry owes the line a runner
  \* people
  mode, seen, removed,
  flaw, acts, outside, pushes, crashes, lost,
  \* ghosts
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
vars == <<github, flight, rows, plan, intent, stopped, owe, drivers, pc, local, kick, people, counts, ghosts>>

NoPlan == [phase |-> "none", es |-> <<>>, vs |-> <<>>, onto |-> {}, ok |-> FALSE]
NoAsk == [p |-> 0, v |-> 0, want |-> {}]
NoToken == <<{}, {}>>
Elsewhere == {<<9, 9>>}

Range(s) == {s[i] : i \in 1..Len(s)}
Without(s, D) == LET keep(x) == x \notin D IN SelectSeq(s, keep)
Min(a, b) == IF a < b THEN a ELSE b
Max(a, b) == IF a > b THEN a ELSE b

Items(pl, k) == {<<pl.es[i], pl.vs[i]>> : i \in 1..k}
Tree(pl, k) == pl.onto \cup Items(pl, k)
Size == Len(plan.es)
Token(pl) == <<Items(pl, Len(pl.es)), Tree(pl, Len(pl.es))>>

(* What a tree does, by the flaw. *)
FlawSet ==
  LET one(k) == IF k \in Flaws THEN {[k |-> k, p |-> p, q |-> 0] : p \in PRs} ELSE {}
      two(k) == IF k \in Flaws THEN {[k |-> k, p |-> p, q |-> q] : p, q \in PRs} ELSE {}
      any(k) == IF k \in Flaws THEN {[k |-> k, p |-> 0, q |-> 0]} ELSE {}
  IN any("none") \cup any("target") \cup one("bad") \cup one("refused")
     \cup any("push") \cup {f \in one("squash") : Base(f.p) # 0}
     \cup {f \in two("pair") \cup two("conflict") : f.p < f.q}
Has(T, p) == <<p, 1>> \in T
Passes(T) ==
  CASE flaw.k = "bad" -> ~Has(T, flaw.p)
    [] flaw.k = "pair" -> ~(Has(T, flaw.p) /\ Has(T, flaw.q))
    [] flaw.k = "target" -> <<0, 1>> \in T
    [] flaw.k = "push" -> <<0, 1>> \notin T
    [] OTHER -> TRUE
Above(q, p) == IF Base(q) = 0 THEN FALSE ELSE Base(q) = p \/ Base(Base(q)) = p
(* One below was squashed, not always the one right below, so p's branch still carries its commits. *)
Unsquashed(T, p, v) == flaw.k = "squash" /\ flaw.p = p /\ v = 1 /\ \E x \in T : Above(p, x[1])
Conflicts(T, p, v) ==
  Unsquashed(T, p, v) \/
  /\ flaw.k = "conflict" /\ v = 1
  /\ \/ p = flaw.p /\ Has(T, flaw.q)
     \/ p = flaw.q /\ Has(T, flaw.p)

Stranger(pl) == \E i \in 1..Len(pl.es) : <<pl.es[i], pl.vs[i]>> \in strange
Go == plan.ok \/ (mode = "bypass" /\ (Design = "any_push" \/ ~Stranger(plan)))
InLine == {"wait", "fix"}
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

(* The entries that can be tested now. One that needs its branch brought up to date keeps its
   place, and it and what is stacked on it are passed over. *)
Ready == LET ok(p) == st[p] = "wait" /\ ~\E q \in PRs : Above(p, q) /\ st[q] = "fix"
         IN SelectSeq(line, ok)
FirstFree == Len(line) + 1 - Len(SelectSeq(line, LAMBDA p : \A i \in 1..Size :
               \E a, b \in 1..Len(line) : line[a] = plan.es[i] /\ line[b] = p /\ a < b))

Broke(rule, when) == IF when THEN {rule} ELSE {}

Init ==
  /\ target = {} /\ gh = [p \in PRs |-> "open"] /\ head = [p \in PRs |-> 1]
  /\ onTarget = [p \in PRs |-> Base(p) = 0]
  /\ landTree = [p \in PRs |-> {}] /\ flight = {}
  /\ line = <<>> /\ st = [p \in PRs |-> "none"] /\ outHead = [p \in PRs |-> 0]
  /\ plan = NoPlan /\ intent = NoAsk /\ stopped = FALSE /\ owe = "none"
  /\ drivers = {} /\ pc = "off" /\ lo = -1 /\ hi = 0 /\ cur = NoAsk /\ answer = "none"
  /\ kick = FALSE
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
  /\ UNCHANGED <<github, flight, rows, intent, stopped, owe, local, people, counts, ghosts>>

SecondServer ==
  /\ Design = "no_lock" /\ drivers = {1}
  /\ drivers' = {1, 2}
  /\ UNCHANGED <<github, flight, rows, plan, intent, stopped, owe, pc, local, kick, people, counts, ghosts>>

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
  /\ UNCHANGED <<github, flight, intent, stopped, owe, drivers, pc, local, kick, people, counts, ghosts>>

Fresh ==
  /\ target = plan.onto
  /\ \A i \in 1..Size : gh[plan.es[i]] = "open" /\ head[plan.es[i]] = plan.vs[i]

TopStale ==
  /\ pc = "top" /\ ~AnyGone /\ plan.phase = "ready" /\ ~Fresh /\ Design # "no_look"
  /\ plan' = NoPlan
  /\ UNCHANGED <<github, flight, rows, intent, stopped, owe, drivers, pc, local, kick, people, counts, ghosts>>

(* Combine the front of the line with the target. The first entry that doesn't combine goes out.
   One that conflicts only because the entry below it is squashed isn't at fault: the group ends
   before it, and once the one below has merged it keeps its place until its branch is brought up
   to date. *)
TopPlan ==
  /\ pc = "top" /\ ~AnyGone /\ ~stopped /\ owe # "now" /\ plan.phase = "none" /\ Ready # <<>>
  /\ LET k == Min(MaxGroup, Len(Ready))
         upTo(n) == [phase |-> "test", es |-> SubSeq(Ready, 1, n),
                     vs |-> [i \in 1..n |-> head[Ready[i]]], onto |-> target, ok |-> FALSE]
         pl == upTo(k)
         clash == {i \in 1..k : Conflicts(Tree(pl, i - 1), pl.es[i], pl.vs[i])}
         first == CHOOSE i \in clash : \A j \in clash : i <= j
         p == pl.es[first]
         test(n) == /\ plan' = upTo(n) /\ pc' = "test" /\ lo' = -1 /\ hi' = n + 1
                    /\ UNCHANGED rows
     IN IF clash = {} THEN test(k)
        ELSE IF ~Unsquashed(Tree(pl, first - 1), p, pl.vs[first])
        THEN Leave(p, "out") /\ UNCHANGED <<plan, pc, lo, hi>>
        ELSE IF gh[Base(p)] # "merged" THEN test(first - 1)
        ELSE /\ st' = [st EXCEPT ![p] = "fix"] /\ outHead' = [outHead EXCEPT ![p] = head[p]]
             /\ UNCHANGED <<line, plan, pc, lo, hi>>
  /\ UNCHANGED <<github, flight, intent, stopped, owe, drivers, cur, answer, kick, people, counts, ghosts>>

(* Run the check on the target itself: at once when a merge gave a tree nobody tested, and when a
   group was cut short and nothing left in line would test what it merged. A target that fails
   stops the line and is checked again when a person starts it. *)
TopTarget ==
  /\ pc = "top" /\ ~AnyGone /\ ~stopped /\ plan.phase = "none"
  /\ owe = "now" \/ (owe = "later" /\ Ready = <<>> /\ Design # "no_last_run")
  /\ IF Passes(target)
     THEN /\ owe' = "none" /\ good' = good \cup {target} /\ ran' = ran \cup {target}
          /\ surprise' = FALSE /\ UNCHANGED stopped
     ELSE stopped' = TRUE /\ UNCHANGED <<owe, good, ran, surprise>>
  /\ UNCHANGED <<github, flight, rows, plan, intent, drivers, pc, local, kick, people, counts, okd,
                 left, bad>>

(* The entries 1..lo passed together and 1..hi failed: test the group, then halve. The bare
   target is tested only when the first entry is the one left. *)
Probe == IF hi = Size + 1 THEN Size ELSE IF hi = 1 THEN 0 ELSE Max(1, (Max(lo, 0) + hi) \div 2)
Found == IF Design = "blame_last" THEN hi = Size ELSE hi = lo + 1

TestStep ==
  /\ pc = "test" /\ plan.phase = "test" /\ ~Found
  /\ IF Passes(Tree(plan, Probe))
     THEN /\ good' = good \cup {Tree(plan, k) : k \in 1..Probe}
          /\ ran' = ran \cup {Tree(plan, Probe)}
          /\ lo' = Probe /\ hi' = hi
          /\ IF Probe = Size
             THEN plan' = [plan EXCEPT !.phase = "ready"] /\ pc' = "top"
             ELSE UNCHANGED <<plan, pc>>
     ELSE hi' = Probe /\ UNCHANGED <<good, ran, lo, plan, pc>>
  /\ UNCHANGED <<github, flight, rows, intent, stopped, owe, drivers, cur, answer, kick, people, counts,
                 okd, left, surprise, bad>>

(* The entry at hi goes out; the ones before it have just passed and are ready. With nothing left
   to blame but the target, the line stops. *)
Blame ==
  /\ pc = "test" /\ plan.phase = "test" /\ Found
  /\ pc' = "top"
  /\ IF hi = 0
     THEN plan' = NoPlan /\ stopped' = TRUE /\ UNCHANGED <<rows, bad>>
     ELSE LET p == plan.es[hi] IN
          /\ Leave(p, "out")
          /\ plan' = IF lo < 1 THEN NoPlan
                     ELSE [plan EXCEPT !.phase = "ready", !.es = SubSeq(@, 1, lo), !.vs = SubSeq(@, 1, lo)]
          /\ bad' = bad \cup Broke("unfair", Passes(Tree(plan, hi)) \/ ~Passes(Tree(plan, hi - 1)))
          /\ UNCHANGED stopped
  /\ UNCHANGED <<github, flight, intent, owe, drivers, local, kick, people, counts, good, ran, okd, left, surprise>>

TestCancelled ==
  /\ pc = "test" /\ plan.phase # "test"
  /\ pc' = "top"
  /\ UNCHANGED <<github, flight, rows, plan, intent, stopped, owe, drivers, local, kick, people, counts, ghosts>>

(* The last look: fetch the target and read the heads. A stacked entry whose base has merged is
   moved onto the target first (gh pr edit --base). *)
TopGo ==
  /\ pc = "top" /\ ~AnyGone /\ ~stopped /\ plan.phase = "ready" /\ Go
  /\ Fresh \/ Design = "no_look"
  /\ LET p == plan.es[1] IN
     IF ~onTarget[p] /\ gh[Base(p)] = "merged" /\ Design # "no_retarget"
     THEN onTarget' = [onTarget EXCEPT ![p] = TRUE] /\ UNCHANGED <<pc, cur>>
     ELSE /\ cur' = [p |-> p, v |-> plan.vs[1], want |-> Tree(plan, 1)]
          /\ pc' = "save" /\ UNCHANGED onTarget
  /\ UNCHANGED <<target, gh, head, landTree, flight, rows, plan, intent, stopped, owe, drivers, lo, hi,
                 answer, kick, people, counts, ghosts>>

Covered == \E o \in okd : Items(plan, Size) \subseteq o[1] /\ Tree(plan, Size) = o[2]

(* One transaction: the group still stands and may go, so save what is about to be asked. *)
Save ==
  /\ pc = "save"
  /\ IF Design # "save_blind" /\ (plan.phase # "ready" \/ ~Go)
     THEN pc' = "top" /\ cur' = NoAsk /\ UNCHANGED <<intent, bad>>
     ELSE /\ intent' = cur /\ pc' = "ask" /\ cur' = NoAsk
          /\ bad' = bad \cup Broke("noOk", (mode # "bypass" \/ Stranger(plan)) /\ plan.phase = "ready" /\ ~Covered)
  /\ UNCHANGED <<github, flight, rows, plan, stopped, owe, drivers, lo, hi, answer, kick, people, counts,
                 good, ran, okd, left, surprise>>

Ask ==
  /\ pc = "ask"
  /\ LET p == intent.p IN
     /\ flight' = flight \cup {<<p, intent.v>>}
     /\ bad' = bad \cup Broke("repeat", \E f \in flight : f[1] = p)
                   \cup Broke("early", Base(p) # 0 /\ gh[Base(p)] # "merged")
                   \cup Broke("after", surprise)
                   \cup Broke("left", p \in left)
  /\ pc' = "settle" /\ answer' = "none"
  /\ UNCHANGED <<github, rows, plan, intent, stopped, owe, drivers, lo, hi, cur, kick, people, counts,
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
                             THEN [plan EXCEPT !.es = Tail(@), !.vs = Tail(@), !.onto = intent.want]
                             ELSE NoPlan
                  /\ owe' = IF landTree[p] \in ran THEN "none" ELSE "later"
             ELSE plan' = NoPlan /\ owe' = "now"
     ELSE IF answer = "refused" /\ gh[p] = "open" /\ head[p] = intent.v /\ st[p] = "wait"
     THEN Leave(p, "block") /\ plan' = NoPlan /\ UNCHANGED owe
     ELSE UNCHANGED <<rows, plan, owe>>
  /\ UNCHANGED <<github, flight, stopped, drivers, lo, hi, cur, kick, people, counts, ghosts>>

(* An empty line needs no runner. It reads the line, then lets go under the registry's lock,
   which tells it about an entry that joined in between. *)
Leaving ==
  /\ pc = "top" /\ line = <<>>
  /\ owe = "none" \/ stopped \/ Design = "no_last_run"
  /\ pc' = "leaving"
  /\ UNCHANGED <<github, flight, rows, plan, intent, stopped, owe, drivers, local, kick, people, counts, ghosts>>
Exit ==
  /\ pc = "leaving" /\ kick' = FALSE
  /\ IF kick /\ Design # "lost_wake"
     THEN pc' = "top" /\ UNCHANGED drivers
     ELSE pc' = "off" /\ drivers' = {}
  /\ UNCHANGED <<github, flight, rows, plan, intent, stopped, owe, local, people, counts, ghosts>>

Runner == TopGone \/ TopStale \/ TopPlan \/ TopTarget \/ TestStep \/ Blame \/ TestCancelled \/ TopGo \/ Save
          \/ Ask \/ Settle \/ Leaving \/ Exit

(* The server dies at any point and comes back. What it asked GitHub for goes on. *)
Crash ==
  /\ crashes < MaxCrashes /\ drivers # {}
  /\ crashes' = crashes + 1
  /\ drivers' = {} /\ pc' = "off" /\ lo' = -1 /\ hi' = 0 /\ cur' = NoAsk /\ answer' = "none"
  /\ kick' = TRUE
  /\ UNCHANGED <<github, flight, rows, plan, intent, stopped, owe, people, flaw, acts, outside, pushes,
                 lost, ghosts>>

-----------------------------------------------------------------------------
(* The watcher. What is out rejoins at the back: a failed or conflicting entry once its head has
   changed, one GitHub refused also once the reason is gone, a held one once the entry below is
   back. One that kept its place waits there again once its head has changed. *)
Refused(p) == flaw.k = "refused" /\ flaw.p = p
Moved(p) == head[p] # outHead[p]
Rejoins(p) == gh[p] = "open" /\ CASE st[p] \in {"out", "fix"} -> Moved(p)
                                    [] st[p] = "block" -> Moved(p) \/ ~Refused(p)
                                    [] st[p] = "held" -> BaseFine(p)
                                    [] OTHER -> FALSE
WatchBack(p) ==
  /\ Rejoins(p) /\ (Design = "no_unblock" /\ st[p] = "block" => Moved(p))
  /\ outHead' = [outHead EXCEPT ![p] = 0]
  /\ IF st[p] = "fix" THEN st' = [st EXCEPT ![p] = "wait"] /\ UNCHANGED <<line, kick>>
     ELSE IF BaseFine(p)
     THEN line' = Append(line, p) /\ st' = [st EXCEPT ![p] = "wait"] /\ kick' = TRUE
     ELSE st' = [st EXCEPT ![p] = "held"] /\ UNCHANGED <<line, kick>>
  /\ UNCHANGED <<github, flight, plan, intent, stopped, owe, drivers, pc, local, people, counts, ghosts>>
WatchGone(p) ==
  /\ st[p] \in Out /\ gh[p] # "open"
  /\ st' = [st EXCEPT ![p] = "gone"] /\ outHead' = [outHead EXCEPT ![p] = 0]
  /\ UNCHANGED <<github, flight, line, plan, intent, stopped, owe, drivers, pc, local, kick, people, counts, ghosts>>
Watch(p) == WatchBack(p) \/ WatchGone(p)

-----------------------------------------------------------------------------
(* GitHub *)
CanLand(p, v) ==
  /\ gh[p] = "open" /\ (head[p] = v \/ Design = "no_pin")
  /\ ~Refused(p) /\ ~Conflicts(target, p, head[p])

Land(f) ==
  LET p == f[1]
      after == IF onTarget[p] THEN target \cup {<<p, head[p]>>} ELSE Elsewhere
      untested == after \notin good
  IN
  /\ f \in flight /\ CanLand(p, f[2])
  /\ flight' = flight \ {f}
  /\ gh' = [gh EXCEPT ![p] = "merged"]
  /\ target' = IF onTarget[p] THEN after ELSE target
  /\ landTree' = [landTree EXCEPT ![p] = after]
  /\ surprise' = (surprise \/ untested)
  /\ bad' = bad \cup Broke("untested", untested)
  /\ UNCHANGED <<head, onTarget, rows, plan, intent, stopped, owe, drivers, pc, local, kick, people, counts,
                 good, ran, okd, left>>
Refuse(f) ==
  /\ f \in flight /\ ~CanLand(f[1], f[2])
  /\ flight' = flight \ {f}
  /\ answer' = IF pc = "settle" /\ intent.p = f[1] THEN "refused" ELSE answer
  /\ UNCHANGED <<github, rows, plan, intent, stopped, owe, drivers, pc, lo, hi, cur, kick, people, counts, ghosts>>
Lose(f) ==
  /\ f \in flight /\ lost < MaxLost
  /\ flight' = flight \ {f} /\ lost' = lost + 1
  /\ UNCHANGED <<github, rows, plan, intent, stopped, owe, drivers, pc, local, kick, people, flaw, acts,
                 outside, pushes, crashes, ghosts>>
GitHub == \E f \in PRs \X (1..(MaxPushes + 1)) : Land(f) \/ Refuse(f) \/ Lose(f)

(* gh can pin a pull request's head and not the target, so a target that moves in this window is
   out of the runner's hands. RacePush opens the window. *)
Window == flight # {} \/ pc \in {"save", "ask"}
Outside == outside < MaxOutside /\ outside' = outside + 1

PushTarget ==
  /\ Outside /\ (RacePush \/ ~Window)
  /\ target' = target \cup {<<0, outside + 1>>}
  /\ UNCHANGED <<gh, head, onTarget, landTree, flight, rows, plan, intent, stopped, owe, drivers, pc, local,
                 kick, people, flaw, acts, pushes, crashes, lost, ghosts>>
MergeByHand(p) ==
  /\ Outside /\ (RacePush \/ ~Window)
  /\ gh[p] = "open" /\ onTarget[p] /\ ~Conflicts(target, p, head[p])
  /\ target' = target \cup {<<p, head[p]>>}
  /\ gh' = [gh EXCEPT ![p] = "merged"] /\ landTree' = [landTree EXCEPT ![p] = target']
  /\ UNCHANGED <<head, onTarget, flight, rows, plan, intent, stopped, owe, drivers, pc, local, kick, people,
                 flaw, acts, pushes, crashes, lost, ghosts>>
Close(p) ==
  /\ Outside /\ gh[p] = "open"
  /\ gh' = [gh EXCEPT ![p] = "closed"]
  /\ UNCHANGED <<target, head, onTarget, landTree, flight, rows, plan, intent, stopped, owe, drivers, pc,
                 local, kick, people, flaw, acts, pushes, crashes, lost, ghosts>>
PushHead(p) ==
  /\ pushes < MaxPushes /\ gh[p] = "open"
  /\ pushes' = pushes + 1 /\ head' = [head EXCEPT ![p] = @ + 1]
  /\ \/ UNCHANGED strange
     \/ Strangers /\ strange' = strange \cup {<<p, head[p] + 1>>}
  /\ UNCHANGED <<target, gh, onTarget, landTree, flight, rows, plan, intent, stopped, owe, drivers, pc,
                 local, kick, mode, seen, removed, flaw, acts, outside, crashes, lost, ghosts>>

(* The review came in, or the branch's rule changed. *)
ReasonGone ==
  /\ Outside /\ flaw.k = "refused" /\ flaw' = [k |-> "none", p |-> 0, q |-> 0]
  /\ UNCHANGED <<github, flight, rows, plan, intent, stopped, owe, drivers, pc, local, kick, people,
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
  /\ UNCHANGED <<github, flight, outHead, plan, intent, stopped, owe, drivers, pc, local, people, counts,
                 good, ran, okd, surprise, bad>>

Act == acts < MaxActs /\ acts' = acts + 1
TakeOut(p) ==
  /\ Act /\ st[p] \in InLine \cup Out /\ ~Merging(p)
  /\ Leave(p, "none") /\ VoidIf(p) /\ left' = left \cup {p} \cup Stacked(p)
  /\ UNCHANGED <<github, flight, intent, stopped, owe, drivers, pc, local, kick, people, flaw, outside,
                 pushes, crashes, lost, good, ran, okd, surprise, bad>>
(* Archiving the workstream, or changing or detaching its pull request. Neither waits: an entry
   whose merge was asked for is settled as any other. *)
Archive(p) ==
  /\ Act /\ st[p] \in InLine \cup Out
  /\ IF Merging(p) THEN UNCHANGED <<rows, plan>> ELSE Leave(p, "gone") /\ VoidIf(p)
  /\ UNCHANGED <<github, flight, intent, stopped, owe, drivers, pc, local, kick, people, flaw, outside,
                 pushes, crashes, lost, ghosts>>
Move(p, i) ==
  /\ Act /\ st[p] \in InLine /\ p \notin Range(plan.es) /\ ~Merging(p)
  /\ i \in FirstFree..Len(line) /\ line[i] # p
  /\ LET moved == Insert(Without(line, {p}), i, p) IN
     /\ InOrder(moved) \/ Design = "free_order"
     /\ line' = moved
  /\ UNCHANGED <<github, flight, st, outHead, plan, intent, stopped, owe, drivers, pc, local, kick, people,
                 flaw, outside, pushes, crashes, lost, ghosts>>
ChangeMode ==
  /\ Act /\ mode' \in Modes \ {mode}
  /\ UNCHANGED <<github, flight, rows, plan, intent, stopped, owe, drivers, pc, local, kick, seen, removed,
                 strange,                  flaw, outside, pushes, crashes, lost, ghosts>>
StartAgain ==
  /\ Act /\ stopped /\ stopped' = FALSE /\ surprise' = FALSE /\ kick' = TRUE
  /\ UNCHANGED <<github, flight, rows, plan, intent, owe, drivers, pc, local, people, flaw, outside, pushes,
                 crashes, lost, good, ran, okd, left, bad>>
RemoveProject ==
  /\ Act /\ intent = NoAsk /\ ~removed /\ removed' = TRUE
  /\ line' = <<>> /\ st' = [p \in PRs |-> "gone"] /\ outHead' = [p \in PRs |-> 0]
  /\ plan' = NoPlan /\ stopped' = FALSE /\ owe' = "none"
  /\ UNCHANGED <<github, flight, intent, drivers, pc, local, kick, mode, seen, strange, flaw, outside, pushes,
                 crashes, lost, ghosts>>

(* The user reads the group, and their OK names what they read. *)
See ==
  /\ plan.phase = "ready" /\ ~Go /\ seen' = Token(plan) /\ seen' # seen
  /\ UNCHANGED <<github, flight, rows, plan, intent, stopped, owe, drivers, pc, local, kick, mode, removed,
                 strange, counts, ghosts>>
Approve ==
  /\ seen # NoToken /\ plan.phase = "ready" /\ ~plan.ok
  /\ Token(plan) = seen \/ Design = "blind_ok"
  /\ plan' = [plan EXCEPT !.ok = TRUE] /\ okd' = okd \cup {seen} /\ seen' = NoToken
  /\ UNCHANGED <<github, flight, rows, intent, stopped, owe, drivers, pc, local, kick, mode, removed, strange,
                 counts,                  good, ran, left, surprise, bad>>

World ==
  \/ PushTarget \/ ReasonGone \/ ChangeMode \/ StartAgain \/ RemoveProject \/ See \/ Approve \/ Crash \/ SecondServer
  \/ \E p \in PRs : MergeByHand(p) \/ Close(p) \/ PushHead(p) \/ TakeOut(p) \/ Archive(p)
                    \/ \E i \in 1..N : Move(p, i) \/ Join(p, i)

Next == Start \/ Runner \/ GitHub \/ World \/ \E p \in PRs : Watch(p)
Spec == Init /\ [][Next]_vars
Fair == Spec /\ WF_vars(Start) /\ WF_vars(Runner) /\ WF_vars(GitHub) /\ \A p \in PRs : WF_vars(Watch(p))

-----------------------------------------------------------------------------
TypeOK ==
  /\ \A p \in PRs : gh[p] \in {"open", "merged", "closed"}
  /\ \A p \in PRs : st[p] \in {"none", "wait", "fix", "gone", "done"} \cup Out
  /\ Range(line) = {p \in PRs : st[p] \in InLine} /\ Len(line) = Cardinality(Range(line))
  /\ plan.phase \in {"none", "test", "ready"}
  /\ plan.phase # "none" => Size > 0 /\ SelectSeq(line, LAMBDA p : p \in Range(plan.es)) = plan.es
  /\ owe \in {"none", "now", "later"}
  /\ pc \in {"off", "top", "test", "save", "ask", "settle", "leaving"}
  /\ (pc = "off") = (drivers = {})

TestedAsMerged == "untested" \notin bad
StopsAfterUntested == "after" \notin bad
MergedOnce == "repeat" \notin bad
OkWhereNeeded == "noOk" \notin bad
BaseFirst == "early" \notin bad
OneRunner == Cardinality(drivers) <= 1
RightOneOut == "unfair" \notin bad
TakenOutStaysOut == "left" \notin bad
TargetTried ==
  pc = "off" /\ ~kick /\ ~stopped /\ (\E p \in PRs : st[p] = "done" /\ landTree[p] = target) => target \in ran

(* Nothing is left that the server should do: each entry has merged or left, or waits for a person
   (the OK, a stopped line) or an agent (a fix). *)
Settled ==
  /\ intent = NoAsk /\ flight = {}
  /\ \A p \in PRs : st[p] = "wait" => \/ stopped \/ (plan.phase = "ready" /\ ~Go /\ Fresh)
                                      \/ \E q \in PRs : Above(p, q) /\ st[q] = "fix"
  /\ \A p \in PRs : ~Rejoins(p) /\ ~(st[p] \in Out \cup {"fix"} /\ gh[p] # "open")
NeverStuck == []<>Settled
=============================================================================
