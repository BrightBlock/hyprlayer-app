------------------------------ MODULE PtyAskFold ------------------------------
(* How the server folds one hooked PTY agent's hook signals into its state       *)
(* (pty_agents.rs: apply, fold, the asks per tool, startup_prompt, answered,     *)
(* note_input and settle), against what the agent process really does. One      *)
(* agent, claude, codex or opencode, launched with a first prompt (first_prompt's *)
(* loop in spawn.rs), its person, and its spawner answering its prompts          *)
(* (answer_screen in prompts.rs). Each hook is its own short connection (hook.rs *)
(* run_hook), so signals queue in `pipe`: Async = FALSE delivers them in the     *)
(* order the agent sent them, Async = TRUE in any order. opencode's hooks come   *)
(* from hyprlayer's plugin in its server (opencode_plugin.js), which runs one at *)
(* a time and maps each event as hook.rs trim_opencode does. A codex with its     *)
(* app-server (Remote) hears each approval request and its serverRequest/resolved *)
(* on the remote's own connection (codex_remote.rs requested, notified); an       *)
(* embedded one has its composer read off the screen by the settle. Until its     *)
(* first hook, the server watches a codex's screen (watch_codex_tui): its composer *)
(* is the TUI up, and a dialog codex draws over it a moment later (CodexDialog:   *)
(* folder trust, hook review) is a startup prompt for the person. A claude with   *)
(* no first prompt owed is watched the same way (watch_claude_startup). A        *)
(* permission ask is held for a spawner (permission_holds.rs): claude's and       *)
(* opencode's PermissionRequest hook, and a codex app-server's approval request,  *)
(* wait for answer_prompt's decision, which needs no screen. A codex turn the     *)
(* app-server completed is idled 5 s later if no hook did (remote_turn_ended),    *)
(* and opencode's plugin sends a Stop of its own once its session is idle.        *)
EXTENDS Integers, Sequences, FiniteSets

CONSTANTS
  Engine,                 \* "claude" | "codex" | "opencode"
  Tools,                  \* tool calls that may ask permission, e.g. {"A", "B"}
  Async,                  \* hooks reach the server in any order
  Parallel,               \* the agent runs several tool calls at once
  Trust,                  \* claude shows a startup prompt first_prompt holds for a person
  SpawnerAnswers,         \* the spawner answers prompts with answer_prompt
  CodexDeclineContinues,  \* codex goes on with the turn after a declined call
  Remote,                 \* codex runs over its app-server (CodexRemote); FALSE: embedded
  AutoReview,             \* codex approvals_reviewer is auto_review/guardian_subagent
  SubTools,               \* sub-agent tool calls (requestApproval carries a child thread id)
  CodexDialog,            \* codex draws its composer, then a startup dialog over it (0.174)
  Prompted,               \* the launch has a first prompt for first_prompt's loop to paste
  MaxTurns,
  MaxPipe                 \* hooks in flight at once

Claude == Engine = "claude"
Codex == Engine = "codex"
Opencode == Engine = "opencode"
OverServer == Codex /\ Remote
\* The settle reads the screen: claude's input box, an embedded codex's composer.
Screen == Claude \/ (Codex /\ ~Remote)
Q == "AskUserQuestion"
PermTools == Tools \cup SubTools
\* opencode's question is a form (form.created), folded as claude's AskUserQuestion.
AllTools == (IF Claude \/ Opencode THEN Tools \cup {Q} ELSE Tools) \cup SubTools
\* Real codex 0.174 names a command differently in its hook (plain) and app-server request
\* (shell-wrapped), and file edits differ too, so the request carries a distinct key from the hook.
ReqKey(t) == <<t, "req">>
ReqKeys == {ReqKey(t) : t \in AllTools}
NoTool == ""
Events == {"SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "PermissionRequest",
           "Notification", "Stop", "Interrupt", "SessionEnd"}
States == {"Starting", "Idle", "Working", "AwaitingPermission", "AwaitingQuestion", "Exited"}
Hook(e, t, n) == [ev |-> e, tool |-> t, note |-> n]

VARIABLES
  phase,      \* the process: "flash" (codex's composer, a dialog coming), "trust" (startup prompt up),
              \* "boot", "prompt" (at its input box), "turn"
  started,    \* it sent SessionStart
  running,    \* tool calls between PreToolUse and PostToolUse
  reviewing,  \* calls under Codex auto_review being decided by Guardian (not waiting for a person)
  open,       \* asks on its screen
  asked,      \* tool calls that asked this turn (each asks at most once)
  allowed,    \* calls whose ask was allowed or answered and whose PostToolUse isn't sent yet
  state,      \* entry.agent.state
  asks,       \* entry.asks
  deferred,   \* entry.deferred_asks (embedded codex under auto_review)
  askGen,     \* entry.ask: bumps when publish sees the agent start asking
  startup,    \* entry.startup_prompt: "no", or the state the prompt covers
  signalled,  \* entry.signals > 0
  settle,     \* entry.settle: "off", "armed", or "stale" (a signal came after the arm)
  pipe,       \* hooks sent and not yet folded, oldest first
  first,      \* the first prompt: "owed" while first_prompt's loop runs, then "sent"
  answering,  \* a spawner's answer_screen between choose_with and answered(): its ask gen, or -1
  delivered,  \* open asks whose app-server requestApproval reached CodexRemote
  seen,       \* approvals the remote holds (CodexRemote approvals): <<call, req key, ask gen>>
  resolving,  \* their serverRequest/resolved, sent and not yet folded (still in approvals until folded)
  turns, idleNoted,
  completed,  \* turn/completed the remote hasn't read: "no", "current", or "passed" (the next turn began)
  ending,     \* remote_turn_ended's timer: "none", "live" (on the turn it names), "stale" (a newer one began)
  waitOwed    \* opencode's plugin waits on session.wait for its last run (settle in the plugin)

vars == <<phase, started, running, reviewing, open, asked, allowed, state, asks, deferred, askGen,
          startup, signalled, settle, pipe, first, answering, delivered, seen, resolving, turns,
          idleNoted, completed, ending, waitOwed>>

Asking(s) == s \in {"AwaitingPermission", "AwaitingQuestion"}
MidTurn(s) == s \in {"Working", "AwaitingPermission", "AwaitingQuestion"}

TypeOK ==
  /\ phase \in {"flash", "trust", "boot", "prompt", "turn"}
  /\ started \in BOOLEAN
  /\ running \subseteq AllTools /\ reviewing \subseteq PermTools /\ open \subseteq AllTools /\ asked \subseteq AllTools
  /\ allowed \subseteq AllTools
  /\ state \in States
  /\ asks \subseteq AllTools
  /\ deferred \subseteq PermTools
  /\ startup \in {"no", "Starting", "Idle"}
  /\ signalled \in BOOLEAN
  /\ settle \in {"off", "armed", "stale"}
  /\ Len(pipe) <= MaxPipe
  /\ first \in {"owed", "sent"}
  /\ answering \in {-1} \cup Nat
  /\ delivered \subseteq AllTools
  /\ seen \subseteq AllTools \X ReqKeys \X Nat /\ resolving \subseteq AllTools \X ReqKeys \X Nat
  /\ completed \in {"no", "current", "passed"} /\ ending \in {"none", "live", "stale"} /\ waitOwed \in BOOLEAN

Init ==
  /\ phase = CASE Claude /\ Trust -> "trust"
              [] Codex /\ CodexDialog -> "flash"
              [] Codex -> "prompt"
              [] OTHER -> "boot"
  /\ started = FALSE /\ running = {} /\ reviewing = {} /\ open = {} /\ asked = {} /\ allowed = {}
  /\ state = "Starting" /\ asks = {} /\ deferred = {} /\ askGen = 0 /\ startup = "no" /\ signalled = FALSE
  /\ settle = "off"
  /\ pipe = <<>> /\ first = (IF Prompted THEN "owed" ELSE "sent") /\ answering = -1 /\ delivered = {} /\ seen = {} /\ resolving = {}
  /\ turns = 0 /\ idleNoted = FALSE
  /\ completed = "no" /\ ending = "none" /\ waitOwed = FALSE

(* ---------------- The server ---------------- *)

\* CodexRemote::state.approvals holds both active requests (seen) and resolved ones whose
\* serverRequest/resolved has not yet landed (resolving).
OpenInAsk(g) == {r \in seen \cup resolving : r[3] = g}
HasOpenApproval(g) == OpenInAsk(g) # {}
HasOtherApproval(g, t) == {r \in seen \cup resolving : r[3] = g /\ r[1] # t} # {}

\* fold, pty_agents.rs:1871; the asks clear at its end, :2015.
Fold(s, a, h, keepAsking) ==
  LET was == Asking(s)
      e == h.ev
      t == h.tool
      r == CASE e = "SessionStart" ->
                  IF s \in {"Starting", "Exited"} THEN <<"Idle", a>> ELSE <<s, a>>
             [] e = "UserPromptSubmit" -> <<"Working", a>>
             [] e = "PreToolUse" /\ t = Q -> <<"AwaitingQuestion", a \cup {Q}>>
             [] e = "PreToolUse" /\ was -> <<s, a>>
             [] e = "PostToolUse" /\ was ->
                  IF t \in a
                  THEN IF a \ {t} = {} /\ ~keepAsking THEN <<"Working", {}>> ELSE <<s, a \ {t}>>
                  ELSE <<s, a>>
             [] e \in {"PreToolUse", "PostToolUse"} -> <<"Working", a>>
             [] e = "PermissionRequest" /\ Codex /\ AutoReview ->
                  <<IF was THEN s ELSE "Working", a>>
             [] e = "PermissionRequest" ->
                  <<"AwaitingPermission",
                    IF t = NoTool THEN {}
                    ELSE IF t # Q THEN (IF Opencode THEN a ELSE a \ {Q}) \cup {t}
                    ELSE a \cup {t}>>
             [] e = "Notification" /\ was -> <<s, a>>
             [] e = "Notification" /\ h.note = "permission_prompt" -> <<"AwaitingPermission", a>>
             [] e = "Notification" /\ h.note = "idle_prompt" -> <<"Idle", a>>
             [] e \in {"Stop", "Interrupt"} -> <<"Idle", a>>
             [] e = "SessionEnd" -> <<"Exited", a>>
             [] OTHER -> <<s, a>>
  IN <<r[1], IF Asking(r[1]) THEN r[2] ELSE {}>>

\* publish, :1392: entering an ask bumps entry.ask.
Gen(before, after) == IF Asking(after) /\ ~Asking(before) THEN askGen + 1 ELSE askGen

\* settles, with note_input's screen check: only a mirrored screen (claude's, an embedded codex's)
\* arms a settle, on Working or an ask. A codex over its app-server and opencode have none, so quiet
\* never idles them: their hooks and the app-server end a turn.
Settles(s) == Screen /\ (s = "Working" \/ Asking(s))

\* note_input: arms (or re-arms) the settle; leaves it alone when the state doesn't settle.
NoteInput(s) == IF Settles(s) THEN "armed" ELSE settle

\* fold_turn: a prompt, or a fold from rest into a turn, starts a turn (entry.turn bumps).
TurnStarts(h, before, after) == h.ev = "UserPromptSubmit" \/ (~MidTurn(before) /\ MidTurn(after))

\* apply: entry.signals bumps, startup_prompt is taken (unprompt), then fold.
S0 == IF startup # "no" /\ state = "AwaitingPermission" THEN startup ELSE state
KeepAsking == OverServer /\ HasOpenApproval(askGen)
Apply(h) ==
  LET r == Fold(S0, asks, h, KeepAsking)
  IN /\ state' = r[1]
     /\ asks' = r[2]
     /\ deferred' = IF Codex /\ ~Remote /\ AutoReview THEN
                      IF ~MidTurn(r[1]) THEN {}
                      ELSE IF h.ev = "PermissionRequest" /\ h.tool # NoTool THEN deferred \cup {h.tool}
                      ELSE IF h.ev = "PostToolUse" THEN deferred \ {h.tool}
                      ELSE deferred
                    ELSE deferred
     /\ askGen' = Gen(state, r[1])
     /\ startup' = "no"
     /\ signalled' = TRUE
     /\ settle' = IF settle = "armed" THEN "stale" ELSE settle

Deliver ==
  /\ pipe # <<>>
  /\ \E i \in IF Async THEN 1..Len(pipe) ELSE {1}:
       LET h == pipe[i]
       IN /\ Apply(h)
          /\ ending' = IF ending = "live" /\ TurnStarts(h, state, Fold(S0, asks, h, KeepAsking)[1])
                       THEN "stale" ELSE ending
          /\ completed' = IF completed = "current" /\ TurnStarts(h, state, Fold(S0, asks, h, KeepAsking)[1])
                          THEN "passed" ELSE completed
          /\ pipe' = SubSeq(pipe, 1, i - 1) \o SubSeq(pipe, i + 1, Len(pipe))
  /\ UNCHANGED <<phase, started, running, reviewing, open, asked, allowed, first, answering, delivered,
                 seen, resolving, turns, idleNoted, waitOwed>>

\* settle: 2 s with no output and no signal since the last input idles it, once the screen
\* shows claude's input box or an embedded codex's composer (read_screen; with no screen no
\* settle runs); 30 s since that input gives up. Until then a prompt on screen leaves it
\* armed (no step here), since the box can paint late after an Esc. Output under that box
\* while an ask is open is the answered call running (close_ask, as answered() does), and the
\* settle goes on. codex's composer shows through a turn, an approval takes its place.
Quiet == phase \in {"flash", "trust", "boot", "prompt"} \/ open # {}
Boxed == CASE Claude -> phase = "prompt" /\ open = {}
           [] OTHER -> open = {} /\ phase # "trust"
AnswerShown == settle = "armed" /\ Screen /\ Asking(state) /\ ~Quiet /\ open = {}
SettleWake ==
  /\ settle # "off"
  /\ \/ /\ ~AnswerShown
        /\ settle' = "off"
        /\ IF settle = "armed" /\ Settles(state) /\ Quiet /\ Boxed
           THEN state' = "Idle" /\ asks' = {}
           ELSE UNCHANGED <<state, asks>>
        /\ UNCHANGED startup
     \/ /\ AnswerShown
        /\ state' = IF startup = "no" THEN "Working"
                    ELSE IF state = "AwaitingPermission" THEN startup ELSE state
        /\ asks' = IF startup # "no" THEN asks ELSE {}
        /\ startup' = "no"
        /\ UNCHANGED settle
  /\ UNCHANGED <<phase, started, running, reviewing, open, asked, allowed, deferred, askGen, pipe, first,
                 answering, delivered, seen, resolving, turns, idleNoted, completed, ending, waitOwed>>

\* startup_prompt(showing): a prompt covers Starting, or a codex idle at its composer before any
\* hook; its end goes back to what it covered (unprompt).
Covers(s) == s = "Starting" \/ (s = "Idle" /\ ~signalled)
Prompt(showing, s, u) ==
  IF showing
  THEN IF u = "no" /\ Covers(s) THEN <<"AwaitingPermission", s>> ELSE <<s, u>>
  ELSE IF u # "no"
       THEN <<IF s = "AwaitingPermission" THEN u ELSE s, "no">>
       ELSE <<s, u>>

\* first_prompt's loop, spawn.rs: startup_prompt(covered) each poll; codex's read is codex_dialog.
Covered == phase = "trust" \/ open # {}
StartupEffect == Prompt(Covered, state, startup)
StartupPoll ==
  /\ first = "owed"
  /\ StartupEffect # <<state, startup>>
  /\ state' = StartupEffect[1]
  /\ startup' = StartupEffect[2]
  /\ askGen' = Gen(state, StartupEffect[1])
  /\ UNCHANGED <<phase, started, running, reviewing, open, asked, allowed, asks, deferred, settle, pipe,
                 first, answering, delivered, seen, resolving, turns, idleNoted, completed, ending, waitOwed>>

\* watch_codex_tui, pty_agents.rs: until codex's first hook, each poll reads its screen. A dialog
\* (codex_dialog: a numbered choice where the composer was; an approval is one too) is a startup
\* prompt, the composer (codex_ready) ends one, and the composer is the TUI up (tui_up).
\* watch_claude_startup: until claude's first hook, while no first prompt is owed (first_prompt's
\* loop reads the screen then), a choice over its input box is a startup prompt.
Watching == (Codex \/ (Claude /\ first = "sent")) /\ ~signalled
            /\ (startup # "no" \/ state \in {"Starting", "Idle"})
Dialog == phase = "trust" \/ open # {}
Composer == phase \in {"flash", "prompt", "turn"} /\ open = {}
TuiUp(r) == IF r[1] = "Starting" \/ (r[2] # "no" /\ r[1] = "AwaitingPermission")
            THEN <<"Idle", "no">> ELSE r
WatchEffect ==
  IF Claude THEN Prompt(Dialog, state, startup)
  ELSE LET r == IF Dialog \/ Composer THEN Prompt(Dialog, state, startup) ELSE <<state, startup>>
       IN IF Composer THEN TuiUp(r) ELSE r
WatchPoll ==
  /\ Watching
  /\ WatchEffect # <<state, startup>>
  /\ state' = WatchEffect[1]
  /\ startup' = WatchEffect[2]
  /\ askGen' = Gen(state, WatchEffect[1])
  /\ asks' = IF Asking(WatchEffect[1]) THEN asks ELSE {}
  /\ UNCHANGED <<phase, started, running, reviewing, open, asked, allowed, deferred, settle, pipe, first,
                 answering, delivered, seen, resolving, turns, idleNoted, completed, ending, waitOwed>>

\* watch_codex_deferred_ask -> promote_deferred_ask (embedded codex under auto_review):
\* once codex_dialog appears on screen while a deferred ask is pending, enter AwaitingPermission.
PromoteDeferred ==
  /\ Codex /\ ~Remote /\ AutoReview /\ deferred # {} /\ ~Asking(state) /\ MidTurn(state) /\ open # {}
  /\ state' = "AwaitingPermission"
  /\ asks' = asks \cup deferred
  /\ deferred' = {}
  /\ askGen' = askGen + 1
  /\ UNCHANGED <<phase, started, running, reviewing, open, asked, allowed, startup, settle, pipe, first,
                 answering, delivered, seen, resolving, turns, idleNoted, completed, ending, waitOwed>>

Emit(hs) == Len(pipe) + Len(hs) <= MaxPipe /\ pipe' = pipe \o hs

\* claude and codex wait for each hook command, and the command waits for the server's reply
\* (hook.rs:109, `report` awaits report_agent_signal), so in order the agent's next step comes after
\* the server folded its last hook. Async: a hook past REPORT_BUDGET (500 ms) lets the agent go
\* on while the server may still fold it later, behind newer hooks on other connections.
AgentReady == Async \/ pipe = <<>>

\* idle(), spawn.rs:1649: paste once it is Idle at its input box. codex fires no hook before its
\* first turn, so its launch pastes after a quiet spell while still Starting (:1698).
CanPaste == phase = "prompt" /\ open = {} /\
            (state = "Idle" \/ (Codex /\ state = "Starting"))
\* codex sends SessionStart with its first turn; opencode makes its session (session.created)
\* with the first prompt, after its plugin's ready went out at Boot.
PromptHooks == IF (Codex /\ ~started) \/ (Opencode /\ turns = 0)
               THEN <<Hook("SessionStart", NoTool, ""), Hook("UserPromptSubmit", NoTool, "")>>
               ELSE <<Hook("UserPromptSubmit", NoTool, "")>>
SendFirst ==
  /\ AgentReady
  /\ first = "owed" /\ CanPaste /\ turns < MaxTurns
  /\ Emit(PromptHooks)
  /\ phase' = "turn" /\ started' = TRUE /\ asked' = {} /\ first' = "sent" /\ turns' = turns + 1
  /\ waitOwed' = Opencode
  /\ UNCHANGED <<running, reviewing, open, allowed, state, asks, deferred, askGen, startup, settle,
                 answering, delivered, seen, resolving, idleNoted, completed, ending>>

\* answered(terminal_id, ask), pty_agents.rs, then note_input (prompts.rs choose_on_screen). It
\* acts only on the ask answer_screen read (entry.ask unchanged) while one ask at most is open. A
\* startup prompt goes back to Starting (unprompt), for SessionStart to idle; any other ask clears.
AnswerLands ==
  /\ answering # -1
  /\ LET own == askGen = answering /\ Asking(state) /\ Cardinality(asks) <= 1
         back == own /\ startup # "no"
         clear == own /\ startup = "no"
         s1 == IF clear THEN "Working"
               ELSE IF back /\ state = "AwaitingPermission" THEN startup ELSE state
     IN /\ state' = s1
        /\ asks' = IF clear THEN {} ELSE asks
        /\ startup' = IF back THEN "no" ELSE startup
        /\ settle' = IF Settles(s1) THEN "armed" ELSE settle
  /\ answering' = -1
  /\ UNCHANGED <<phase, started, running, reviewing, open, asked, allowed, deferred, askGen, pipe, first,
                 delivered, seen, resolving, turns, idleNoted, completed, ending, waitOwed>>

\* codex_remote.rs requested -> pty_agents.rs remote_ask: accepts requests from any thread in this
\* terminal's app-server (main thread and sub-agents). If not already asking (deferred under
\* AutoReview, or closed by an earlier resolve), enters AwaitingPermission. Tracks open approvals
\* on the remote by request id rather than matching tool keys against entry.asks.
RequestSeen(t) ==
  /\ OverServer /\ AgentReady
  /\ t \in open /\ t \notin delivered
  /\ delivered' = delivered \cup {t}
  /\ LET was == Asking(state)
         s1 == IF was THEN state ELSE "AwaitingPermission"
         g1 == Gen(state, s1)
     IN /\ state' = s1
        /\ askGen' = g1
        /\ seen' = seen \cup {<<t, ReqKey(t), g1>>}
  /\ UNCHANGED <<phase, started, running, reviewing, open, asked, allowed, asks, deferred, startup,
                 settle, pipe, first, answering, resolving, turns, idleNoted, completed, ending, waitOwed>>

\* serverRequest/resolved, on the remote's own connection, matched by request id before the ours
\* check (notified -> approval_resolved): closes the ask iff no other approval in that ask remains
\* open on the app-server connection.
ResolvedLands ==
  /\ \E r \in resolving:
       LET rest == seen \cup (resolving \ {r})
           remaining == \E other \in rest: other[3] = r[3]
       IN /\ resolving' = resolving \ {r}
          /\ IF Asking(state) /\ askGen = r[3] /\ ~remaining
             THEN /\ state' = IF startup # "no" THEN startup ELSE "Working"
                  /\ asks' = IF startup # "no" THEN asks ELSE {}
                  /\ startup' = "no"
             ELSE UNCHANGED <<state, asks, startup>>
  /\ UNCHANGED <<phase, started, running, reviewing, open, asked, allowed, deferred, askGen, settle,
                 pipe, first, answering, delivered, seen, turns, idleNoted, completed, ending, waitOwed>>

\* codex_remote.rs notified's turn/completed, on the remote's own connection, in any order with the
\* hooks: it keeps the turn id the notification names and arms a 5 s timer (TURN_HOOK_WAIT).
RemoteHears ==
  /\ completed # "no" /\ ending = "none"
  /\ completed' = "no" /\ ending' = IF completed = "passed" THEN "stale" ELSE "live"
  /\ UNCHANGED <<phase, started, running, reviewing, open, asked, allowed, state, asks, deferred, askGen,
                 startup, settle, pipe, first, answering, delivered, seen, resolving, turns, idleNoted,
                 waitOwed>>

\* remote_turn_ended: when the timer fires, an agent whose last hook was of that turn and not Idle
\* gets an Interrupt signal through apply, as a turn its hooks never ended.
RemoteTurnEnded ==
  /\ ending # "none"
  /\ ending' = "none"
  /\ IF ending = "live" /\ state # "Idle"
     THEN Apply(Hook("Interrupt", NoTool, ""))
     ELSE UNCHANGED <<state, asks, deferred, askGen, startup, signalled, settle>>
  /\ UNCHANGED <<phase, started, running, reviewing, open, asked, allowed, pipe, first, answering,
                 delivered, seen, resolving, turns, idleNoted, completed, waitOwed>>

\* opencode_plugin.js settle: once session.wait says the last run is over and 2 s pass with no newer
\* run or prompt, the plugin reports hyprlayer.idle, which trim_opencode makes a Stop.
PluginIdle ==
  /\ Opencode /\ waitOwed /\ phase = "prompt"
  /\ Emit(<<Hook("Stop", NoTool, "")>>)
  /\ waitOwed' = FALSE
  /\ UNCHANGED <<phase, started, running, reviewing, open, asked, allowed, state, asks, deferred, askGen,
                 startup, settle, first, answering, delivered, seen, resolving, turns, idleNoted,
                 completed, ending>>

(* ---------------- The agent, its person and its spawner ---------------- *)

\* codex (0.174) draws its folder-trust or hook-review dialog over the composer it drew first.
CodexDraws ==
  /\ phase = "flash"
  /\ phase' = "trust"
  /\ UNCHANGED <<started, running, reviewing, open, asked, allowed, state, asks, deferred, askGen,
                 startup, settle, pipe, first, answering, delivered, seen, resolving, turns, idleNoted,
                 completed, ending, waitOwed>>

\* The person answers the startup prompt by typing in the tab (terminals.rs:281 note_input). codex
\* goes back to its composer, with no hook until its first turn.
PersonTrust ==
  /\ AgentReady
  /\ phase = "trust"
  /\ phase' = IF Codex THEN "prompt" ELSE "boot"
  /\ settle' = NoteInput(state)
  /\ UNCHANGED <<started, running, reviewing, open, asked, allowed, state, asks, deferred, askGen,
                 startup, pipe, first, answering, delivered, seen, resolving, turns, idleNoted,
                 completed, ending, waitOwed>>

\* answer_screen: choose_with picks an option and returns once the prompt is gone (prompts.rs:488).
\* The screen must show a numbered prompt while the agent reads as asking (:445), and `choice`
\* (:65) takes only a bare "Yes" or a "No..." option: claude's own trust prompt offers neither one
\* that lets it go on, but a startup prompt such as its custom API key one ("Yes" / "No
\* (recommended)") does. Trust = TRUE stands for such a prompt.
SpawnerTrust ==
  /\ AgentReady
  /\ SpawnerAnswers /\ ~Codex /\ phase = "trust" /\ Asking(state) /\ answering = -1
  /\ phase' = "boot"
  /\ answering' = askGen
  /\ UNCHANGED <<started, running, reviewing, open, asked, allowed, state, asks, deferred, askGen,
                 startup, settle, pipe, first, delivered, seen, resolving, turns, idleNoted, completed,
                 ending, waitOwed>>

\* claude starts its session once the startup prompt is gone; opencode's plugin reports ready
\* (hyprlayer.ready) once the server it runs in is up.
Boot ==
  /\ AgentReady
  /\ phase = "boot"
  /\ Emit(<<Hook("SessionStart", NoTool, "")>>)
  /\ phase' = "prompt" /\ started' = TRUE
  /\ UNCHANGED <<running, reviewing, open, asked, allowed, state, asks, deferred, askGen, startup, settle,
                 first, answering, delivered, seen, resolving, turns, idleNoted, completed, ending,
                 waitOwed>>

\* The person types a prompt.
PersonPrompt ==
  /\ AgentReady
  /\ phase = "prompt" /\ open = {} /\ turns < MaxTurns /\ (started \/ Codex)
  /\ Emit(PromptHooks)
  /\ phase' = "turn" /\ started' = TRUE /\ asked' = {} /\ turns' = turns + 1
  /\ settle' = NoteInput(state)
  /\ waitOwed' = Opencode
  /\ UNCHANGED <<running, reviewing, open, allowed, state, asks, deferred, askGen, startup, first,
                 answering, delivered, seen, resolving, idleNoted, completed, ending>>

CanStartTool(t) == phase = "turn" /\ t \notin running /\ t \notin asked /\
                   ((open = {} /\ reviewing = {}) \/ (t \in SubTools /\ Parallel)) /\
                   (Parallel \/ running = {})

ToolStart(t) ==
  /\ AgentReady
  /\ t \in PermTools /\ CanStartTool(t)
  /\ Emit(<<Hook("PreToolUse", t, "")>>)
  /\ running' = running \cup {t}
  /\ UNCHANGED <<phase, started, reviewing, open, asked, allowed, state, asks, deferred, askGen, startup,
                 settle, first, answering, delivered, seen, resolving, turns, idleNoted, completed,
                 ending, waitOwed>>

\* claude's AskUserQuestion: its PreToolUse is the ask. opencode's form.created is its question's.
AskQuestion ==
  /\ AgentReady
  /\ (Claude \/ Opencode) /\ CanStartTool(Q)
  /\ Emit(<<Hook("PreToolUse", Q, "")>>)
  /\ running' = running \cup {Q} /\ open' = open \cup {Q} /\ asked' = asked \cup {Q}
  /\ UNCHANGED <<phase, started, reviewing, allowed, state, asks, deferred, askGen, startup, settle, first,
                 answering, delivered, seen, resolving, turns, idleNoted, completed, ending, waitOwed>>

\* A permission prompt: PermissionRequest, and for claude maybe its permission_prompt Notification.
\* Under Codex AutoReview, the call either routes to Guardian (reviewing) or goes straight to the
\* person (open, as a sub-agent's command does under untrusted policy).
AskPermission(t) ==
  /\ AgentReady
  /\ t \in PermTools /\ t \in running /\ t \notin asked
  /\ asked' = asked \cup {t}
  /\ IF Codex /\ AutoReview THEN
       /\ Emit(<<Hook("PermissionRequest", t, "")>>)
       /\ \/ (reviewing' = reviewing \cup {t} /\ UNCHANGED open)
          \/ (open' = open \cup {t} /\ UNCHANGED reviewing)
     ELSE
       /\ \E n \in IF Claude THEN {FALSE, TRUE} ELSE {FALSE}:
            Emit(<<Hook("PermissionRequest", t, "")>> \o
                 (IF n THEN <<Hook("Notification", NoTool, "permission_prompt")>> ELSE <<>>))
       /\ open' = open \cup {t} /\ UNCHANGED reviewing
  /\ UNCHANGED <<phase, started, running, allowed, state, asks, deferred, askGen, startup, settle, first,
                 answering, delivered, seen, resolving, turns, idleNoted, completed, ending, waitOwed>>

\* Guardian settles a reviewed call itself (approved -> tool runs; denied -> no PostToolUse).
AutoSettle(t) ==
  /\ Codex /\ AutoReview /\ AgentReady /\ t \in reviewing
  /\ reviewing' = reviewing \ {t}
  /\ \/ (allowed' = allowed \cup {t} /\ UNCHANGED running)
     \/ (running' = running \ {t} /\ UNCHANGED allowed)
  /\ UNCHANGED <<phase, started, open, asked, state, asks, deferred, askGen, startup, settle, pipe, first,
                 answering, delivered, seen, resolving, turns, idleNoted, completed, ending, waitOwed>>

\* Guardian hands an ask over late to the person.
Handover(t) ==
  /\ Codex /\ AutoReview /\ AgentReady /\ t \in reviewing
  /\ reviewing' = reviewing \ {t}
  /\ open' = open \cup {t}
  /\ UNCHANGED <<phase, started, running, asked, allowed, state, asks, deferred, askGen, startup, settle,
                 pipe, first, answering, delivered, seen, resolving, turns, idleNoted, completed, ending,
                 waitOwed>>

\* An answer to a call's approval: the app-server resolves the request the remote holds. The TUI
\* shows the request the app-server sends every client, the remote among them, so no answer comes
\* before the remote has it.
Shown(t) == ~OverServer \/ t \in delivered
Resolve(ts) == /\ resolving' = resolving \cup {r \in seen: r[1] \in ts}
               /\ seen' = {r \in seen: r[1] \notin ts}
               /\ delivered' = delivered \ ts

\* The person allows a call or answers the question; the call goes on to its PostToolUse.
\* opencode says so (permission.replied, form.replied), which the plugin sends carrying the ask
\* it answers, so trim_opencode names the call as its PermissionRequest did.
PersonAllow(t) ==
  /\ AgentReady
  /\ t \in open /\ Shown(t)
  /\ open' = open \ {t} /\ allowed' = allowed \cup {t}
  /\ settle' = NoteInput(state)
  /\ IF Opencode THEN Emit(<<Hook("PostToolUse", t, "")>>) ELSE UNCHANGED pipe
  /\ Resolve({t})
  /\ UNCHANGED <<phase, started, running, reviewing, asked, state, asks, deferred, askGen, startup, first,
                 answering, turns, idleNoted, completed, ending, waitOwed>>

\* An engine whose asks a spawner answers only through a hold (prompts.rs hook_backed): a codex
\* over its app-server and opencode mirror no screen, so answer_screen refuses them otherwise.
HookBacked == OverServer \/ Opencode

\* A permission ask a hold keeps for the spawner (permission_holds.rs Hold): claude's and opencode's
\* PermissionRequest hook opens it once folded (mod.rs hold_permission), a codex app-server's
\* approval request once the remote has it (codex_remote.rs requested -> hold), in the ask they came
\* in. A question or a plan approval is never held. A hold goes once its ask ends or a newer one
\* opens, or its call finishes (permission_holds::settle, in apply and emit).
Held(t) ==
  /\ t # Q /\ (Claude \/ HookBacked)
  /\ Asking(state)
  /\ IF OverServer
     THEN \E r \in seen: r[1] = t /\ r[3] = askGen
     ELSE t \in asks

\* The spawner allows it on screen through answer_prompt (choose_on_screen); answered() and
\* note_input follow as AnswerLands. Only a prompt no hold keeps, on an engine with a screen:
\* claude's question, an embedded codex's approval.
SpawnerAllow(t) ==
  /\ AgentReady
  /\ SpawnerAnswers /\ ~HookBacked /\ (Codex \/ t = Q)
  /\ t \in open /\ Shown(t) /\ Asking(state) /\ answering = -1
  /\ open' = open \ {t} /\ allowed' = allowed \cup {t}
  /\ answering' = askGen
  /\ Resolve({t})
  /\ UNCHANGED <<phase, started, running, reviewing, asked, state, asks, deferred, askGen, startup, settle,
                 pipe, first, turns, idleNoted, completed, ending, waitOwed>>

ToolEnd(t) ==
  /\ AgentReady
  /\ t \in running /\ t \notin open /\ t \notin reviewing
  /\ Emit(<<Hook("PostToolUse", t, "")>>)
  /\ running' = running \ {t} /\ allowed' = allowed \ {t}
  /\ UNCHANGED <<phase, started, reviewing, open, asked, state, asks, deferred, askGen, startup, settle,
                 first, answering, delivered, seen, resolving, turns, idleNoted, completed, ending,
                 waitOwed>>

\* A declined call or an Esc on a prompt. claude ends the turn and fires no hook (the settle
\* idles it); codex either aborts the turn with Interrupt or, if CodexDeclineContinues, goes on
\* without the call and fires nothing for it. opencode 2.5.1 replies (reject), fails the call
\* and interrupts the run, in that order. A spawner declines here only claude's question, on its
\* screen; a held permission ask it declines through its hold (SpawnerHeld).
DeclineHooks(t) ==
  CASE Claude -> <<>>
    [] Codex -> <<Hook("Interrupt", NoTool, "")>>
    [] Opencode -> <<Hook("PostToolUse", t, ""), Hook("PostToolUse", t, ""),
                     Hook("Interrupt", NoTool, "")>>
DeclineEnds(t, by) ==
  /\ phase' = "prompt" /\ running' = {} /\ reviewing' = {} /\ open' = {} /\ allowed' = {}
  /\ IF Claude THEN UNCHANGED pipe ELSE Emit(DeclineHooks(t))
  /\ Resolve(AllTools)
  /\ completed' = IF OverServer THEN "current" ELSE completed
  /\ IF by = "person"
     THEN settle' = NoteInput(state) /\ UNCHANGED answering
     ELSE answering' = askGen /\ UNCHANGED settle
Decline(t) ==
  /\ AgentReady
  /\ t \in open /\ Shown(t)
  /\ \E by \in IF SpawnerAnswers /\ Asking(state) /\ answering = -1 /\ Claude /\ t = Q
               THEN {"person", "spawner"} ELSE {"person"}:
       \/ DeclineEnds(t, by)
       \/ /\ Codex /\ CodexDeclineContinues /\ by = "person"
          /\ open' = open \ {t} /\ running' = running \ {t}
          /\ settle' = NoteInput(state)
          /\ Resolve({t})
          /\ UNCHANGED <<phase, reviewing, pipe, answering, allowed, completed>>
  /\ UNCHANGED <<started, asked, state, asks, deferred, askGen, startup, first, turns, idleNoted, ending,
                 waitOwed>>

\* The spawner answers a held ask (prompts.rs answer_held): decide hands the hold its decision, and
\* answered() runs right after, with no note_input. claude's hook prints it; codex's remote sends
\* the app-server accept or decline, which then resolves the request; opencode's plugin replies
\* with it (permission.replied, sent with the ask it answers). On a deny, claude and codex go on
\* with the turn without the call (no interrupt is asked); opencode fails the call and interrupts.
SpawnerHeld(t) ==
  /\ AgentReady
  /\ SpawnerAnswers /\ t \in open /\ Held(t) /\ answering = -1
  /\ LET moreOpen == IF OverServer THEN HasOtherApproval(askGen, t) ELSE Cardinality(asks) > 1
     IN /\ state' = IF moreOpen THEN state ELSE "Working"
        /\ asks' = IF moreOpen THEN asks ELSE {}
  /\ \/ /\ open' = open \ {t} /\ allowed' = allowed \cup {t}
        /\ IF Opencode THEN Emit(<<Hook("PostToolUse", t, "")>>) ELSE UNCHANGED pipe
        /\ Resolve({t})
        /\ UNCHANGED <<phase, running, reviewing, completed>>
     \/ /\ ~Opencode
        /\ open' = open \ {t} /\ running' = running \ {t}
        /\ Resolve({t})
        /\ UNCHANGED <<phase, reviewing, pipe, allowed, completed>>
     \/ /\ Opencode
        /\ phase' = "prompt" /\ running' = {} /\ reviewing' = {} /\ open' = {} /\ allowed' = {}
        /\ Emit(DeclineHooks(t))
        /\ Resolve(AllTools)
        /\ UNCHANGED completed
  /\ UNCHANGED <<started, asked, deferred, askGen, startup, settle, first, answering, turns, idleNoted,
                 ending, waitOwed>>

TurnEnds ==
  /\ AgentReady
  /\ phase = "turn" /\ running = {} /\ reviewing = {} /\ open = {}
  /\ Emit(<<Hook("Stop", NoTool, "")>>)
  /\ phase' = "prompt"
  /\ completed' = IF OverServer THEN "current" ELSE completed
  /\ UNCHANGED <<started, running, reviewing, open, asked, allowed, state, asks, deferred, askGen,
                 startup, settle, first, answering, delivered, seen, resolving, turns, idleNoted, ending,
                 waitOwed>>

\* Esc mid-turn, by the person or a spawner's interrupt (spawn.rs:1530 note_input). Once
\* opencode's run is interrupted, its plugin marks a reply to an ask still open as outside the
\* run (busy: false), and trim_opencode drops it.
Interrupt ==
  /\ AgentReady
  /\ phase = "turn"
  /\ IF Claude THEN UNCHANGED pipe ELSE Emit(<<Hook("Interrupt", NoTool, "")>>)
  /\ phase' = "prompt" /\ running' = {} /\ reviewing' = {} /\ open' = {} /\ allowed' = {}
  /\ settle' = NoteInput(state)
  /\ Resolve(AllTools)
  /\ completed' = IF OverServer THEN "current" ELSE completed
  /\ UNCHANGED <<started, asked, state, asks, deferred, askGen, startup, first, answering, turns,
                 idleNoted, ending, waitOwed>>

\* claude's idle_prompt Notification, after a minute at its input box: long after any settle
\* (2 s, SETTLE_QUIET) has run.
IdleNotice ==
  /\ AgentReady
  /\ Claude /\ phase = "prompt" /\ started /\ ~idleNoted /\ settle = "off"
  /\ Emit(<<Hook("Notification", NoTool, "idle_prompt")>>)
  /\ idleNoted' = TRUE
  /\ UNCHANGED <<phase, started, running, reviewing, open, asked, allowed, state, asks, deferred, askGen,
                 startup, settle, first, answering, delivered, seen, resolving, turns, completed, ending,
                 waitOwed>>

Next ==
  \/ Deliver \/ RemoteTurnEnded
  \/ /\ \/ SettleWake \/ StartupPoll \/ WatchPoll \/ PromoteDeferred \/ SendFirst \/ AnswerLands
        \/ ResolvedLands \/ CodexDraws \/ PersonTrust \/ SpawnerTrust \/ Boot \/ PersonPrompt
        \/ AskQuestion \/ TurnEnds \/ Interrupt \/ IdleNotice \/ RemoteHears \/ PluginIdle
        \/ \E t \in AllTools: ToolStart(t) \/ AskPermission(t) \/ AutoSettle(t) \/ Handover(t)
                              \/ PersonAllow(t) \/ SpawnerAllow(t) \/ SpawnerHeld(t) \/ ToolEnd(t)
                              \/ Decline(t) \/ RequestSeen(t)
     /\ UNCHANGED signalled
  \/ (turns = MaxTurns /\ phase = "prompt" /\ UNCHANGED vars)

Spec == Init /\ [][Next]_vars

(* ---------------- The rules ---------------- *)

\* Nothing left to change the state: every hook folded, no settle armed, no answer landing,
\* every open remote ask delivered, no embedded deferred ask waiting on a dialog,
\* and first_prompt's loop has nothing left to do.
Quiescent ==
  /\ pipe = <<>> /\ settle = "off" /\ answering = -1 /\ resolving = {} /\ allowed = {}
  /\ reviewing = {}
  /\ (OverServer => open \subseteq delivered)
  /\ ~(Codex /\ ~Remote /\ AutoReview /\ deferred # {} /\ ~Asking(state) /\ MidTurn(state) /\ open # {})
  /\ ~(first = "owed" /\ StartupEffect # <<state, startup>>)
  /\ ~(first = "owed" /\ CanPaste /\ turns < MaxTurns)
  /\ ~(Watching /\ WatchEffect # <<state, startup>>)

\* An ask waiting for a person (main thread or sub-agent, direct or late handover) is always shown.
PersonAskShown ==
  Quiescent /\ open # {} => Asking(state)

\* While Guardian is reviewing and no ask waits for a person, the agent never shows asking.
AutoReviewSilent ==
  pipe = <<>> /\ resolving = {} /\ open = {} /\ reviewing # {} => ~Asking(state)

\* The agent shows asking exactly while one of its calls' asks is open.
AskingIffAsk ==
  Quiescent /\ phase \in {"prompt", "turn"} => (Asking(state) <=> open # {})

\* At its input box with no turn running, it reads Idle: never Working or asking.
IdleAfterStop ==
  Quiescent /\ phase = "prompt" /\ started => state = "Idle"

\* While a turn runs it never reads Idle.
BusyWhileTurn ==
  Quiescent /\ phase = "turn" => MidTurn(state)

\* Once a call's ask was allowed and the call runs on, with nothing left to fold, it doesn't
\* read asking, though its PostToolUse comes only when the call ends.
AnsweredNotAsking ==
  pipe = <<>> /\ settle = "off" /\ answering = -1 /\ resolving = {} /\ phase = "turn" /\ open = {}
    /\ allowed # {}
    => ~Asking(state)

\* A launch's first prompt is pasted once the agent is at its input box.
FirstPromptLands ==
  Quiescent /\ phase = "prompt" /\ turns < MaxTurns => first = "sent"

\* While a startup dialog is up, it reads asking: the person must answer it (finding 21).
StartupDialogAsks ==
  Quiescent /\ phase = "trust" => state = "AwaitingPermission"

\* A codex back at its composer from an answered startup dialog, before its first turn, reads Idle.
AnsweredDialogIdles ==
  Quiescent /\ Codex /\ phase \in {"flash", "prompt"} /\ turns = 0 => state = "Idle" /\ startup = "no"

\* Not a rule: it must FAIL, which shows an ask is raised, allowed and folded away in a settled
\* state, so AskingIffAsk does not pass for want of one.
NeverAnswered == ~(Quiescent /\ phase = "turn" /\ askGen > 0 /\ open = {} /\ state = "Working")
================================================================================
