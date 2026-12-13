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
(* no first prompt owed is watched the same way (watch_claude_startup).           *)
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
\* opencode's question is a form (form.created), folded as claude's AskUserQuestion.
AllTools == IF Claude \/ Opencode THEN Tools \cup {Q} ELSE Tools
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
  open,       \* asks on its screen
  asked,      \* tool calls that asked this turn (each asks at most once)
  allowed,    \* calls whose ask was allowed or answered and whose PostToolUse isn't sent yet
  state,      \* entry.agent.state
  asks,       \* entry.asks
  askGen,     \* entry.ask: bumps when publish sees the agent start asking
  startup,    \* entry.startup_prompt: "no", or the state the prompt covers
  signalled,  \* entry.signals > 0
  settle,     \* entry.settle: "off", "armed", or "stale" (a signal came after the arm)
  pipe,       \* hooks sent and not yet folded, oldest first
  first,      \* the first prompt: "owed" while first_prompt's loop runs, then "sent"
  answering,  \* a spawner's answer_screen between choose_with and answered(): its ask gen, or -1
  seen,       \* approvals the remote holds (CodexRemote approvals): <<call, the ask gen it came in>>
  resolving,  \* their serverRequest/resolved, sent and not yet folded
  turns, idleNoted

vars == <<phase, started, running, open, asked, allowed, state, asks, askGen, startup, signalled, settle,
          pipe, first, answering, seen, resolving, turns, idleNoted>>

Asking(s) == s \in {"AwaitingPermission", "AwaitingQuestion"}
MidTurn(s) == s \in {"Working", "AwaitingPermission", "AwaitingQuestion"}

TypeOK ==
  /\ phase \in {"flash", "trust", "boot", "prompt", "turn"}
  /\ started \in BOOLEAN
  /\ running \subseteq AllTools /\ open \subseteq AllTools /\ asked \subseteq AllTools
  /\ allowed \subseteq AllTools
  /\ state \in States
  /\ asks \subseteq AllTools
  /\ startup \in {"no", "Starting", "Idle"}
  /\ signalled \in BOOLEAN
  /\ settle \in {"off", "armed", "stale"}
  /\ Len(pipe) <= MaxPipe
  /\ first \in {"owed", "sent"}
  /\ answering \in {-1} \cup Nat
  /\ seen \subseteq AllTools \X Nat /\ resolving \subseteq AllTools \X Nat

Init ==
  /\ phase = CASE Claude /\ Trust -> "trust"
              [] Codex /\ CodexDialog -> "flash"
              [] Codex -> "prompt"
              [] OTHER -> "boot"
  /\ started = FALSE /\ running = {} /\ open = {} /\ asked = {} /\ allowed = {}
  /\ state = "Starting" /\ asks = {} /\ askGen = 0 /\ startup = "no" /\ signalled = FALSE
  /\ settle = "off"
  /\ pipe = <<>> /\ first = (IF Prompted THEN "owed" ELSE "sent") /\ answering = -1 /\ seen = {} /\ resolving = {}
  /\ turns = 0 /\ idleNoted = FALSE

(* ---------------- The server ---------------- *)

\* fold, pty_agents.rs:1425; the asks clear at its end, :1557.
Fold(s, a, h) ==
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
                  THEN IF a \ {t} = {} THEN <<"Working", {}>> ELSE <<s, a \ {t}>>
                  ELSE <<s, a>>
             [] e \in {"PreToolUse", "PostToolUse"} -> <<"Working", a>>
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

\* publish, :1022: entering an ask bumps entry.ask.
Gen(before, after) == IF Asking(after) /\ ~Asking(before) THEN askGen + 1 ELSE askGen

\* settles: without a screen (a codex over its app-server, opencode) only Working settles.
Settles(s) == s = "Working" \/ (Asking(s) /\ Screen)

\* note_input, :1059: arms (or re-arms) the settle; leaves it alone when the state doesn't settle.
NoteInput(s) == IF Settles(s) THEN "armed" ELSE settle

\* apply, :707: entry.signals bumps, startup_prompt is taken (unprompt, :1410), then fold.
Deliver ==
  /\ pipe # <<>>
  /\ \E i \in IF Async THEN 1..Len(pipe) ELSE {1}:
       LET h == pipe[i]
           s0 == IF startup # "no" /\ state = "AwaitingPermission" THEN startup ELSE state
           r == Fold(s0, asks, h)
       IN /\ state' = r[1]
          /\ asks' = r[2]
          /\ askGen' = Gen(state, r[1])
          /\ startup' = "no"
          /\ signalled' = TRUE
          /\ settle' = IF settle = "armed" THEN "stale" ELSE settle
          /\ pipe' = SubSeq(pipe, 1, i - 1) \o SubSeq(pipe, i + 1, Len(pipe))
  /\ UNCHANGED <<phase, started, running, open, asked, allowed, first, answering, seen, resolving, turns, idleNoted>>

\* settle: 2 s with no output and no signal since the last input idles it, once the screen
\* shows claude's input box or an embedded codex's composer (read_screen; with no screen any
\* quiet will do); a prompt on screen ends it; 30 s of output gives up. Output under that box
\* while an ask is open is the answered call running (close_ask, as answered() does), and the
\* settle goes on. codex's composer shows through a turn, an approval takes its place.
Quiet == phase \in {"flash", "trust", "boot", "prompt"} \/ open # {}
Boxed == CASE Claude -> phase = "prompt" /\ open = {}
           [] Screen -> open = {} /\ phase # "trust"
           [] OTHER -> TRUE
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
  /\ UNCHANGED <<phase, started, running, open, asked, allowed, askGen, pipe, first, answering, seen, resolving,
                 turns, idleNoted>>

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
  /\ UNCHANGED <<phase, started, running, open, asked, allowed, asks, settle, pipe, first, answering, seen, resolving,
                 turns, idleNoted>>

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
  /\ UNCHANGED <<phase, started, running, open, asked, allowed, settle, pipe, first, answering, seen, resolving,
                 turns, idleNoted>>

Emit(hs) == Len(pipe) + Len(hs) <= MaxPipe /\ pipe' = pipe \o hs

\* claude and codex wait for each hook command, and the command waits for the server's reply
\* (hook.rs:84, `report` awaits report_agent_signal), so in order the agent's next step comes after
\* the server folded its last hook. Async: a hook past REPORT_BUDGET (500 ms) lets the agent go
\* on while the server may still fold it later, behind newer hooks on other connections.
AgentReady == Async \/ pipe = <<>>

\* idle(), spawn.rs:1636: paste once it is Idle at its input box. codex fires no hook before its
\* first turn, so its launch pastes after a quiet spell while still Starting (:1675).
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
  /\ UNCHANGED <<running, open, allowed, state, asks, askGen, startup, settle, answering, seen, resolving, idleNoted>>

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
  /\ UNCHANGED <<phase, started, running, open, asked, allowed, askGen, pipe, first, seen, resolving,
                 turns, idleNoted>>

\* codex sends an approval request once its PermissionRequest hook returns, and the hook waits for
\* the server, so in order the hook has folded when the remote hears of it (codex_remote.rs
\* requested, which keeps the ask it came in, ask_of).
RequestSeen(t) ==
  /\ OverServer /\ AgentReady
  /\ t \in open /\ ~\E r \in seen: r[1] = t
  /\ seen' = seen \cup {<<t, askGen>>}
  /\ UNCHANGED <<phase, started, running, open, asked, allowed, state, asks, askGen, startup, settle,
                 pipe, first, answering, resolving, turns, idleNoted>>

\* serverRequest/resolved, on the remote's own connection, so in any order with the hooks
\* (notified → approval_resolved): it closes only the ask its request came in, while awaiting
\* permission; of several open asks one goes (the oldest, in the code).
ResolvedLands ==
  /\ \E r \in resolving:
       /\ resolving' = resolving \ {r}
       /\ IF state = "AwaitingPermission" /\ askGen = r[2]
          THEN IF Cardinality(asks) <= 1
               THEN /\ state' = IF startup # "no" THEN startup ELSE "Working"
                    /\ asks' = IF startup # "no" THEN asks ELSE {}
                    /\ startup' = "no"
               ELSE /\ \E u \in asks: asks' = asks \ {u}
                    /\ UNCHANGED <<state, startup>>
          ELSE UNCHANGED <<state, asks, startup>>
  /\ UNCHANGED <<phase, started, running, open, asked, allowed, askGen, settle, pipe, first, answering,
                 seen, turns, idleNoted>>

(* ---------------- The agent, its person and its spawner ---------------- *)

\* codex (0.174) draws its folder-trust or hook-review dialog over the composer it drew first.
CodexDraws ==
  /\ phase = "flash"
  /\ phase' = "trust"
  /\ UNCHANGED <<started, running, open, asked, allowed, state, asks, askGen, startup, settle, pipe, first,
                 answering, seen, resolving, turns, idleNoted>>

\* The person answers the startup prompt by typing in the tab (terminals.rs:270 note_input). codex
\* goes back to its composer, with no hook until its first turn.
PersonTrust ==
  /\ AgentReady
  /\ phase = "trust"
  /\ phase' = IF Codex THEN "prompt" ELSE "boot"
  /\ settle' = NoteInput(state)
  /\ UNCHANGED <<started, running, open, asked, allowed, state, asks, askGen, startup, pipe, first,
                 answering, seen, resolving, turns, idleNoted>>

\* answer_screen: choose_with picks an option and returns once the prompt is gone (prompts.rs:407).
\* The screen must show a numbered prompt while the agent reads as asking (:365), and `choice`
\* (:63) takes only a bare "Yes" or a "No..." option: claude's own trust prompt offers neither one
\* that lets it go on, but a startup prompt such as its custom API key one ("Yes" / "No
\* (recommended)") does. Trust = TRUE stands for such a prompt.
SpawnerTrust ==
  /\ AgentReady
  /\ SpawnerAnswers /\ ~Codex /\ phase = "trust" /\ Asking(state) /\ answering = -1
  /\ phase' = "boot"
  /\ answering' = askGen
  /\ UNCHANGED <<started, running, open, asked, allowed, state, asks, askGen, startup, settle, pipe, first,
                 seen, resolving, turns, idleNoted>>

\* claude starts its session once the startup prompt is gone; opencode's plugin reports ready
\* (hyprlayer.ready) once the server it runs in is up.
Boot ==
  /\ AgentReady
  /\ phase = "boot"
  /\ Emit(<<Hook("SessionStart", NoTool, "")>>)
  /\ phase' = "prompt" /\ started' = TRUE
  /\ UNCHANGED <<running, open, asked, allowed, state, asks, askGen, startup, settle, first, answering, seen, resolving,
                 turns, idleNoted>>

\* The person types a prompt.
PersonPrompt ==
  /\ AgentReady
  /\ phase = "prompt" /\ open = {} /\ turns < MaxTurns /\ (started \/ Codex)
  /\ Emit(PromptHooks)
  /\ phase' = "turn" /\ started' = TRUE /\ asked' = {} /\ turns' = turns + 1
  /\ settle' = NoteInput(state)
  /\ UNCHANGED <<running, open, allowed, state, asks, askGen, startup, first, answering, seen, resolving, idleNoted>>

CanStartTool(t) == phase = "turn" /\ t \notin running /\ t \notin asked /\ open = {} /\
                   (Parallel \/ running = {})

ToolStart(t) ==
  /\ AgentReady
  /\ t \in Tools /\ CanStartTool(t)
  /\ Emit(<<Hook("PreToolUse", t, "")>>)
  /\ running' = running \cup {t}
  /\ UNCHANGED <<phase, started, open, asked, allowed, state, asks, askGen, startup, settle, first,
                 answering, seen, resolving, turns, idleNoted>>

\* claude's AskUserQuestion: its PreToolUse is the ask. opencode's form.created is its question's.
AskQuestion ==
  /\ AgentReady
  /\ (Claude \/ Opencode) /\ CanStartTool(Q)
  /\ Emit(<<Hook("PreToolUse", Q, "")>>)
  /\ running' = running \cup {Q} /\ open' = open \cup {Q} /\ asked' = asked \cup {Q}
  /\ UNCHANGED <<phase, started, allowed, state, asks, askGen, startup, settle, first, answering, seen, resolving, turns,
                 idleNoted>>

\* A permission prompt: PermissionRequest, and for claude maybe its permission_prompt Notification.
AskPermission(t) ==
  /\ AgentReady
  /\ t \in Tools /\ t \in running /\ t \notin asked
  /\ \E n \in IF Claude THEN {FALSE, TRUE} ELSE {FALSE}:
       Emit(<<Hook("PermissionRequest", t, "")>> \o
            (IF n THEN <<Hook("Notification", NoTool, "permission_prompt")>> ELSE <<>>))
  /\ open' = open \cup {t} /\ asked' = asked \cup {t}
  /\ UNCHANGED <<phase, started, running, allowed, state, asks, askGen, startup, settle, first, answering, seen, resolving,
                 turns, idleNoted>>

\* An answer to a call's approval: the app-server resolves the request the remote holds. The TUI
\* shows the request the app-server sends every client, the remote among them, so no answer comes
\* before the remote has it.
Shown(t) == ~OverServer \/ \E r \in seen: r[1] = t
Resolve(ts) == /\ resolving' = resolving \cup {r \in seen: r[1] \in ts}
               /\ seen' = {r \in seen: r[1] \notin ts}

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
  /\ UNCHANGED <<phase, started, running, asked, state, asks, askGen, startup, first,
                 answering, turns, idleNoted>>

\* The spawner allows it through answer_prompt; answered() follows as AnswerLands.
SpawnerAllow(t) ==
  /\ AgentReady
  /\ SpawnerAnswers /\ t \in open /\ Shown(t) /\ Asking(state) /\ answering = -1
  /\ open' = open \ {t} /\ allowed' = allowed \cup {t}
  /\ answering' = askGen
  /\ Resolve({t})
  /\ UNCHANGED <<phase, started, running, asked, state, asks, askGen, startup, settle, pipe, first,
                 turns, idleNoted>>

ToolEnd(t) ==
  /\ AgentReady
  /\ t \in running /\ t \notin open
  /\ Emit(<<Hook("PostToolUse", t, "")>>)
  /\ running' = running \ {t} /\ allowed' = allowed \ {t}
  /\ UNCHANGED <<phase, started, open, asked, state, asks, askGen, startup, settle, first,
                 answering, seen, resolving, turns, idleNoted>>

\* A declined call or an Esc on a prompt. claude ends the turn and fires no hook (the settle
\* idles it); codex either aborts the turn with Interrupt or, if CodexDeclineContinues, goes on
\* without the call and fires nothing for it. opencode 2.5.1 replies (reject), fails the call
\* and interrupts the run, in that order.
DeclineHooks(t) ==
  CASE Claude -> <<>>
    [] Codex -> <<Hook("Interrupt", NoTool, "")>>
    [] Opencode -> <<Hook("PostToolUse", t, ""), Hook("PostToolUse", t, ""),
                     Hook("Interrupt", NoTool, "")>>
DeclineEnds(t, by) ==
  /\ phase' = "prompt" /\ running' = {} /\ open' = {} /\ allowed' = {}
  /\ IF Claude THEN UNCHANGED pipe ELSE Emit(DeclineHooks(t))
  /\ Resolve({t})
  /\ IF by = "person"
     THEN settle' = NoteInput(state) /\ UNCHANGED answering
     ELSE answering' = askGen /\ UNCHANGED settle
Decline(t) ==
  /\ AgentReady
  /\ t \in open /\ Shown(t)
  /\ \E by \in IF SpawnerAnswers /\ Asking(state) /\ answering = -1 /\ Claude
               THEN {"person", "spawner"} ELSE {"person"}:
       \/ DeclineEnds(t, by)
       \/ /\ Codex /\ CodexDeclineContinues /\ by = "person"
          /\ open' = open \ {t} /\ running' = running \ {t}
          /\ settle' = NoteInput(state)
          /\ Resolve({t})
          /\ UNCHANGED <<phase, pipe, answering, allowed>>
  /\ UNCHANGED <<started, asked, state, asks, askGen, startup, first, turns, idleNoted>>

TurnEnds ==
  /\ AgentReady
  /\ phase = "turn" /\ running = {} /\ open = {}
  /\ Emit(<<Hook("Stop", NoTool, "")>>)
  /\ phase' = "prompt"
  /\ UNCHANGED <<started, running, open, asked, allowed, state, asks, askGen, startup, settle, first,
                 answering, seen, resolving, turns, idleNoted>>

\* Esc mid-turn, by the person or a spawner's interrupt (spawn.rs:1517 note_input). Once
\* opencode's run is interrupted, its plugin marks a reply to an ask still open as outside the
\* run (busy: false), and trim_opencode drops it.
Interrupt ==
  /\ AgentReady
  /\ phase = "turn"
  /\ IF Claude THEN UNCHANGED pipe ELSE Emit(<<Hook("Interrupt", NoTool, "")>>)
  /\ phase' = "prompt" /\ running' = {} /\ open' = {} /\ allowed' = {}
  /\ settle' = NoteInput(state)
  /\ Resolve(AllTools)
  /\ UNCHANGED <<started, asked, state, asks, askGen, startup, first, answering, turns, idleNoted>>

\* claude's idle_prompt Notification, after a minute at its input box: long after any settle
\* (2 s, SETTLE_QUIET) has run.
IdleNotice ==
  /\ AgentReady
  /\ Claude /\ phase = "prompt" /\ started /\ ~idleNoted /\ settle = "off"
  /\ Emit(<<Hook("Notification", NoTool, "idle_prompt")>>)
  /\ idleNoted' = TRUE
  /\ UNCHANGED <<phase, started, running, open, asked, allowed, state, asks, askGen, startup, settle, first,
                 answering, seen, resolving, turns>>

Next ==
  \/ Deliver
  \/ /\ \/ SettleWake \/ StartupPoll \/ WatchPoll \/ SendFirst \/ AnswerLands \/ ResolvedLands
        \/ CodexDraws \/ PersonTrust \/ SpawnerTrust \/ Boot \/ PersonPrompt \/ AskQuestion \/ TurnEnds
        \/ Interrupt \/ IdleNotice
        \/ \E t \in AllTools: ToolStart(t) \/ AskPermission(t) \/ PersonAllow(t) \/ SpawnerAllow(t)
                              \/ ToolEnd(t) \/ Decline(t) \/ RequestSeen(t)
     /\ UNCHANGED signalled
  \/ (turns = MaxTurns /\ phase = "prompt" /\ UNCHANGED vars)

Spec == Init /\ [][Next]_vars

(* ---------------- The rules ---------------- *)

\* Nothing left to change the state: every hook folded, no settle armed, no answer landing,
\* and first_prompt's loop has nothing left to do.
Quiescent ==
  /\ pipe = <<>> /\ settle = "off" /\ answering = -1 /\ resolving = {} /\ allowed = {}
  /\ ~(first = "owed" /\ StartupEffect # <<state, startup>>)
  /\ ~(first = "owed" /\ CanPaste /\ turns < MaxTurns)
  /\ ~(Watching /\ WatchEffect # <<state, startup>>)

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
