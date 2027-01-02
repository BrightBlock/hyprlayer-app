# ADR 0007: One capability layer maps a stage's guardrails onto each harness

**Status:** accepted · 2026-08-26 · amended 2026-08-26 (codex's structured question
tool is enabled and reachable; Commit, Plan, and Research run two-phase on codex,
and Research gains a posture of its own) · amended 2026-09-19 (codex floor raised to
0.155.1: paginated threads rewind with `thread/revert`, the planning tool is switched
on, and a skipped phase two leaves plan mode; Claude's Commit never denied `git push`)
· amended 2026-10-16 (goals: the follow-up send path gains a second, persisted arm; codex
native goals off) · amended 2026-11-11 (mcp__hyprlayer__ read tools are allowed in every
stage; mutating agent-control verbs are refused for report-only sessions server-side) · amended
2026-11-30 (a Lead's spawned children get their stage's own tool lists) · amended 2026-12-29
(Antigravity's stage guard, and bypass in Validate and Commit) · amended 2027-01-01
(Antigravity Lead guard, `session/load` prompt delivery, question tag stripping, and the
300 s auto-mode loader window)

## Decision

A stage (Commit, Validate, Ship, …) carries an *intent* about what its agent may
do — commit but not push, read but not write, publish without invoking skills.
The three harnesses enforce that intent with different, non-overlapping
primitives, so the mapping lives in one place: `crates/hyprlayer-core/src/capability.rs`.

`capability::launch_policy(harness, stage, requested_mode) -> LaunchPolicy` is the
single point that lowers `(harness, stage)` onto the primitive a driver
understands. `runtime::sessions::launch::start`
(`crates/hyprlayer-core/src/runtime/sessions/launch/mod.rs`) matches the policy
variant once and hands its typed policy struct to the matching provider launcher
(`launch/{claude,codex,opencode,antigravity}.rs`).

| Harness | Primitive it enforces | Lowering |
|---|---|---|
| **claude** | per-command `allowed`/`disallowed` tool lists + a `--agent` | `pipeline::policy_for` (the lists) + `pipeline::agent_for` (Ship) |
| **codex** | a sandbox + approval `CodexPosture` (no per-command gate) | `capability::codex_posture(stage, mode)` |
| **opencode** | its own HTTP permission model | none injected — `permission_mode` is informational |
| **antigravity** | its session modes, a PreToolUse hook, and the asks it sends the driver | `AgyPosture::for_stage(stage, mode)` |

Two related, harness-aware seams sit alongside it:

- **Prompt directives that name a Claude-native tool** are chosen per harness in
  `pipeline.rs`. `commit_prompt_default(harness)` is the first: Claude's copy
  names the `AskUserQuestion` tool (which renders a structured question card),
  opencode gets wording that names no tool, and codex gets wording that asks for
  "a single structured question tool call" without naming one. Claude's copy still
  names `AskUserQuestion` because that tool genuinely does not exist on codex.

  Codex reaches the same card by a different route, and it took three conditions
  at once — any one missing and the tool is absent or refused:

  1. `initialize` carries `capabilities: { experimentalApi: true }`.
  2. The spawn argv carries `-c tools.experimental_request_user_input.enabled=true`
     (`APP_SERVER_ARGS`, `codex/driver.rs`).
  3. The turn starts with `collaborationMode: {"mode":"plan","settings":{"model":…}}`,
     whose `settings.model` codex requires. Without it the tool is present but
     refused — its own description says it is only available in Plan mode, which is
     why an enabled-but-unmoded tool stays inert for the ephemeral title spawner.

  `collaborationMode` is **sticky**: it is a thread-level setting, so the executing
  turn must send `mode: "default"` explicitly rather than omitting the field. That
  stickiness is the reason these stages are two turns rather than one.
- **`CodexPosture`** (`crates/hyprlayer-core/src/codex/protocol.rs`) is codex's
  guardrail primitive — `approval_policy` + `sandbox` + `network_access`. It is
  resolved once, at launch, into `CodexDriver::SpawnConfig`; a mid-session
  permission-mode change kills and relaunches (`RestartSession` in
  `crates/hyprlayer-server/src/streams.rs`), so there is no second path to keep in
  sync.
- **Every claude permission mode has a codex posture** (`approval_posture` in
  `codex/protocol.rs`), and a spawned agent runs no higher than its spawner in the
  order `plan < dontAsk < default < acceptEdits < auto < bypassPermissions`
  (`rank` in `runtime/agent_control/spawn.rs`):

  | Mode | Codex approval | Codex sandbox |
  |---|---|---|
  | `plan` | `on-request` | `read-only` |
  | `dontAsk` | `never` | `read-only` |
  | `default` | `untrusted` | `workspace-write` |
  | `acceptEdits` | `never` | `workspace-write` |
  | `auto` | `on-request` | `workspace-write` |
  | `bypassPermissions` | `never` | `danger-full-access` |

  claude 2.1.330 also accepts `manual`, a newer name for `default`; the vocabulary
  keeps `default`, which that version still takes.

## Consequences

- Adding a stage means updating `policy_for` (the Claude lists) and, only when the
  stage's intent is not already captured by its permission mode, `codex_posture`.
  Three stages need the latter today: **Validate**, a read-only audit, forces
  `read-only` sandbox regardless of the session's mode (without it codex ran
  Validate under `workspace-write` and could mutate the tree); **Commit**, which
  pins `untrusted` approval so a push cannot run silently (see below); and
  **Research**, which softens approval to `on-request` *only* in the mode that
  would have produced `untrusted`. Research explores, and `untrusted` raises a card
  per read-only command; a measured codex Commit review turn raised 4 cards for far
  less work. The softening is guarded on `mode == PermissionMode::Default` so a
  mode the user chose deliberately is left alone, and it is still tighter than
  Plan, which already resolves to `never` via its `AcceptEdits` default.

- **Two-phase stages on codex.** `pipeline::codex_phase_two(harness, stage, bodies)`
  is the single predicate deciding whether a stage runs as collaborate-then-execute,
  and `followup::await_followup` (`runtime/sessions/followup.rs`) is the single waiter,
  shared with Ship; `send_app_turn` sends its turn. Three stages qualify: **Commit**
  (review and ask, then commit and maybe push), **Plan**, and **Research**
  (collaborate and ask, then write the document). Commit two-phases only when its
  built-in body is in play — a user's custom body owns its turn — while Plan and
  Research have no custom-body path at all, so they always two-phase.

  The codex arm deliberately diverges from Ship's: it fires only after a turn whose
  `turn_status` parses to exactly `TurnStatus::Completed`, because its follow-up is
  destructive where Ship's only writes a PR description. Codex reports an
  interrupted turn as `"interrupted"` (verified on 0.149.1 and 0.155.1), but the
  check demands an exact `Completed` rather than excluding known-bad statuses, so an
  absent or unrecognised status fails safe too. Each set-mode-then-send pair runs
  under the session op-lock `send_user_message` already takes, so a message typed
  mid-flight cannot consume the one-shot collaboration mode.

  A phase two that never runs still has to leave plan mode, because the mode
  outlives the turn: on 0.155.1, after an interrupted Commit phase one, the user's
  next turn ran in plan mode and codex refused to write. So a skipped or abandoned
  codex follow-up arms `mode: "default"` for the next user turn. A relaunch never
  re-arms a follow-up, so a resume that reports `collaborationMode: plan` arms the
  same; only 0.156+ restores and reports the saved mode.

- **Two arms, one send path.** App-originated turns go through one call,
  `SessionService::send_app_turn`
  (`crates/hyprlayer-core/src/runtime/sessions/service.rs`): the session op lock, a
  live check, a reservation under the triggering client's author with a server-minted
  nonce, un-archive, send. Two orchestrators use it.
  - **One-shot stage follow-ups** (`followup.rs`: Ship's `/describe_pr`, codex phase
    two) are unchanged. Only `launch_and_converse` arms them; the first `TurnDone`
    fires them; there is no timeout; and nothing re-arms them after a kill, a
    `resume_session` or a server restart. A user interjecting while the first turn is
    in flight can still make the waiter fire on the wrong `TurnDone`. Their user
    message is persisted, and delivered live to attachments that asked for echoes.
    *(Amended 2026-12-23 —)* A spawned child's first turn is no report while its
    follow-up is owed: the spawner's "finished its turn" notice and `wait_agent` wait
    for the follow-up's turn (`ChildNotices::owe_followup`, verify-child-notices).
    Folding `/describe_pr` into Ship's first turn is not an option, since the Ship
    agent cannot invoke skills.
  - **Goal loops** (`runtime/sessions/goal_loop.rs`, driven by `GoalService`) are
    persisted in `goals` and `goal_iterations` and capped by iterations and active
    time. A goal's driver task is spawned and registered, never awaited inside
    `launch_and_converse`, and stops before the runtime detaches its harnesses at
    shutdown. It launches harnesses only through `launch_if_exited_held`, under the
    session op lock. An iteration ends on its own echoed message, a `TurnDone`, and
    two quiet seconds, so a native Stop-hook or `/goal` loop inside it (one
    `TurnDone`) is one iteration. Goals are re-armed when the server opens. The
    goal's orphaned harness is reaped first, and more than three resumes without a
    finished iteration pause the goal. Spend is capped too: dollars on Claude and
    OpenCode, uncached input plus output tokens on Codex, with `--max-budget-usd` as
    a backstop on Claude processes the goal spawns.
    Only the app drives a goal: Codex runs with `-c features.goals=false` in
    `APP_SERVER_ARGS`, and every Claude session is spawned with `ProposeGoal` denied.
    A goal's Validation check opens a fresh Validate session. On Claude, that session
    may run exactly the goal's approved commands without asking; it is report-only
    (no file edits, no thoughts sync), and its posture is otherwise Validate's.

- **Version floor: codex-cli 0.155.1.** Codex has created threads with
  `historyMode: "paginated"` since 0.151, and 0.155.1 rejects `thread/rollback` on
  them (`-32600 "paginated threads do not support thread/rollback"`), so a rewind
  follows the thread's mode:

  - **Paginated** threads rewind with `thread/revert {threadId, beforeTurnId}`,
    which drops that turn and every later one. The driver records each root turn
    id from `turn/started` and, on resume, seeds them from `thread.turns` and
    `thread/turns/list`; ordinal *n* reverts before the *n*th. When the seeded
    count disagrees with the session's logged user turns, no id can be trusted and
    the rewind stays app-side.
  - **Legacy** threads, from older codex or with no `historyMode`, keep
    `thread/rollback`'s turn count. 0.156 removes the method, and its "unknown
    variant" error leaves the cut to the relaunch, which rewinds with
    `thread/fork {threadId, beforeTurnId}`. The fork is a new thread: the relaunch's
    `Init` binds the session to it, and the old thread stays as it was.

  The planning tool is opt-in since 0.152, so `APP_SERVER_ARGS` also carries
  `-c tools.update_plan.enabled=true`; without it `turn/plan/updated` never fires
  and the plan view stays empty. `-c` on `app-server`, `experimentalApi`,
  `collaborationMode`, and `developerInstructions` all predate the floor, so
  nothing above it is version-gated, and `BinaryResolver::require` refuses a codex
  that reports a version below it. `codex/probe.rs`'s argv is deliberately *not*
  given the `-c` flags — it needs no tool and is not the floor check. Named here so
  nobody "fixes" that inconsistency.

- **A rewind reaches the agent, in place or at the next launch.** When a harness did
  not cut its running conversation, `Rewound.owed` remembers how many messages it
  could still hold, and the next launch makes the cut before its `Init`. The
  harness's own files are never edited or deleted:

  | Harness | In place | At a launch |
  |---|---|---|
  | claude | `rewind_conversation`, newest turn first, in memory only | `--resume-session-at` the row before the first removed one; the first message starts over, with the old file set aside. A claude that exits, or says nothing for 20 s, rather than resume there is started again with its whole conversation |
  | codex | `thread/revert` | `thread/fork` with `beforeTurnId` |
  | OpenCode | none | `revert/stage` and `revert/commit`, before the driver reads the session |
  | antigravity | none | `session/fork` after the last kept reply |

  A launch cuts only a conversation of a length it remembers. Otherwise, and for a
  claude target before its own `/compact` or a codex message that joined a running
  turn, the agent keeps its turns and the reply says so (`agent_rewound: false`).

- **The Prompt Library is harness-unaware.** `PromptDefaults::commit`
  shows Claude's wording to every harness, and
  saving any custom body — including that default text verbatim — sets
  `builtin_bodies.commit` and reverts codex Commit to a single prose turn carrying a
  tool name codex does not have. This predates the two-phase work and is recorded,
  not fixed.

- **Three degradation classes, three behaviors.** An unknown `-c` key is tolerated
  without `--strict-config`, so the tool is simply absent and the model asks in
  prose. A silently ignored `collaborationMode` means the turn runs normally, the
  model asks in prose, the answer is never read, and the followup still fires — for
  Commit that means phase two commits un-consulted, with the push still
  approval-gated by the `untrusted` posture, so nothing silent reaches the network;
  each phase-two prompt therefore carries an "if the previous turn produced nothing"
  clause so it still does useful work. A *rejected* `collaborationMode` errors the
  `turn/start`, and the driver's synthetic `TurnDone` is marked `"failed"`, so the
  followup does not fire and the stage ends as a visibly failed single turn rather
  than an unrequested commit. The tripwire for the middle case is
  `CodexDriver::observed_collab_mode()`, fed by the `thread/settings/updated`
  notification — whose payload nests under `threadSettings`, not `settings`.
- **Guardrails codex cannot reproduce, by construction — do not assume parity:**
  - **Per-command allow and deny.** Claude's Commit pre-allows `git add` and
    `git commit`, denies `Bash(gh:*)`, and leaves `git push` off both lists, so its
    `Default` mode asks before a push (`pipeline.rs`'s
    `commit_invokes_the_skill_then_offers_a_push_but_never_a_pr` asserts all three).
    Codex has neither list, so it can neither pre-allow `git commit` nor deny `gh`.
    The nearest mapping is coarser: `codex_posture` pins the Commit stage to
    `untrusted` approval regardless of the session mode, so *every* command — the
    push included — prompts before it runs, even under
    `AcceptEdits`/`BypassPermissions` that would otherwise auto-run it. That is
    stricter than Claude, where only the mode asks before a push, so a mode that
    stops asking (`BypassPermissions`) lets it through. The cost of the coarseness:
    `git add`/`git commit` also prompt on codex, where Claude pre-allows them (in
    `Default` mode codex already prompted for those, so the extra friction only
    appears if the user lowered the mode). A push is gated, not forbidden —
    approving it lets it through.

    Since Commit went two-phase the push is gated *twice*: agreed with the user in
    phase one through the question card, and approved in phase two through the
    `untrusted` posture. Only the second is a guardrail. The card is agreement — a
    model that ignored the answer would still hit the approval prompt, which is the
    property that actually keeps a push off the network. Codex 0.149 does expose
    per-turn `approvalPolicy`/`sandboxPolicy` overrides that could relax phase one,
    but they are sticky per-thread like `collaborationMode` and their interaction
    with plan-mode exec is unverified, so they are deliberately unused.
  - **The Ship publishing agent.** `SHIP_AGENT` (a restricted `--agent` that cannot
    invoke skills) is a Claude primitive. Codex and opencode receive its intent as
    prompt text only.
- Opencode drives its own permission model and takes nothing from the policy; the
  `Opencode` variant carries `permission_mode` for symmetry, and the launch arm
  leaves `launched_mode` unset as before.
- *(Amended 2026-11-11 —)* **Agent control's read tools are allowed in every stage.**
  When agent control is not `off`, a Claude launch appends `mcp__hyprlayer__<tool>` for
  each read tool to `--allowedTools` at spawn (`runtime/sessions/service.rs`), never to
  `policy_for`'s lists, so the stage pins in `capability.rs` and `pipeline.rs` are
  unchanged. The policy's resolved mode also decides the agent's control level, so a
  stage default of bypass counts as bypass. Mutating agent-control verbs are refused
  server-side for a report-only session, whatever its level.
- *(Amended 2026-11-30 —)* **A Lead's children get their stage's own lists.** Outside bypass,
  `check_spawn` refuses a child whose stage pre-approves a tool the caller's own stage doesn't.
  An enabled Lead is exempt: it is denied file tools and delegates every change, so its
  children in every stage launch with `policy_for`'s lists in full. The product rule: a Lead is not restricted from spawning an
  agent with the permissions its job needs. The permission-mode ceiling and the agent-control
  level still hold for every caller, the Lead included.
- *(Amended 2026-12-04 —)* **A Lead's mediated commit never runs hooks unconfined.** Hook
  managers read their commands from the worktree the Lead writes, so `commit_workstream`
  runs Git under `codex sandbox`, for a Lead on either harness, writing only that worktree,
  a private copy of the repository and scratch folders, with codex's managed network proxy, so
  public hosts answer while local sockets and ports do not. The real `.git` stays read-only
  there; the server publishes the objects, the index and the branch itself, with hooks off.
  Where a probe shows no sandbox confines (no codex, Windows), a commit that would run a
  hook or filter is refused, except stock Git LFS filters and the stock thoughts hooks when
  they chain to no older hook.
- *(Amended 2026-12-04 —)* **A Lead never starts a project script unconfined.** A script runs
  files from the worktree the Lead writes, so `run_script`, the setup script of a workstream a
  Lead creates and the archive script of one it archives run in the same sandbox as its commits,
  writing only that worktree and a scratch folder. The host's `/tmp` is never writable. On Linux
  the system's `bwrap` mounts an empty `/tmp` for each run, and without it the script's output
  says so. macOS can't give one, so a tool that insists on writing `/tmp` fails there: pnpm 12.8
  does, and pnpm 12.26 uses `XDG_RUNTIME_DIR`, which points into scratch. Local ports stay closed: a dev server a Lead
  starts serves nothing outside the sandbox, no port is offered for it, and the user runs it
  themselves to open it. Where no sandbox confines, the script is refused. Scripts the user or
  another agent starts run as before. That includes agents a Lead spawns: they are builders with
  their own unsandboxed shells, so confining their `run_script` would close nothing.
- *(Amended 2026-12-04 —)* **A worktree a Lead creates is checked out without hooks.** A trusted
  `post-checkout` hook, or a `hook.*.command` in config, runs in the new worktree, so it can hand
  off to files there (husky, pre-commit), and the Lead chose that worktree's base. `git worktree
  add` runs with `--no-checkout`, so no `post-checkout`, and `read-tree -u` fills the worktree.
  Both run with `core.hooksPath=/dev/null` and every config-declared hook disabled
  (`hook.<name>.enabled=false`), because Git still fires `post-index-change` and
  `reference-transaction` without a checkout, and a relative hooks path resolves inside the new
  worktree. Config hooks are listed again there before the fill, since an
  `includeIf "onbranch:…"` can add one only on the new branch. The worktree's `.gitattributes` picks smudge filters, and a driver such as
  `./tools/smudge` runs a file from the worktree, so every smudge or process driver but stock Git
  LFS is off for that fill, as is `core.fsmonitor`. When the server can't create a Lead's Claude
  worktree, the hook refuses rather than fall back to a plain `git worktree add`. A worktree the
  user or another agent creates runs its hooks and filters as before.
- *(Amended 2026-12-04 —)* **The server signs a sandboxed Lead commit.** The sandbox can't reach
  gpg-agent or ssh-agent, so it commits unsigned, and before the branch moves the server rebuilds
  that commit with `git commit-tree -S`. That Git reads no config file (`GIT_CONFIG_NOSYSTEM`, an
  empty `GIT_CONFIG_GLOBAL`, a throwaway `GIT_DIR` writing into the real objects) and gets only
  `gpg.format`, the `gpg.*.program`s, `gpg.ssh.defaultKeyCommand`, `user.signingKey` and
  `i18n.commitEncoding` with `-c`. A program that signs must be set outside the repository's own
  config files, which include any file in the main checkout or the worktree reached through
  `include.path` (as does `user.signingKey`), (the format's default, `gpg`, `ssh-keygen` or `gpgsm`, is looked up and passed
  explicitly) and resolve, by `PATH` or as an absolute or `~/` path, to somewhere the Lead can't
  write. An ssh key file must too. Otherwise the commit is refused. The signed commit must equal
  the unsigned one apart from its `gpgsig`, or nothing is published. An unconfined commit (no
  sandbox) signs as Git always has.
- *(Amended 2026-12-27 —)* **A codex Lead uses its own Codex sign-in where the server can't link the
  user's.** A Lead's `CODEX_HOME` normally holds a symlink to the user's `auth.json`. Windows refuses
  that link without Developer Mode, and codex won't save a refreshed login through a hard link. There, every
  project's Lead shares one home, `codex-lead-sign-in` in the app's data folder, and the user signs
  in to it once through `codex login`. A Lead that starts there stays there, since codex keeps
  its thread in that home, so turning on Developer Mode later signs nobody out. That home never holds
  a link: `codex login` logs out whatever its home already reaches, and through a link that is the user.
- *(Amended 2026-12-29 —)* **Antigravity keeps a stage's limits through a guard.** Only Validate and
  Commit have one (`antigravity/guard.rs`). Validate refuses file writes, edits outside thoughts,
  `git commit`, `git push` and workflows, and `thoughts sync` when report-only. Commit refuses `gh`
  and workflows. The guard's own folder is refused in both.
  - The guard's hook refuses such a call, and makes agy ask about every shell command.
  - Outside bypass, a person answers those asks, as before.
  - In bypass, the driver answers them: it runs the guard's checks again, shell commands included,
    then allows. The second run is needed because agy lets a call through when a hook crashes or times out.
    A refused ask ends agy's turn, so the driver sends the reason on as the next prompt, at
    most five times per message, so an agent that keeps trying still ends its turn.
  - So these stages never get `--dangerously-skip-permissions`. With it, agy sends no asks, and
    nothing would stand behind a failed hook. Every other stage in bypass still gets the flag.
  - The guard reads shell text, as Claude's deny list does. It follows compound commands, `sh -c`,
    `env`, `eval`, `xargs` and pipes into a shell. It does not follow git aliases, variables, shell
    functions, `find -exec`, wrappers such as `setsid`, scripts, `make` or other interpreters. In
    Validate, a shell redirect can still write a file and `git merge` or `git revert` can still commit.
- *(Amended 2027-01-01 —)* **Antigravity can run a project's Lead Engineer (`ANTIGRAVITY_LEAD_MIN = 1.6.7`).**
  - **Write-boundary guard.** The Lead enforces write boundaries through
    `hyprlayer-server lead-guard lead-guard.json --antigravity` under hook key
    `~~~hyprlayer-lead-guard`, with an `|| cat deny.json` (`|| type deny.json` on Windows) shell
    fallback so a missing, crashing, or signal-killed server still returns `deny` with exit 0. An
    internal 10 s fail-closed watchdog emits `deny` and exits 0 well inside the 300 s hook timeout.
  - **Permission modes and the 300 s auto-mode loader window.** An Antigravity Lead never passes
    `--dangerously-skip-permissions`. `BypassPermissions` and `AcceptEdits` both run in agy
    `default` mode with the driver-side `lead_ask` backstop answering asks (auto-allowing permitted
    calls in `BypassPermissions` and permitted file edits in `AcceptEdits`, while refusing anything
    outside the Lead's write scope across all modes). `Auto` keeps agy's own `auto` mode. One
    residual window remains in `Auto`: if the OS loader hangs before `main()` starts for over 300 s
    while OAuth auto-review approves a write, agy's hook timeout fails open. The Lead guard prevents
    mistakes rather than acting as an OS sandbox.
  - **Instruction delivery via `session/load`.** Fresh Antigravity Leads send an empty `session/new`
    followed immediately by `session/load` carrying `_meta.antigravity.systemPrompt.append`, and
    resumes, rule-update relaunches, and rewind forks pass the current instructions the same way on
    `session/load`, so resumes, compactions, rewinds, and rule updates carry one current copy
    without baking stale instructions into the session.
  - **Question tag stripping.** `ask_question` `[workstream:<id>]` and `[relay:<id>]` tags are
    stripped at protocol ingress before `ToolUse` and `QuestionAsk` events leave the driver, while
    retaining `question_source` for workstream subjects and automatic relay withdrawal.

## Rationale

Before this, the mapping was scattered across the three arms of `launch_session`:
Claude consumed the whole `StagePolicy`, codex silently used only its
`permission_mode` field and dropped the tool lists, and one prompt hard-coded a
Claude tool name that broke codex. The lists were written in Claude's vocabulary,
so "just pass them to codex" was never possible — codex has no per-command gate to
receive them. Centralising the lowering makes the real divergence legible in one
file and its tests, and makes the un-reproducible guardrails a documented fact
rather than a silent gap discovered per stage.
