----------------------------- MODULE HeldReads -----------------------------
(* An agent's message and a child's report on their way to one claude session, across everything
   that ends its harness: a relaunch, its own exit, a person's kill, the server stopping. The server
   keeps a copy of each (held_messages) until claude has read it, and gives it to the next harness.
   SKILL.md maps every action to the code. *)
EXTENDS Integers, Sequences

CONSTANTS MaxLaunches, MaxExits, MaxRelaunches, MaxStops, MaxKills, MaxServerStops,
          LateReads,  \* the server may stop with a read it has not stored
          Old         \* parts of the code before the fix: "echo", "lasttry", "sweep", "refuse", "store", "cut",
                      \* "wait", "stopped"

\* "msg" has a sender to tell; "note" is what hyprlayer says itself.
Items == {"msg", "note"}

VARIABLES
  server,      \* "up", or "stopping"
  proc,        \* "none", "up", or "leaving": its stdout has ended and the registry still has it
  pipe,        \* what this harness was given and has not read
  shown,       \* the driver's shown_unread: echoed as they were written, and not read
  bus,         \* the driver's events on their way to the relay
  held, resent,
  status,      \* "new"; "again", refused by a harness on its way out; "sent"; "refused"; "gone", twice; "denied"
  rows, reads, \* how often the log shows each, and how often claude read it
  told,        \* the sender heard it was never read
  cut,         \* a Stop ended the turn it had opened
  gaveUp,      \* a report dropped after its one resend
  waits,       \* left by an exit for the next relaunch
  personStopped,
  stands,      \* the log's last turn was stopped, and nothing has instructed the session since
  wokeStopped, \* a restart resumed it for a report alone while that stop stood
  relaunching, sweeping,
  cutAgain,    \* a later harness was given a message a Stop had cut
  wroteLate,   \* a session was written to, or launched, while the server was stopping
  launches, exits, relaunches, stops, kills, serverStops

vars == <<server, proc, pipe, shown, bus, held, resent, status, rows, reads, told, cut, gaveUp, waits,
          personStopped, stands, wokeStopped, relaunching, sweeping, cutAgain, wroteLate,
          launches, exits, relaunches, stops, kills, serverStops>>
marks == <<stands, wokeStopped>>
counts == <<exits, relaunches, stops, kills, serverStops>>

Init ==
  /\ server = "up" /\ proc = "up" /\ pipe = <<>> /\ shown = {} /\ bus = <<>>
  /\ held = {} /\ resent = {} /\ status = [i \in Items |-> "new"]
  /\ rows = [i \in Items |-> 0] /\ reads = [i \in Items |-> 0]
  /\ told = {} /\ cut = {} /\ gaveUp = {} /\ waits = {} /\ personStopped = FALSE
  /\ stands = FALSE /\ wokeStopped = FALSE
  /\ relaunching = FALSE /\ sweeping = FALSE /\ cutAgain = FALSE /\ wroteLate = FALSE
  /\ launches = 1 /\ exits = 0 /\ relaunches = 0 /\ stops = 0 /\ kills = 0 /\ serverStops = 0

\* ClaudeDriver::send: an idle inbox echoes at once; a message sent into a turn echoes once read.
Write(i) ==
  /\ pipe' = Append(pipe, i)
  /\ shown' = IF pipe = <<>> THEN shown \cup {i} ELSE shown
  /\ bus' = IF pipe = <<>> THEN Append(bus, <<"echo", i>>) ELSE bus

RECURSIVE InOrder(_)
InOrder(S) == IF S = {} THEN <<>> ELSE LET x == CHOOSE y \in S : TRUE IN <<x>> \o InOrder(S \ {x})

\* launch_driver, then held::resend: each held message once more, and one already resent is let go.
Launch ==
  LET again == InOrder(held \ resent)
      lost == held \cap resent
  IN
  /\ launches' = launches + 1 /\ proc' = "up" /\ relaunching' = FALSE /\ waits' = {}
  /\ pipe' = again
  /\ shown' = IF again = <<>> THEN {} ELSE {Head(again)}
  /\ bus' = IF again = <<>> THEN <<>> ELSE <<<<"echo", Head(again)>>>>
  /\ held' = held \ lost /\ resent' = resent \cup held
  /\ told' = told \cup (lost \ {"note"}) /\ gaveUp' = gaveUp \cup (lost \cap {"note"})
  /\ cutAgain' = (cutAgain \/ "msg" \in (held \ resent) \cap cut)

CanLaunch == launches < MaxLaunches /\ ~personStopped

\* message_agent, and a Waiter's deliver: a live harness takes it. One on its way out refuses it, so
\* the sender waits for that harness's exit (past_exit), or until another replaces it, and tries again.
Send(i) ==
  /\ server = "up" /\ ~relaunching /\ ~sweeping /\ status[i] \in {"new", "again"}
  /\ CASE proc = "up" ->
            /\ Write(i) /\ held' = held \cup {i} /\ status' = [status EXCEPT ![i] = "sent"]
       [] proc = "leaving" /\ status[i] = "new" ->
            /\ status' = [status EXCEPT ![i] = IF "refuse" \in Old THEN "refused" ELSE "again"]
            /\ UNCHANGED <<pipe, shown, bus, held>>
       [] proc = "leaving" ->
            /\ status' = [status EXCEPT ![i] = "gone"] /\ UNCHANGED <<pipe, shown, bus, held>>
       [] OTHER ->
            /\ ~CanLaunch
            /\ status' = [status EXCEPT ![i] = "denied"] /\ UNCHANGED <<pipe, shown, bus, held>>
  /\ UNCHANGED <<marks, server, proc, resent, rows, reads, told, cut, gaveUp, waits, personStopped,
                 relaunching, sweeping, cutAgain, wroteLate, launches, counts>>

\* revive: an agent's message, or a child's report, resumes a session that exited.
Revive ==
  /\ server = "up" /\ proc = "none" /\ ~relaunching /\ ~sweeping /\ CanLaunch
  /\ \E i \in Items : status[i] \in {"new", "again"}
  /\ Launch
  /\ UNCHANGED <<marks, server, status, rows, reads, cut, personStopped, sweeping, wroteLate, counts>>

\* Waiter::last_try: a report raised as the server stops is only held. Before the fix it was written to
\* an idle session and resumed an exited one. One waiting for a harness's exit (past_exit) stops
\* waiting; "wait" is that wait running on.
LastTry ==
  /\ server = "stopping" /\ status["note"] \in {"new", "again"}
  /\ ~("wait" \in Old /\ status["note"] = "again" /\ proc = "leaving")
  /\ status' = [status EXCEPT !["note"] = "sent"] /\ held' = held \cup {"note"}
  /\ IF "lasttry" \in Old /\ proc = "up"
       THEN Write("note") /\ wroteLate' = TRUE
       ELSE /\ wroteLate' = (wroteLate \/ ("lasttry" \in Old /\ proc = "none" /\ CanLaunch))
            /\ UNCHANGED <<pipe, shown, bus>>
  /\ UNCHANGED <<marks, server, proc, resent, rows, reads, told, cut, gaveUp, waits, personStopped,
                 relaunching, sweeping, cutAgain, launches, counts>>

\* revive refuses a message_agent that waits to try again, and its sender hears.
RefusedAsItStops ==
  /\ server = "stopping" /\ status["msg"] = "again"
  /\ status' = [status EXCEPT !["msg"] = "denied"]
  /\ UNCHANGED <<marks, server, proc, pipe, shown, bus, held, resent, rows, reads, told, cut, gaveUp, waits,
                 personStopped, relaunching, sweeping, cutAgain, wroteLate, launches, counts>>

\* The `started` frame, or a frameless claude's first output.
ClaudeReads ==
  /\ proc = "up" /\ pipe /= <<>>
  /\ LET i == Head(pipe) IN
     /\ pipe' = Tail(pipe) /\ shown' = shown \ {i}
     /\ reads' = [reads EXCEPT ![i] = @ + 1]
     /\ bus' = bus \o (IF i \in shown \/ i \in cut THEN <<>> ELSE <<<<"echo", i>>>>) \o <<<<"read", i>>>>
  /\ UNCHANGED <<marks, server, proc, held, resent, status, rows, told, cut, gaveUp, waits, personStopped,
                 relaunching, sweeping, cutAgain, wroteLate, launches, counts>>

\* spawn_relay and the actor. An echo of what the log already holds is not stored again.
Relay ==
  /\ bus /= <<>> /\ bus' = Tail(bus)
  /\ LET ev == Head(bus)[1]
         of == Head(bus)[2]
         repeat == "store" \notin Old /\ of \in resent /\ rows[of] > 0
     IN
     /\ rows' = IF ev = "echo" /\ ~repeat THEN [rows EXCEPT ![of] = @ + 1] ELSE rows
     /\ held' = CASE ev = "read" \/ (ev = "echo" /\ "echo" \in Old) -> held \ {of}
                  [] ev = "exit" /\ of = "itself" -> held \ {"msg"}
                  [] OTHER -> held
     /\ stands' = CASE ev = "stop" -> TRUE
                    [] ev = "echo" /\ of = "msg" /\ ~repeat -> FALSE
                    [] OTHER -> stands
     /\ told' = IF ev = "exit" /\ of = "itself" THEN told \cup (held \ {"note"}) ELSE told
     /\ waits' = IF ev = "exit" /\ of = "itself" THEN held \cap {"note"} ELSE waits
     /\ proc' = IF ev = "exit" THEN "none" ELSE proc
  /\ UNCHANGED <<wokeStopped, server, pipe, shown, resent, status, reads, cut, gaveUp, personStopped,
                 relaunching, sweeping, cutAgain, wroteLate, launches, counts>>

\* What a harness was given and had not read dies with it.
Ends(how) == proc' = "leaving" /\ pipe' = <<>> /\ shown' = {} /\ bus' = Append(bus, <<"exit", how>>)

Exit ==
  /\ server = "up" /\ proc = "up" /\ exits < MaxExits
  /\ exits' = exits + 1 /\ Ends("itself")
  /\ UNCHANGED <<marks, server, held, resent, status, rows, reads, told, cut, gaveUp, waits, personStopped,
                 relaunching, sweeping, cutAgain, wroteLate, launches, relaunches, stops, kills, serverStops>>

\* A Stop. The message on show is the turn it cuts, read or not; a report stays, to be read with the
\* reminder that the stop stands (`StopMark`). The turn cut may be one a person's own message opened.
Stop ==
  /\ server = "up" /\ proc = "up" /\ stops < MaxStops
  /\ stops' = stops + 1
  /\ cut' = cut \cup (shown \ {"note"})
  /\ IF "cut" \in Old THEN /\ bus' = Append(bus, <<"stop", "turn">>) /\ UNCHANGED shown
       ELSE /\ shown' = shown \cap {"note"}
            /\ bus' = bus \o (IF "msg" \in shown THEN <<<<"read", "msg">>>> ELSE <<>>) \o <<<<"stop", "turn">>>>
  /\ UNCHANGED <<marks, server, proc, pipe, held, resent, status, rows, reads, told, gaveUp, waits, personStopped,
                 relaunching, sweeping, cutAgain, wroteLate, launches, exits, relaunches, kills, serverStops>>

\* A person ends the session (stop_by_person), and later resumes it, or one a report waits for.
PersonKills ==
  /\ server = "up" /\ proc = "up" /\ kills < MaxKills
  /\ kills' = kills + 1 /\ personStopped' = TRUE /\ Ends("itself")
  /\ UNCHANGED <<marks, server, held, resent, status, rows, reads, told, cut, gaveUp, waits,
                 relaunching, sweeping, cutAgain, wroteLate, launches, exits, relaunches, stops, serverStops>>

PersonResumes ==
  /\ server = "up" /\ proc = "none" /\ (personStopped \/ waits /= {}) /\ ~relaunching /\ ~sweeping
  /\ launches < MaxLaunches
  /\ personStopped' = FALSE /\ Launch
  /\ UNCHANGED <<marks, server, status, rows, reads, cut, sweeping, wroteLate, counts>>

\* A restart of the session: kill_detached, its exit, launch_driver.
Relaunch ==
  /\ server = "up" /\ proc = "up" /\ relaunches < MaxRelaunches /\ launches < MaxLaunches
  /\ relaunches' = relaunches + 1 /\ relaunching' = TRUE /\ Ends("detached")
  /\ UNCHANGED <<marks, server, held, resent, status, rows, reads, told, cut, gaveUp, waits, personStopped,
                 sweeping, cutAgain, wroteLate, launches, exits, stops, kills, serverStops>>

Relaunched ==
  /\ server = "up" /\ relaunching /\ proc = "none" /\ Launch
  /\ UNCHANGED <<marks, server, status, rows, reads, cut, personStopped, sweeping, wroteLate, counts>>

\* HyprlayerRuntime::shutdown: ChildNotices::server_stops first.
ServerStops ==
  /\ server = "up" /\ serverStops < MaxServerStops /\ ~relaunching /\ ~sweeping
  /\ server' = "stopping" /\ serverStops' = serverStops + 1
  /\ UNCHANGED <<marks, proc, pipe, shown, bus, held, resent, status, rows, reads, told, cut, gaveUp, waits,
                 personStopped, relaunching, sweeping, cutAgain, wroteLate, launches, exits, relaunches,
                 stops, kills>>

\* hand_on_all has waited for each Waiter, up to TEARDOWN_BUDGET, then every harness is killed. What the
\* relay has not stored is gone, and so is a report whose Waiter still waits.
ServerRestarts ==
  /\ server = "stopping" /\ ("wait" \in Old \/ \A i \in Items : status[i] /= "again")
  /\ LateReads \/ \A k \in 1..Len(bus) : bus[k][1] \notin {"read", "stop"}
  /\ status' = [i \in Items |-> IF status[i] /= "again" THEN status[i] ELSE IF i = "note" THEN "sent" ELSE "denied"]
  /\ server' = "up" /\ proc' = "none" /\ pipe' = <<>> /\ shown' = {} /\ bus' = <<>>
  /\ sweeping' = TRUE /\ waits' = {}
  /\ UNCHANGED <<marks, held, resent, rows, reads, told, cut, gaveUp, personStopped, relaunching,
                 cutAgain, wroteLate, launches, counts>>

\* A restart's wake (RestartWake) relaunches a session it finds mid-turn; sweep_after_restart then
\* resumes any other that holds something, save one that holds only a report and whose stop stands.
\* One it doesn't resume keeps its reports. It leaves a goal's session alone (`GoalRunners`).
Sweep ==
  LET wanted == held /= {} /\ ("msg" \in held \/ ~stands \/ "stopped" \in Old) IN
  /\ sweeping /\ sweeping' = FALSE
  /\ wokeStopped' = (wokeStopped \/ (wanted /\ CanLaunch /\ stands /\ "msg" \notin held))
  /\ IF wanted /\ CanLaunch /\ "sweep" \notin Old
       THEN Launch
       ELSE /\ held' = IF "sweep" \in Old THEN {} ELSE held \ {"msg"}
            /\ told' = told \cup (held \ {"note"})
            /\ waits' = IF personStopped \/ "sweep" \in Old THEN {} ELSE held \cap {"note"}
            /\ UNCHANGED <<proc, pipe, shown, bus, resent, gaveUp, cutAgain, launches, relaunching>>
  /\ UNCHANGED <<stands, server, status, rows, reads, cut, personStopped, wroteLate, counts>>

Quiet ==
  /\ server = "up" /\ bus = <<>> /\ proc /= "leaving" /\ pipe = <<>> /\ ~relaunching /\ ~sweeping
  /\ \A i \in Items : status[i] /= "again"

Done == Quiet /\ UNCHANGED vars

Next ==
  \/ \E i \in Items : Send(i)
  \/ Revive \/ LastTry \/ RefusedAsItStops \/ ClaudeReads \/ Relay \/ Exit \/ Stop \/ PersonKills \/ PersonResumes
  \/ Relaunch \/ Relaunched \/ ServerStops \/ ServerRestarts \/ Sweep \/ Done

Spec == Init /\ [][Next]_vars

\* What a send accepted was read, or its sender heard that it wasn't, or a Stop cut it, or it waits
\* for the session's next launch.
ReadOrTold ==
  Quiet => \A i \in Items : status[i] = "sent" =>
    \/ reads[i] > 0 \/ i \in told \/ i \in cut \/ i \in gaveUp
    \/ i \in held /\ proc = "none" /\ (personStopped \/ i \in waits)

ReadOnce == \A i \in Items : reads[i] <= 1

ShownOnce == \A i \in Items : rows[i] <= 1

\* No send fails because the harness was on its way out.
NotRefused == \A i \in Items : status[i] /= "refused"

CutStaysCut == ~cutAgain

StoppedStaysDown == personStopped => proc /= "up"

NoReportWakesStopped == ~wokeStopped

StoppingWritesNothing == ~wroteLate

TypeOK ==
  /\ server \in {"up", "stopping"} /\ proc \in {"none", "up", "leaving"}
  /\ shown \subseteq Items /\ held \subseteq Items /\ resent \subseteq Items
  /\ told \subseteq {"msg"} /\ cut \subseteq {"msg"} /\ gaveUp \subseteq {"note"} /\ waits \subseteq {"note"}
  /\ status \in [Items -> {"new", "again", "sent", "refused", "gone", "denied"}]
  /\ launches \in 1..MaxLaunches
=============================================================================
