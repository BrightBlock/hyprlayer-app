# RFC 0001: Workflow plugins

- **Status:** Draft
- **Date:** 2026-12-17
- **Styled page:** https://claude.ai/artifact/K5B2cz2hQxxpUbCdyK4Cd6 (private until its owner shares it; this file is the version of record)

Draft for discussion. It sets the framing before anyone designs or builds. It holds no implementation plan.

## In one paragraph

Every engineering org has its own way of taking a change from idea to production: which steps run in which order, what proves a step is done, who (or which model) does each part, who reviews, and what has to be true before a merge. Today a team that wants agents to follow its way writes it down as prose (skills, rules files, playbooks) and hopes each agent reads and obeys it. A Hyprlayer **workflow plugin** packages that way of working so Hyprlayer takes part in running it. The server becomes the **referee**: it holds each workstream's place in the flow, evaluates the gates, records the evidence, and answers "what may happen next". The Lead agent or a person stays the **player** that does the work. The prose stays for *how* to do a step. The plugin takes over *when* a step may start, *what proves* it finished, and *what happens next* when an event arrives.

## Background for readers new to Hyprlayer

Hyprlayer is a desktop app for running coding agents (Claude Code, Codex and opencode, plus Antigravity in a terminal) on a project. A few terms recur below.

- **Server and desktop.** All logic runs in `hyprlayer-server`. The desktop is a client that shows it. The server can run on another machine; the desktop reaches it over ssh. One server serves one user.
- **Workstream.** One piece of work: a branch, usually in its own git worktree, with the agents working on it.
- **Stage.** The kind of work an agent session does: Research, Plan, Implement, Validate, Commit, Ship, Revise, or General. Research, Plan, Implement, Validate and Commit each start a skill (`/create_plan`, `/validate_plan`, and so on); the others start from a prompt. Each stage carries guardrails, such as "Validate may not write files". Hyprlayer lowers those onto each harness differently: tool allow and deny lists for Claude, a sandbox posture for Codex, permission rules for opencode in a terminal. A workstream's recorded stage only moves forward, but any stage can start at any time.
- **The Lead.** A long-running agent per project that spawns other agents, watches them and lands their work. It reads a list of rules, and can read a project rules file checked into the repo (`.claude/agents/lead-engineer.md`).
- **Goals.** A loop that keeps an agent working until checks pass (commands succeed, plan boxes are ticked, a model evaluator agrees, a validation report is clean) or a budget runs out.
- **Skills.** Instruction folders agents read. Hyprlayer installs them from GitHub into stores it owns, pinned in a lock file, and links them where each harness looks.
- **Agents act through git and gh.** Agents commit, push, open PRs and merge by running `git` and `gh` in their own shell. Hyprlayer watches the PR; it is not in the path of the push or the merge.

## The problem

### What is broken today

Take a rule both of our examples share: *code merges only after an agent that did not write it has verified it.*

- In pstack it is a paragraph in a shipping playbook.
- In this repo it is a section of `AGENTS.md` and a line in the Lead's rules.
- In Hyprlayer's code it is almost nothing. The plan-approval gate lives in the text of the `/create_plan` skill. Hyprlayer can parse a validation report for a goal, but nothing ties a report to a merge. Pausing before a deploy or a force-push is a Lead rule in prose, not a check.

The rule holds only while the agent remembers it. That pattern repeats, and three things follow:

1. **Nothing enforces it.** A long session, a compacted context or a different model drops the rule, and nobody notices until review.
2. **It reaches only some agents.** Hyprlayer injects configurable rules into the Lead and nowhere else. A Claude Code plugin reaches Claude and not Codex or opencode.
3. **Nobody can see it.** The desktop shows a stage name. It cannot show "this workstream waits on an independent verdict" because it does not know that rule exists.

### Who has it

- **Platform and developer-productivity teams.** They own "how we build here" and today can only publish documents and skills. They want the flow to hold without policing every PR, and to change it in one place.
- **Individual developers.** They want their company's flow to run without memorising it, and they want their own habits (pstack is one person's style made public) layered on top without a fight.
- **Plugin authors versus plugin users.** These are different people. The author writes a flow once, for many repos and many people. The user installs it, sometimes in a repo the author never saw, on a harness the author never tested. The design has to protect the user from the author as much as it serves the author.

## Goals

1. A team can express its development flow (steps, gates, roles, reviews, merge rules, and reactions to events) as one versioned package, with no change to Hyprlayer's code.
2. Where Hyprlayer or the forge sits in the path, a gate holds: an agent cannot talk its way past it. Where neither does, the brief says so, and the desktop shows the gate as advisory.
3. The flow behaves the same on Claude, Codex and opencode, and on a remote server, or the desktop names the difference.
4. The desktop shows each workstream's place in the flow and what each gate waits for.
5. Installing, updating and removing a plugin is as safe and reviewable as installing a skill today: preview, consent, pin, undo.
6. With no plugin installed, Hyprlayer behaves exactly as it does now.

## Non-goals

- **Running plugin code inside Hyprlayer's processes.** No plugin ships a library or module that the server or desktop loads. Code that runs *outside* those processes, with consent, is listed under Trust.
- **A general app-extension API.** Plugins do not add arbitrary panels, themes or commands to the desktop. Hyprlayer draws a fixed set of surfaces from plugin data.
- **Deploying.** Hyprlayer does not deploy software today. The first versions stop at merge. (Open question 8.)
- **Replacing skills.** Skills stay the unit of "how to do a step". Plugins carry and route them.
- **A marketplace.** Distribution starts as git repositories.
- **Changing the CLI's config.** The `hyprlayer` CLI stays the only writer of its `config.json` (ADR-0002).
- **Gating everything.** A flow with a gate on every step slows people down and contradicts the model case: pstack's own worker rules say "add no check, gate, sign-off or review round above" the bar in the kickoff. Gates belong on irreversible moves and on author-versus-verifier separation. Everything else is advisory by default.

## Alternatives considered

Colleagues will ask whether this needs a plugin system at all. Three shapes are on the table.

| | A. Prose, as today | B. Repo-local gates | C. Workflow plugins |
|---|---|---|---|
| What it is | Skills, rules files, Lead rules | Gates and checks in the repo's own `.hyprlayer/settings.toml`, enforced by Hyprlayer at its own transitions and by forge branch protection; harness-native plugins for content | B, plus a versioned package other repos install, with roles, reviews, triggers and step graphs |
| Enforced | No | Yes, at the points Hyprlayer or the forge controls | Same as B |
| Reaches every harness | No | Gates yes; content no | Yes, with named gaps |
| Reusable across repos | Copy and paste | Copy and paste | Install and pin |
| Cost | None | Small: extends goal checks and repo settings that exist | Large: store, consent, composition, delivery matrix |

B delivers most of worked example 2 (this repo) with little new machinery, because the repo's rules already have commands behind them. C earns its cost only when one flow must serve many repos, when it must carry roles and reviews, or when a company wants to adopt someone else's flow (pstack) and narrow it. **The phased path below starts with B and grows into C only when B is proven.**

## Core concepts

### Plugin

A **plugin** is a git repository (or a folder in one) at a pinned commit, with a manifest. It has two layers:

- **Content.** Skills, agent definitions, rules text and prompt templates. The folder layout follows Claude Code's plugin layout, because pstack already ships in it and Hyprlayer already reads installed Claude plugins. Hyprlayer never hands a downloaded plugin folder to a harness as it is: it builds a clean per-launch bundle from the parts it accepts (see Trust).
- **A flow definition.** One declarative file that names steps, gates, roles, triggers and policies. Hyprlayer reads and validates it, and never executes it.

A plugin with only content is a **content plugin**. A plugin with a flow definition is a **flow plugin**.

### Referee and player

The server holds flow state and evaluates gates. It does not do the work. The Lead, a person, or a goal loop does the work, and asks the server what may start next through the tools the Lead already uses. A flow that runs with no Lead and no person watching is a later phase.

### Flow run

A **flow run** is one workstream's trip through a flow. It is pinned to the plugin commit and the policy revision it started under, and it records step history, gate results with their evidence, waivers, and who did what. A plugin update applies to new flow runs. Moving an open flow run to a new plugin version is an explicit, recorded act that invalidates the evidence the new version no longer accepts.

### Steps, phases and stage kinds

A plugin's flow is a graph of **steps**. A step is work *between sessions*: one or more agent sessions, with gates at its edges. Each step names one of Hyprlayer's eight stage kinds, which decides its guardrails and its harness mapping; the plugin cannot change those. The step decides what a company cares about: its name ("Design", "Build", "Verify", "Land"), which skill or prompt starts it, which role runs it, which gates guard its edges, and which steps may follow.

Work *inside* one session stays prose: pstack's feature playbook has one agent trace, design, build through subagents and check its own work in a single context, on purpose. Those are **phases**. A plugin can list them so the desktop shows a checklist, but the server does not gate them. Splitting one context into six sessions to gate each phase would make the flow worse.

Hyprlayer records each session's step separately from its stage kind, so two steps of the same kind (two Plan-kind steps, say) stay distinct.

### Triggers

A flow also reacts. A **trigger** maps an event from a closed set to an action from a closed set:

- **Events:** a PR opened, its checks finished, it merged or closed; an agent went idle, stuck or exited; a gate failed; a timer fired. Most of these exist today as the Lead's wake conditions.
- **Actions:** start a step, spawn a role, notify a person, queue an item for the Lead.

This is the "agentic OS" part: pstack's overnight runs audit every hour and replace stuck agents, and its shipping playbook watches a stack until it lands. With triggers, a plugin can say so and Hyprlayer does it, instead of an agent remembering to loop.

### Hook points

| Hook point | What a plugin can attach |
|---|---|
| Workstream created | Starting step, seeded files, branch naming |
| Step entry | Skill or prompt, role, attached docs, gates that must pass first |
| Step exit | Gates that must pass before the workstream moves on |
| Transition | Which steps may follow which (skipping Plan, going back to Build) |
| Agent spawn | Role to harness, model and effort; role rules; concurrency caps |
| Review | A panel: seats, model families, vendors, who may not sit (the author) |
| Commit and push | Message, branch name and formatting checks |
| Pull request | Title and body shape, required sections |
| Merge | Pre-merge gates, merge method, stack order |
| After merge | Close plans and docs; later, a hand-off to a deploy system |
| Events | Triggers, as above |

### Where a gate can hold

A gate is only as strong as the place that checks it. Agents push and merge with `git` and `gh` themselves, so a server-side "no" does not stop a shell command. The brief names each enforcement point:

| Point | Strength | Why |
|---|---|---|
| Step start, agent spawn, goal completion, the desktop's own merge button | **Hard** | The server owns these actions |
| A required status check Hyprlayer posts to the PR, with branch protection on | **Hard**, on forges that support it | The forge refuses the merge, whoever runs it |
| A permission hold on `git push` or `gh pr merge` in the agent's tool call | **Medium**: Claude and Codex | The server holds the call through the harness's hook; an agent can still reach the shell another way |
| Prose rules to the agent | **Advisory** | Same as today |

So a plugin's merge gate means "Hyprlayer posts a required check, and the forge enforces it". Without branch protection the gate is advisory, and the desktop says so. A stronger option, where Hyprlayer performs every push and merge and agents hold no forge credentials, is Open question 1.

### Gates

A **gate** is a condition the server evaluates and records against a specific tree. Gate kinds:

- **Command.** A command exits zero in the worktree (`cargo xtask lint`). It can depend on which paths changed.
- **Artifact.** A file or document exists and has a checkable shape: a plan with no open boxes, a PR body with the required headings.
- **Verdict.** A named verifier returned an accepted verdict. The plugin sets three things: where the verdict is read (the session's reply, a document, a PR comment), which tokens count (`verdict: promote`; `PASS`, `PASS+NOTES`), and how freshness is judged (same head; same `git patch-id`; same merged tree). Evidence is bound to the repository, PR, head, base, the tree tested and the policy revision.
- **Judged.** A model reads something and decides ("a data shape is named in the plan"). This is weaker evidence, labelled as such, and advisory unless the project says otherwise. It reuses the goal loop's evaluator check.
- **Human.** A person approved in the desktop.
- **Composite.** All of, or any of, other gates.

Gate kinds extend the goal loop's existing check type; they are not a parallel system. The goal loop already runs commands, plan-box checks, an evaluator and a validation-report parser.

Each gate result is one of **passed**, **failed**, **skipped** (not triggered, which is not the same as passed), **error** (crashed, timed out, or the outcome is unknown) or **waived**. An error blocks like a failure. The plugin sets retries, a timeout and a cost cap per gate, and when the gate runs (on a step exit or merge request, never on every turn). Identical runs against the same tree reuse the stored result.

### Independence

"A verdict from an agent that did not write the code" needs more than session lineage, which records only who spawned whom and loses terminal links on restart. The server assigns the verifier before it starts, launches it read-only against a fixed snapshot of the tree, and accepts a structured result only from that assigned run. Any session that had write access while the tree changed counts as an author of that tree.

### Roles

A **role** is a named job in the flow ("implementer", "verifier", "panel seat"). A plugin describes a role by what it needs (a coding tier, a verifier tier, "a different vendor from the author") and a preferred harness, model and effort. Hyprlayer resolves that against the harnesses and models the user actually has, and says when it cannot. Each role also carries rules text every agent in it receives. pstack's model routing (`/setup-pstack`) is this table.

### What a plugin contributes

- Skills and agent definitions, delivered per launch.
- Rules for the agents of a role, not only the Lead.
- Prompts and templates for steps, within limits where a harness needs a fixed shape (Codex's two-turn stages keep their structure).
- Policies: concurrency caps on agents this server spawns, which steps the Lead may start alone.
- Checks for gates.
- Triggers.
- UI data: step and gate names, waiver wording, a settings form. Hyprlayer draws them.

### What a plugin can never do

- Load code into the server or desktop process.
- Grant an agent more than the user's permission mode allows, or widen a stage kind's guardrails.
- Read or send credentials, tokens or the user's account session.
- Turn off a Hyprlayer guardrail, or a required gate of a plugin it does not extend.
- Push, merge or publish by itself. It can add requirements to those acts; an agent or person still performs them under existing permissions.
- Define database schema, change the wire protocol, or write the CLI's config.

## Worked example 1: pstack as a plugin

pstack 0.15.48 is a published bundle of 59 skills: an entry skill (`poteto-mode`) that routes to 22 playbooks, workflow skills such as architect, arena, swarm, interrogate and show-me-your-work, and 24 principle skills. Its flow lives in the playbooks.

pstack would need a port, not a straight install. It names Cursor model slugs and tools, depends on a second plugin (`cursor-team-kit`, for `/deslop` and its UI and CLI control skills), and reads sibling docs by relative path. Its own Claude Code adapter already does part of this mapping.

| pstack today | As a plugin |
|---|---|
| `poteto-mode` matches the task to a playbook | A starting step that picks a sub-flow; the desktop shows which one (Phase 4) |
| Feature playbook: trace, architect, checkpoint, delegate, verify, commit in small units, interrogate if contested, open a PR | Steps Design, Build and Ship, each one session with the playbook's items shown as phases inside it. The gate is at the edge: Ship needs a passing Verify step |
| Shipping: "only a verdict from an agent that did not write the code counts"; one verifier per PR posting `PASS`, `PASS+NOTES` or `FAIL` | A Verify step per PR with an assigned, read-only verifier and a verdict gate reading those tokens from the PR |
| Land only the contiguous verified run, bottom-up; trust an old verdict only if `git patch-id` matches | A merge gate with patch-id freshness, plus a bottom-up stack order policy |
| `/setup-pstack` roles: code on Opus at xhigh; panels of Fable, Opus and Gemini | The role table. The panel is three seats from two vendors: Fable and Opus are both Anthropic, a point pstack's own setup skill makes |
| `show-me-your-work` trail for unattended runs | An artifact gate on long or unattended workstreams, advisory by default |
| `worker.md`, the rules every spawned agent must read first | Role rules Hyprlayer injects into every agent the flow spawns |
| Autopilot's hourly audit and the stack watcher | Triggers: a timer that checks agents and a PR event that advances the stack |
| "Always pause for deploys, force-push, data deletion" | Today a Lead prose rule. A plugin can make push and merge holds where the enforcement table allows |

Two parts stay as they are. **Cursor-only features** (Bugbot, Automations, cloud agents) drop out; pstack's adapter already skips them. **The principles** are reasoning advice and stay skills.

## Worked example 2: this repo's rules as a plugin

`AGENTS.md`, `.claude/rules/` and `.claude/agents/lead-engineer.md` are this project's company standard. Many rules already have a command behind them, which is why shape B covers most of it.

| This repo today | As a plugin |
|---|---|
| `cargo fmt`, clippy and `cargo xtask lint` before every push | A required command gate before PR and merge |
| No unit tests (the lint refuses them) | Covered by the lint gate. A rule that already has a check is the easiest to carry |
| A change to a TLA+ skill's trigger files runs that skill's `check.sh` | A command gate that depends on changed paths |
| A server crate change needs a version bump before release | Stays in `cargo xtask preflight`; it gates the release, not the merge |
| Merging (see below) | A composite merge gate |
| Stacks merge bottom-up, pinned to the validated head; trees compared with `git merge-tree` | Stack order policy plus a verdict gate with tree freshness |
| One heavy job per host; at most six live agents | Caps on agents this server spawns. A host-wide lock across users and shells is out of one server's reach |
| No AI attribution in commits or PRs | A command gate on commit messages and PR body |
| `lead-engineer.md` routes pstack skills and lists those it does *not* use | A project plugin that extends pstack and narrows it |

The merge rule, written as a gate, is conjunctive with one choice inside it:

- the forge's required checks (`CLAAssistant`) pass, **and**
- the compile gate passes at the head, **and**
- one of: every TLA+ check the change triggers passed at the stack's tip with the implementer's checks green; or a validator's `verdict: promote` at this head; or the change is small, triggers no TLA+ check, and the Lead read the diff,
- **unless** the owner asked for validation, which makes the validator's verdict required.

Two real conflicts with pstack show up here. pstack's `worker.md` says "never call a tool that shows a person a question"; this repo's briefs say "ask any question through the composer". pstack's shipping playbook advances a stack with `git push --force-with-lease`; this repo says "never force-push" and merges `origin/main` into the branch instead. The composition rules below have to settle both.

## Where plugins run

Everything runs in the server, because the runtime lives there (ADR-0009).

- **Fetch and store.** The server fetches a plugin from git, checks the pinned commit and content hash, and keeps it in a store it owns. Corporate plugins live in private and self-hosted git, so the source has to accept any git URL with the user's own git credentials, beyond the GitHub and skills.sh sources skills accept today.
- **Remote hosts.** A server on a remote host fetches its own copy. The project pins the commit, so a laptop and a build box run the same flow.
- **Missing plugin fails closed.** A host that cannot fetch a required plugin uses a verified cached copy at the pinned commit if it has one. If not, governed actions (the gates' merge checks, governed step starts) are blocked with a remedy, and the desktop says why. It never runs the project with no flow because the network blinked.
- **Delivery to agents.** Content goes per launch, never into the user's global folders. The paths differ by harness and mode, and several need work:

| | Chat (composer) | Terminal (PTY) |
|---|---|---|
| Claude | Plugin dir on the command line; the driver takes one dir today, so plugins must merge into one bundle | Same; stage guardrails apply |
| Codex | Skills through its extra skill roots; rules through developer instructions, which Hyprlayer skips when the user's own Codex config sets them | No plugin dir passed today; terminal launches carry stage guardrails only for Claude |
| opencode | One shared `opencode serve` per profile, with no per-launch skill folder or instruction channel; the Lead refuses opencode | Permission rules through its config; skills need a path |
| Antigravity | n/a | Hyprlayer hand-translates one skill today |

Phase 2 closes these gaps for Claude and Codex first. Until a cell is closed, the desktop marks a flow's content as not delivered there.

- **Gates run on the server host**, in the workstream's worktree, under the execution rules in Trust.

## Trust, permissions and sandboxing

A plugin is someone else's instructions running against your code with your agents' permissions. The design starts from that.

- **Clean bundles only.** Hyprlayer builds each launch's bundle from the plugin's skills and agent definitions. It refuses, or asks for separate consent for, anything that would make a harness run code: Claude plugin `hooks/`, `.mcp.json` servers, executables. Skill installs today flag scripts and pre-approved shell access but not plugin hooks or MCP configs; that check has to grow.
- **Consent belongs to the person, not the repo.** A checked-in lock file proves which commit a project wants. It does not prove that *you* agreed to run its commands. Consent is stored per user, keyed by plugin, commit and the list of commands it runs. Cloning a repo, checking out a branch or restoring from a lock asks again when that key is new.
- **Instruction changes are behaviour changes.** An update that changes rules text changes what agents do, so it shows a diff and asks again, the same as a new gate command.
- **Policy comes from the trusted base.** Required gates and flows come from the project's base branch (its main checkout), never from a worktree an agent can write to. A branch that edits `.hyprlayer/` changes its own policy only once it merges. Removing a plugin or a required gate is a recorded act.
- **Plugins only tighten.** A plugin can add gates, narrow tools and lower permission modes. It cannot raise a mode above the user's or widen a stage kind's tool lists. The server checks this when it loads a flow and refuses one that tries.
- **Gate commands are not sandboxed today.** Goal command checks run as the user's own login shell. Hyprlayer's only OS sandbox (the Lead's) needs Linux and Codex, fails on Windows, and allows all outbound network. So in early phases a gate command has exactly the trust of a repo script: the user sees it and consents to it. Before third-party plugins can run commands, Hyprlayer needs a gate runner with its own checkout, a minimal environment, no inherited credentials, sockets or `HYPRLAYER_*` variables, and network off by default. A plugin's promise of "network only to these hosts" is only as good as that runner.
- **Code that runs outside Hyprlayer's processes,** each with consent: gate commands; scripts inside skills that agents run (pstack ships a TypeScript PR watcher and shell scripts); and, if allowed, MCP servers a plugin ships (Open question 6).
- **Prompt injection remains.** A plugin's rules reach agents as written. A hostile plugin can tell an agent to leak code within that agent's permissions. Consent, pinning and "plugins only tighten" limit the damage. Signing and an org allowlist (Open question 5) are the next layer.

## Distribution, versioning and updates

- **Source.** Any git URL plus a ref. A branch floats and shows updates; a tag or commit is pinned.
- **Lock.** One project lock, beside the project's skill lock rather than in a second folder, so a repo has one place that says what it installs. User scope locks in the user's config directory.
- **Compatibility.** The manifest carries a semver version and the oldest Hyprlayer server it needs. A server too old refuses it with a remedy. Whether a given desktop can show flow features is negotiated separately, as the desktop and server already negotiate new event kinds: an older desktop must not be disconnected by a newer server's flow events.
- **Dependencies.** A plugin may extend one other plugin (this repo's plugin extends pstack), with a version range. One level, no diamonds.
- **Restore.** A fresh checkout restores plugins from the lock, then asks for consent where it is new.
- **Removal.** Removing a plugin stops delivering its content. Open flow runs keep their pinned copy until they finish or someone moves them, on the record.

## When plugins, or a plugin and the user, disagree

Settings come in three kinds.

1. **Constraints add up.** Gates, denied tools, lowered permission modes and concurrency caps combine, and the strictest wins. Two sibling plugins' merge gates both have to pass.
2. **Contributions merge.** Skills, roles and rules from several plugins all apply. Two skills with one name is an install-time error the user settles.
3. **Preferences follow precedence.** A role's model, a step's prompt wording: the more specific layer wins, highest first: your own setting for this project; the project's checked-in settings; the project plugin; the plugin it extends; Hyprlayer's defaults.

Four refinements came out of review:

- **Extending is not the same as stacking.** A project plugin that *extends* another may replace or switch off that plugin's parts, gates included, because the project owns its flow. Sibling plugins (a security team's gates beside a product flow) only add.
- **Your plugins sit below the project's.** A user-scope plugin adds content and preferences. It cannot bring its own flow into a project that has one, and the project's pin wins when versions differ.
- **A restriction must leave a way through.** Denying `--force-with-lease` breaks pstack's way of advancing a stack. So the layer that denies a method must supply a replacement (this repo: merge `origin/main` into the branch and compare trees), or Hyprlayer reports the flow as unsatisfiable when it loads, before any agent starts.
- **Constraints are shared; preferences are personal.** Merge method, required reviewers and panel make-up are project constraints, the same for everyone. Only preferences vary by person. Each PR records the one policy revision it was judged under.

Between a person and a required gate, the person cannot silently switch it off. Whether they may waive it, and who, is Open question 2. A waiver is bound to the person, the gate, the policy revision and the head, and shows on the PR.

Prose cannot be merged by a machine. When two plugins give agents contradictory instructions ("never ask a person" against "ask through the composer"), Hyprlayer cannot tell. Anything that matters as a rule should be a gate or a policy, where the rules above apply. For the prose that remains, the desktop shows which plugin's rules each agent received, and an extending plugin can switch off named pieces of its parent, as `lead-engineer.md` already does by hand. Every conflict the server resolves shows in the desktop. Nothing resolves silently.

## Relation to existing decisions

| ADR | What changes |
|---|---|
| 0004 Vocabulary | Stage kinds stay a closed enum. New closed types (gate kind, gate result, trigger event, plugin scope) follow the standard. Step names are plugin data, stored as their own field beside the stage kind |
| 0007 Harness capability layer | `launch_policy` stays the one place that maps a stage kind to a harness, and gains one input: the step's narrowing. Terminal launches for harnesses other than Claude do not go through it today; they need to |
| 0008 Runtime boundary | Plugin loading uses the runtime's injected paths, with no ambient home or environment reads |
| 0009 Server | Plugins live and run in the server; new flow events are offered only to desktops that announce support; a plugin carries a minimum server version |
| 0010 Skill installs | The plugin store reuses preview, lock and restore, adds per-user consent, accepts any git source, and builds per-launch bundles like the orchestration plugin, never linking into global harness folders |
| 0013 Desktop | No plugin code in the desktop. New compiled-in views draw flow state, gates and waivers, refreshed through the existing query invalidation |
| 0002 CLI config | Unchanged |

A new ADR, **ADR-0014: Workflow plugins**, would record: referee and player; the enforcement table; steps on closed stage kinds; gate kinds and results; "plugins only tighten"; policy from the trusted base; fail-closed loading; per-user consent; and the composition rules. Amendments to 0007 and 0010 follow when the work starts.

## Phased path

Each phase is useful on its own and tests the riskiest open question before the next builds on it.

**Phase 0, today.** `lead-engineer.md` is a one-file, Lead-only, unenforced content plugin. This repo uses it to route pstack.

**Phase 1, one gate, end to end, in the repo.** No install, no store, no roles. A repo declares gates in its checked-in `.hyprlayer/settings.toml`, read from its base branch: the compile gate and the independent-verdict merge gate. Hyprlayer evaluates them, posts a required check to the PR, and shows each gate's state on the workstream. This repo runs it on itself. *Risk it tests:* does an enforced gate change behaviour, or do people and agents route around it? We count Lead corrections for those rules before and after.

**Phase 2, content and rules from pinned plugins.** Install from any git source with preview, per-user consent and a lock. Clean per-launch bundles. Rules reach every agent of a flow, not only the Lead. Close the delivery matrix for Claude and Codex in both modes. *Risk it tests:* can one package reach several harnesses the same way, locally and on a remote host?

**Phase 3, roles, verifiers and extension.** Role tiers resolved per user; assigned read-only verifiers and verdict gates with freshness; review panels; a project plugin extending another. The isolated gate runner lands here, before third-party commands. *Risk it tests:* this repo extending pstack, with both conflicts settled.

**Phase 4, flows and triggers.** Step graphs on stage kinds, sub-flows picked at the start, triggers, flow runs without a Lead, after-merge hand-offs, and an org-level lock if Open questions 2 and 5 say yes.

## How we would know it worked

- **Both examples fit.** pstack's feature and shipping flows, after the port, and this repo's merge rule run as plugins with no Rust change per plugin. Anything that does not fit is a listed gap, not a workaround in prose.
- **Gates hold where the table says they do.** In a test repo with branch protection, an agent told to merge without a verdict runs `gh pr merge` and the forge refuses it. Without protection, the desktop shows the gate as advisory.
- **Same flow everywhere.** The same plugin at the same commit gives the same steps and gates on a laptop server and a remote one, and the same refusal when the plugin cannot be fetched.
- **Fewer repeated corrections.** In this repo, corrections of the Lead for rules a gate now enforces drop. We count those from transcripts today, so we have a baseline.
- **Uninstalled means unchanged.** With no plugin, the E2E scenarios produce today's goldens.
- **Authors can write one.** Someone outside the team writes a working plugin from the docs in a day.

## Open questions for colleagues

1. **How hard should the merge gate be?** (a) Hyprlayer posts a required check and relies on branch protection; (b) Hyprlayer performs every push and merge and agents hold no forge credentials. *Leaning:* (a) now; (b) only if teams without branch protection need it.
2. **Can a person waive a required gate?** Never; with a recorded reason shown on the PR; or only a named role. *Leaning:* recorded reason in Phase 1, org lock in Phase 4.
3. **One flow plugin per project, or several?** *Leaning:* one flow owner, any number of sibling gate and content plugins.
4. **Reuse the Claude plugin layout or define our own?** *Leaning:* reuse the layout for content, own the flow file, and build clean bundles.
5. **Signing and org allowlists.** Is pinning plus per-user consent enough before third-party plugins, or do we need signatures first?
6. **Plugin-shipped MCP servers.** Allow them, with consent, as a way for a plugin to give agents new tools? They run code outside Hyprlayer with the agent's reach.
7. **Does activating a plugin count as naming its skills?** The Lead's rule "skills only when named" would otherwise block a plugin's own skills.
8. **Deploy.** Should Hyprlayer ever start a deploy, or stop at merge and hand off?
9. **Open stage kinds?** A company may want a "Security review" kind with its own guardrails. *Leaning:* map it to Validate with a narrower tool list; revisit if three real plugins hit the wall.
10. **What happens to `lead-engineer.md`?** Does it become a plugin, or stay as the light path for one repo's rules?

## Review

The draft was reviewed by three seats, run two at a time. Each finding below is marked **accepted** (the brief changed), **rejected** (with the reason), or **open** (moved to Open questions).

### Advisor: Claude Fable

| Finding | Outcome |
|---|---|
| The brief covers constraining and leaves out acting; add triggers from closed events to closed actions | Accepted: Triggers concept, hook row, pstack mapping, Phase 4 |
| It never says who drives the flow | Accepted: "referee and player" in the summary and concepts |
| Gates have no stated chokepoint; agents merge with `gh` | Accepted: "Where a gate can hold" table; merge gate is a forge check; Open question 1 |
| pstack's feature playbook is one session, not six | Accepted: steps versus phases; pstack remapped to Design, Build, Verify, Land |
| pstack opposes added gates (`worker.md`) and the Lead's "named skills only" rule | Accepted: non-goal "gating everything"; Open question 7 |
| "Strictest wins" leaves force-push with no way through | Accepted: "a restriction must leave a way through" and the unsatisfiable-flow check |
| Verdict source, tokens and freshness are plugin data | Accepted: verdict gate parameters |
| A model-judged gate kind is missing | Accepted: Judged gate, advisory by default, reusing the goal evaluator |
| "No plugin code" is already untrue | Accepted: non-goal reworded; out-of-process code listed under Trust; Open question 6 |
| Deploy-pause is prose, and stages do have a forward-only rank | Accepted: both corrected |
| Phase 1 should be one gate end to end | Accepted: new Phase 1 |
| Flow state needs an owner; plugin updates mid-workstream | Accepted: Flow run concept; "never changes the database" became "never defines schema" |
| pstack counts wrong | Accepted: 59 skills, 24 principles, 22 playbooks |

### Adversary 1: Antigravity (Gemini 4 Neon)

| Finding | Outcome |
|---|---|
| The server is not in the path of push, PR or merge | Accepted, same as the advisor's chokepoint finding |
| Gate commands do not inherit a sandbox; no uniform sandbox exists | Accepted: Trust states today's posture and the isolated runner Phase 3 needs |
| Passing a downloaded Claude plugin dir runs its hooks and MCP servers | Accepted: clean per-launch bundles |
| Repo-checked activation and silent restore are an attack path | Accepted: per-user consent, policy from the trusted base, restore asks again |
| Per-launch delivery does not work as described for Codex, opencode, PTY and Antigravity | Accepted: delivery matrix with named gaps; Phase 2 closes Claude and Codex first |
| Missing plugin fails open; stale verdicts, mid-flow updates, crashed or flaky gates, gate cost | Accepted: fail closed with cached copies; gate results, retries, caps; flow runs pinned |
| Phases misordered: verdict gates need roles; delivery before enforcement | Accepted: phases reordered |
| pstack facts: counts, two vendors not three, `cursor-team-kit` dependency, no Gemini harness | Accepted: pstack needs a port; panel is two vendors; roles resolve to what the user has |
| Precedence contradicts extending pstack; user-scope plugins missing; two people on one repo | Accepted: extending versus stacking; user plugins below the project; shared constraints |
| Session lineage cannot prove independence | Accepted: assigned read-only verifier, writer tracking per tree |
| ADR friction: GitHub-only sources, two lock folders, event compatibility, `Stage`-keyed state, PTY launches skip `launch_policy` | Accepted: each added to the ADR table or Distribution |
| Host-wide caps and fixed model tables overreach | Accepted: caps scoped to this server; roles as tiers |
| No simpler alternative evaluated | Accepted: Alternatives considered, and Phase 1 is shape B |
| Minor facts: not every stage starts a skill; opencode PTY gets permission rules; validation reports are parsed | Accepted: Background and the problem section corrected |

### Adversary 2: Codex

| Finding | Outcome |
|---|---|
| The server does not control merges or pushes | Accepted, merged with the same finding from the other seats |
| A missing plugin disables policy, and a branch can rewrite its own | Accepted: fail closed; policy from the trusted base |
| Command gates lack the promised isolation | Accepted: isolated runner requirement |
| Content install can grant more than the preview shows; a repo hash proves consistency only | Accepted: clean bundles, instruction changes re-consent, per-user consent |
| A verdict can survive a material change | Accepted: evidence bound to repo, PR, head, base, tree and policy; freshness choice |
| Lineage cannot prove independence | Accepted, merged with agy's finding |
| The example merge predicate admits forbidden merges (any-of, missing CLA, owner-requested validation) | Accepted: the merge rule is rewritten as conjunctive with one choice inside; server bump moved to release preflight |
| Two people can authorize different outcomes | Accepted: constraints versus preferences; waivers bound to a person and head |
| Crashes and flaky checks have no outcome | Accepted: error result blocks; retries and caps |
| A deny leaves no shipping path | Accepted, merged with the advisor's finding |
| Panel vendors miscounted; this repo's panel is opt-in | Accepted: two vendors, families and vendors kept apart |
| Stage labels overstate protection | Accepted, merged with the advisor's correction |
| Phase 1 assumes portable content and compatible desktops | Accepted: delivery matrix; event compatibility in Distribution |
| Test enforcement before building distribution | Accepted: new Phase 1 |

### Rejected or left open

No finding was rejected outright. Three became open questions rather than decisions, because they are product calls: how hard the merge gate should be (Open question 1), whether plugins may ship MCP servers (6), and whether activating a plugin counts as naming its skills (7). Codex's suggestion of an exclusive publishing service that holds all forge credentials is Open question 1's option (b), not the leaning.
