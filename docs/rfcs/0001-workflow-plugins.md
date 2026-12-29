# RFC 0001: Workflow plugins

- **Status:** Draft
- **Date:** 2026-12-17, revised 2026-12-29
- **Structure:** [`0001-structure.md`](0001-structure.md) covers the folder layout, the manifest, how a flow is written and how layers override each other
- **Styled page:** https://claude.ai/artifact/K5B2cz2hQxxpUbCdyK4Cd6 (private until its owner shares it; it shows the 2026-12-17 draft, and this file is the version of record)

This draft sets out what workflow plugins are, who decides what, and the order to build them in. It holds no implementation plan.

## Changed on 2026-12-29

The project's owner reviewed the direction. Four things changed:

- **Plugins come first.** We build the plugin system instead of adding settings to today's fixed stages.
- **Today's workflow becomes the first plugin.** It is built in and always loaded. The first draft treated it as what happens when no plugin exists.
- **Any stage can run any skill or custom instructions.** The first draft let a plugin choose a step's skill and kept the stage's permissions fixed.
- **Permissions belong to the plugin.** The first draft said "plugins only tighten": no plugin could give an agent more access than Hyprlayer's stages or the user's mode allowed. That rule is gone. The owner's reason is that the user decides which risks to accept, and a limit Hyprlayer imposes is one it must later patch for every user it gets in the way of.

The phases were reordered to match. The review at the end is kept as written, with a note on the outcomes this reverses.

## In one paragraph

Every engineering team has its own way of taking a change from idea to production: which steps run, what proves a step is done, who or which model does each part, and what must be true before a merge. Today a team that wants agents to follow its way writes it down as prose and hopes each agent obeys. A Hyprlayer **workflow plugin** packages that way of working. It says what each stage runs, what the stage must produce, and what its agent may do. Hyprlayer is the **referee**: it holds each piece of work's place in the flow, checks the gates and records the evidence. An agent or a person is the **player** that does the work. The workflow Hyprlayer ships today becomes the first plugin, and users can change it or replace it.

## Background for readers new to Hyprlayer

Hyprlayer is a desktop app for running coding agents on a project. It drives Claude Code, Codex, OpenCode and Antigravity, either in its own chat or in a terminal.

- **Harness.** One of those agent programs.
- **Server and desktop.** All logic runs in `hyprlayer-server`, which may be on another machine. The desktop is a client that shows it. One server serves one user.
- **Workstream.** One piece of work: a branch, usually in its own git worktree, with the agents working on it.
- **Stage.** The kind of work an agent session does: Research, Plan, Implement, Validate, Commit, Ship, Revise or General. Today each stage's prompt and permissions are fixed in Hyprlayer's code. Only the Commit and Ship prompts can be edited, in **Workshop → Prompts**.
- **Permission mode.** The user's choice of how often an agent stops to ask, from read-only planning to full access.
- **The Lead.** A long-running agent per project that starts other agents, watches them and lands their work.
- **Goal.** A loop that keeps an agent working until its checks pass or a budget runs out.
- **Merge queue.** Hyprlayer's queue tests finished pull requests together and merges them in order.
- **Skill.** A folder of instructions an agent reads. The skills behind today's stages ship with the separate `hyprlayer` command-line tool.

Agents commit, push and open pull requests by running `git` and `gh` in their own shell. Hyprlayer is not in the path of those commands.

## The problem

Take a rule that both examples below share: *code merges only after an agent that did not write it has checked it.* In pstack it is a paragraph in a playbook. In this repo it is a section of `AGENTS.md`. In Hyprlayer it is a sentence in the Lead's rules. The merge queue tests what it merges, but it does not ask whether anyone reviewed it.

1. **Nothing enforces such a rule.** A long session, a compacted context or a different model drops it.
2. **It reaches only some agents.** Hyprlayer gives configurable rules to the Lead and nobody else.
3. **Nobody can see it.** The desktop cannot show "waiting for an independent review", because it does not know the rule exists.
4. **The stages are ours, not the user's.** A user who prefers another planning or review skill cannot put it on the Plan or Validate button. A user who finds a stage's permissions too tight has to wait for us to change the code.

## Goals

1. A team can express its flow as one versioned package, with no change to Hyprlayer's code.
2. Hyprlayer's own workflow uses the same mechanism as everyone else's.
3. The user can see what each stage may do, and nothing gets more access than the user accepted.
4. Where Hyprlayer or the code host is in the path, a gate holds. Where neither is, the desktop shows the gate as advisory.
5. A flow behaves the same on every harness and on a remote server, or the desktop names the difference.
6. A user who changes nothing sees no difference.

## Non-goals

- **Running plugin code inside Hyprlayer.** The server and the desktop never load a plugin's code.
- **A general extension API.** Plugins do not add panels, themes or commands. Hyprlayer draws its own screens from plugin data.
- **Deciding how much access is too much.** Hyprlayer shows it, and the user decides.
- **Deploying.** The first versions stop at merge.
- **A marketplace.** Distribution starts with git repositories.
- **Gating everything.** Gates belong on moves that are hard to undo and on keeping author and reviewer apart.

## Alternatives considered

| | A. Prose, as today | B. Separate settings on today's stages | C. Workflow plugins |
|---|---|---|---|
| Choice of skill and access | Commit and Ship prompts only | Yes, one setting at a time | Yes |
| Reusable across repos | Copy and paste | Copy and paste | Install and pin |
| Cost | None | Small at first, and later replaced by C | Large |

The first draft started with B's gates and grew into C. We now start with C, because each B setting would be a second way to say what a plugin says.

## Core concepts

### Plugin

A **plugin** is a versioned package with two parts. Its **content** is skills, agent definitions and rules text. Its **flow definition** names stages, permission levels, gates, roles and triggers. Hyprlayer reads the flow definition and never executes it. The package's layout and formats are in [`0001-structure.md`](0001-structure.md).

### The default plugin

Hyprlayer's spec-driven workflow is the first plugin: research, plan, implement, validate, commit and ship. The Revise and General stages come with it. It is part of Hyprlayer, always loaded, and needs no install or consent. It has no private powers. Whatever it can say about a stage, another plugin can say too.

Rules that describe how *we* work belong to this plugin. For example, "a validator that edits code loses its approval" is a rule of our workflow. Hyprlayer supplies the facts (this session changed these files), and the plugin decides what they mean.

**Who owns its skills.** We recommend this split:

- The default plugin's definition ships inside the server and names its skills.
- The skills stay with the command-line tool, because people use them without the app. The definition states the oldest skill release it works with, so a mismatch is reported instead of breaking a stage.
- A Commit or Ship prompt the user has edited becomes that user's own change to the stage. The upgrade keeps it as it is.

### Referee and player

The server holds the flow's state and evaluates gates. It does not do the work. The Lead, a person or a goal does the work and asks the server what may start next. A flow that runs with nobody watching comes last.

### Stages and steps

A flow is made of **steps**, such as "Design" or "Security review". A step is one or more agent sessions with gates at its edges. Each step has one of today's eight stages as its kind. The kind tells Hyprlayer what to read when the step ends and where to show it. It no longer decides permissions.

For each stage or step a plugin sets:

- **What starts it.** Any skill, or custom instructions.
- **What it must produce.** Its output contract.
- **What its agent may do.** Its permission level.

Work *inside* one session stays prose. pstack's feature playbook has one agent design, build and check its work in a single context, on purpose. A plugin can list such phases so the desktop shows a checklist, but the server does not gate them.

A **flow run** is one workstream's trip through a flow. It is pinned to the plugin version it started under. Moving it to a newer version is a recorded act.

### Output contracts

An **output contract** says what a finished stage leaves behind for the app to use. It belongs to the stage, so it stays the same when the skill changes. Today the contracts are implied by code that reads what our own skills write:

| Stage | What the app reads | What uses it | When it is missing today |
|---|---|---|---|
| Research | A research document | The library; attaching it to a plan | Nothing to attach |
| Plan | A plan document with a status and phases of checkboxes | **Approve & build**, progress by phase, goals | A plan written only in the chat cannot be approved |
| Implement | Changes in the worktree, and optional review notes | The diff view, with each note beside its line | No notes appear. Nothing breaks |
| Validate | A reply with a "Validation Report" heading, and the findings under it | The validation card and goals | A goal records an error, and ends after three check errors in a row |
| Commit, Ship | Git and the pull request itself | The board and the merge queue | Any skill that commits or opens a pull request meets the contract |

A goal passes when the report has no open issue or failed check and the plan has no open box. It does not read the report's `verdict:` line. Only people and the Lead do.

For a stage that runs someone else's skill, we propose:

1. Hyprlayer adds the contract to the agent's instructions, as it already does for review notes.
2. The app checks for the output when the turn ends. A missing output does not fail the session, and the work is kept.
3. The app says what is missing and what that turns off. For example: "This stage finished without a plan document, so there is nothing to approve."
4. The user can ask the agent to write it, pick an existing document, or go on without it.
5. Hyprlayer never invents the output. A goal or gate that needs a missing report records an error, never a pass.

pstack's `interrogate` on Validate shows why this matters. Its reply has intent, findings and dropped items, with no "Validation Report" heading, so today's goal would call it an error. It also runs code in worktrees of its own, which today's Validate permissions hold back. The swap needs both the contract and a wider level.

### Permission levels

A **permission level** answers five questions about a stage, in words that belong to no harness:

1. Where may the agent write: nowhere, documents only, the worktree, or anywhere?
2. May it run commands?
3. May it use the network?
4. May it commit, push, and open or merge pull requests?
5. When does it stop and ask?

Any answer is allowed, including "everything, never ask". The plugin states the level once. `launch_policy`, the one function that turns a stage into harness settings today, translates it for each harness.

The harnesses are not equally able to hold a level. This is what Hyprlayer applies today:

| Harness | In chat | In a terminal | What it cannot do |
|---|---|---|---|
| Claude | Allow and deny lists of tools and commands, plus the mode | The same | A denied command is matched by its text, so a script can do the same thing |
| Codex | A sandbox (read-only, worktree or everything), when to ask, and network access | Full access or the user's own Codex settings | Allow or deny one command. "Commit but never push" becomes "ask before every command" |
| OpenCode | Nothing. The user's own OpenCode settings apply | Allow, ask or deny for shell and for edits, when another agent started it | Hold any level in chat |
| Antigravity | The mode, plus a check before each tool call that can refuse a command or a file | The mode only | Hold a level's refusals in a terminal |

Hyprlayer tells the user the truth about each pairing, before the stage starts, in one of three words:

- **Enforced.** The harness holds the level.
- **Approximate.** The harness holds something close, and the app says what differs. For example: "Codex can't block single commands. It will ask before each one."
- **Not enforced.** For example: "OpenCode chat uses your OpenCode settings. This level is not applied."

When a harness cannot refuse something the level refuses, it asks instead. When it cannot ask either, or the user picked a mode that never asks, the app says "not enforced". It never widens access silently.

One known fault shows the need. Validate on Codex runs read-only in every mode, full access included, so it cannot build or run tests without asking. Codex has no setting for "run the tests but leave the source alone", because a build writes files. The default plugin should let Codex write in the worktree during Validate, call that approximate, and report any source file that changed.

### The plugin's level and the user's mode

**Recommendation: the user's choice wins, whether it is stricter or more open than the plugin. Without one, the accepted plugin's level applies in full.**

- **No choice made.** The stage runs at the level the user accepted, even if that is more open than the mode they use elsewhere. Accepting the plugin was the yes.
- **A mode picked for this session.** It replaces the plugin's answer to "when does it ask", for that session only. A read-only mode also stops writes.
- **A changed stage.** A mode says nothing about "this stage never pushes". The user removes such a refusal by changing the stage, for one session or for good. Hyprlayer allows any change.
- **What the user sees.** The status bar shows what is in force and who set it: "Full access, set by pstack", or "Asks before edits, your choice. pstack uses full access". If a refusal still applies, it says so: "Full access. This stage doesn't push."

This is close to today's rule, where a user's pick replaces the stage's default mode. The exceptions are Validate and Commit on Codex and Antigravity, which override parts of the pick. Phase 1 keeps those exceptions. Phase 2 replaces them with the rule above, so full access on Codex will mean full access in Commit too.

**When an agent starts the stage.** Today an agent cannot start another agent in a higher mode than its own. We recommend one exception. When the Lead starts a stage of an accepted flow, the stage runs at the accepted level, because the user agreed to that level for that stage. Every other agent keeps today's limit. The acceptance screen must say that the Lead can start these stages. This is Open question 1.

### Limits Hyprlayer cannot lift

Some limits sit outside Hyprlayer: branch protection on GitHub, a company's managed settings for a harness, and what the harness itself allows. When one of these blocks a stage, the app names it as the reason. For example: "GitHub requires a review on `main`". It never presents such a limit as its own.

### Gates

A **gate** is a condition the server checks and records against an exact version of the code:

- **Command.** A command exits zero, optionally only when certain paths changed.
- **Artifact.** A file or document exists and has a checkable shape.
- **Verdict.** A named reviewer returned an accepted answer. The plugin says where to read it, which words count, and when a later change makes it stale.
- **Judged.** A model reads something and decides. This is weaker evidence, labelled as such, and advisory by default.
- **Human.** A person approved it in the desktop.
- **Composite.** All of, or any of, other gates.

A result is **passed**, **failed**, **skipped**, **error** or **waived**. An error blocks as a failure does.

Independence needs more than knowing which agent started which. For an independent verdict, the server assigns the reviewer before it starts and accepts an answer only from that session. Any session that could write while the code changed counts as an author. Whether the reviewer must also be read-only is the plugin's choice.

### Where a gate can hold

Agents push and merge with `git` and `gh`, so a "no" from the server does not stop a shell command. A gate is as strong as the place that checks it:

| Point | Strength | Why |
|---|---|---|
| Starting a step or an agent, finishing a goal, the merge queue, the desktop's merge button | **Hard** for work that goes through them | The server performs these actions |
| A required status check on the pull request, with branch protection on | **Hard**, if agents cannot post that check or bypass the protection | The code host refuses the merge, whoever asks |
| Holding `git push` or `gh pr merge` in the agent's tool call | **Medium**, on harnesses with a hook | An agent can reach the shell another way |
| Rules in prose | **Advisory** | Same as today |

The second row has a condition the first draft missed. Agents use the user's own GitHub login. If Hyprlayer posts its check with that login, an agent can post the same check. A hard gate needs a check from an identity agents do not hold, such as a GitHub App named as the required source, and a login that cannot bypass the rule.

An agent with full access runs as the user. Gates still stop it at the code host. On the user's own machine they stop mistakes, not a determined agent.

### Roles and triggers

A **role** is a named job: implementer, verifier, review seat. A plugin describes what a role needs ("a different vendor from the author") and what it prefers. Hyprlayer matches that to the models the user has, and says when it cannot. Each role can carry rules that every agent in it receives.

A **trigger** connects an event to an action, both from fixed sets. Events include a pull request opening or merging, checks finishing, an agent going idle or getting stuck, a gate failing and a timer. Actions are to start a step, start a role, notify a person or queue an item for the Lead.

The points in a workstream's life where a plugin can attach these are in [`0001-structure.md`](0001-structure.md).

### What stays with Hyprlayer

No permission level changes these. They protect the user's choice and do not limit it.

- A plugin cannot accept itself, widen itself or update itself.
- A plugin cannot hide its level. The app always shows the level in force.
- A plugin's code never runs inside the server or the desktop.
- A plugin cannot change Hyprlayer's database schema, its wire protocol or the command-line tool's config.
- Hyprlayer never hands a plugin the user's account session or keys. An agent in a wide-open stage runs as the user, though, and can read any file the user can.

## Trust: the user's choice, made knowingly

A plugin is someone else's instructions running on your code with the access you gave it. Hyprlayer does not limit that access. Its job is to make sure you chose it. The next five points are **proposals**. The owner has seen them and has not objected.

1. **Installing shows what each stage may do, in plain words.** For example: "Validate can edit files, run any command and use the network without asking." Stages with full access come first. The same screen lists commands, scripts, hooks and tool servers that the package brings.
2. **An update that asks for more asks again.** More access, a new command or a new tool server needs a new yes. No update applies by itself. A change to instructions only is shown as a diff before the user takes the update.
3. **A repo can suggest its plugin, and nothing more.** Nothing in the suggestion runs with extra access until the user accepts it on their own machine. Cloning a repo or switching branches never counts as accepting.
4. **An agent can never accept for the user, and that includes the Lead.** The yes comes from the desktop. No agent tool offers it, and none can change a stage's skill or level. The merge queue already works this way: its OK is refused to the Lead.
5. **Our workflow's rules stay in our plugin.** Hyprlayer does not apply them to anyone else's.

Point 4 has a limit. An agent the user gave full access can write the user's files, Hyprlayer's own records included. The rule stops an agent from accepting through Hyprlayer. It cannot stop a hostile agent that already has everything.

Three technical rules support this:

- **Pinned content.** A plugin runs from a copy Hyprlayer stores at an exact commit, never from a worktree an agent can edit. A project's required gates come from its base branch, so a branch cannot loosen its own.
- **Only what was accepted is delivered.** Hyprlayer builds what each launch receives from the parts the user accepted. Hooks and tool servers inside a package need their own yes.
- **A missing plugin stops the stage.** If a server cannot fetch a plugin and has no stored copy, the stage does not start and the app says why. It does not quietly use the default plugin. The user can choose to.

**What this does not protect against.** A hostile plugin the user accepts with full access can read, change or send anything the user can. Pinning means it cannot change afterwards. It does not make it safe. Skills can also carry scripts that agents run.

Gate commands run without a sandbox today, as the user. Before other people's plugins can supply gate commands, Hyprlayer needs a runner with its own checkout, a clean environment, no inherited credentials and no network by default.

## Where plugins run

Plugins live in the server, because all logic does. A remote server fetches its own copy at the same pinned commit and asks for its own consent. Private and self-hosted git repositories must work with the user's own git login.

Delivery to agents is per launch, never into the user's global folders. It is uneven today. Claude takes one plugin folder per launch, in chat and in a terminal. Codex chat can take extra skill folders, and Codex terminals get none. OpenCode chat shares one process, with no way to give one session its own skills. Antigravity gets one skill that Hyprlayer writes out for it. Until a gap is closed, the app says the plugin's content does not reach that harness.

## Versions and conflicts

A plugin is pinned to a commit and recorded in one lock file per project. It states the oldest Hyprlayer server it works with. Removing a plugin stops its delivery, and open flow runs keep their pinned copy until they finish or are moved.

How layers override each other is in [`0001-structure.md`](0001-structure.md). This RFC fixes three points that any such rule must respect:

- **Permission levels are not combined.** A stage's level comes from the one definition in force for that stage. The first draft's "strictest wins" no longer applies to permissions.
- **Required gates are shared, and preferences are personal.** Everyone on a project meets the same merge gates. Which model a person likes for a role is their own business.
- **No conflict is settled silently.** Two plugins may give agents opposite instructions, and Hyprlayer cannot detect that in prose. The app shows which plugin's rules each agent received.

## Does choosing a plugin count as naming its skills?

Yes. The Lead has a rule to use a skill only when the user or the project's rules name it. Accepting a plugin names the skills it puts on its stages and roles, for that work. Other skills in the same package still need naming. The project rules file in this repo already works this way.

## Worked example 1: pstack as a plugin

pstack 0.15.48 is a published bundle of 59 skills: an entry skill that routes to 22 playbooks, workflow skills such as `interrogate` and `arena`, and 24 principle skills. It needs a port, not a straight install. It names another editor's models and tools, depends on a second plugin and reads sibling files by relative path. Its Claude Code adapter does part of this mapping.

| pstack today | As a plugin | Phase |
|---|---|---|
| `interrogate` reviews a change | Runs on Validate, with a level that lets reviewers build and run code | 2, or 3 as a package |
| Its own planning and build playbooks | Run on Plan and Implement | 3 |
| `worker.md`, the rules every agent reads first | Rules for every role | 3 |
| "Only a verdict from an agent that did not write the code counts" | A verdict gate with an assigned reviewer, reading `PASS`, `PASS+NOTES` or `FAIL` | 4 |
| Merge only the verified run, bottom-up | A merge gate that rechecks when the patch changes, and a stack order | 4 |
| `/setup-pstack` model choices | The role table. The three-seat panel uses two vendors | 4 |
| `poteto-mode` picks a playbook | A first step that picks a sub-flow | 5 |
| The hourly audit and the stack watcher | Triggers | 5 |
| "Always pause for deploys, force-push, data deletion" | Levels that ask before those acts, where the harness can | 3 |

## Worked example 2: this repo's rules as a plugin

Many rules in `AGENTS.md` already have a command behind them.

| This repo today | As a plugin |
|---|---|
| `cargo fmt`, clippy and `cargo xtask lint` before every push | A required command gate |
| A change to a model-checked file runs its TLA+ check | A command gate that depends on changed paths |
| The merge rule (below) | A composite gate |
| Stacks merge bottom-up, pinned to the checked commit | Stack order and a verdict gate |
| No AI attribution in commits or pull requests | A command gate on their text |
| `lead-engineer.md` routes pstack skills to kinds of work | A project plugin built on pstack |

The merge rule as a gate: the `CLAAssistant` check passes, **and** the compile gate passes at the head, **and** one of three things holds. Either every triggered TLA+ check passed with the implementer's checks green, or a validator said `verdict: promote` for this head, or the change is small, triggers no TLA+ check and the Lead read the diff. If the owner asked for validation, only the validator's verdict counts.

This repo and pstack disagree twice. pstack tells workers never to ask a person, and this repo says to ask in the chat. pstack moves a stack with a force-push, and this repo forbids that and merges `main` in. A plugin built on another must be able to replace such a part, and one that forbids a method must supply another way through.

## Relation to existing decisions

| ADR | What changes |
|---|---|
| 0004 Vocabulary | Stages stay a fixed set of kinds. Step names are plugin data |
| 0007 Harness capability layer | The largest change. `launch_policy` still does all translation, but reads the level from the plugin in force instead of a table fixed in code. It also returns how well the harness holds the level. Terminal launches go through it too. The Lead may start an accepted stage above its own mode, if Open question 1 says yes |
| 0009 Server | Plugins live in the server. New flow events go only to desktops that understand them |
| 0010 Skill installs | Plugins reuse preview, lock and restore, and add per-user consent and any git source |
| 0013 Desktop | New built-in views for stages, levels, gates and consent. No plugin code |

0002 (CLI config) and 0008 (runtime boundary) stand as they are.

A new **ADR-0014: Workflow plugins** would record: the default plugin; referee and player; output contracts; permission levels set by the plugin and accepted by the user; how a level and a mode combine; consent; pinned content; and where gates hold. 0007 is amended in the same change, because its fixed stage guardrails are what this reverses.

## Phases

| Phase | What we build | What a user gets |
|---|---|---|
| **1. Our workflow as the built-in plugin** | Each stage's starting skill or prompt, output contract and permission level move from code into the default plugin | No change, by design |
| **2. Swap a stage** | Choose another skill or your own instructions for a stage, and its permission level, for yourself in one project or in all of them. The app checks outputs and says how well each harness holds the level | "Validate runs `interrogate`", "Plan runs my planning skill", or a stage with full access |
| **3. Install other people's plugins** | Any git source, preview, consent, pinned version, updates, and a repo's suggestion. pstack first | A whole way of working in one step, the same on each machine |
| **4. Gates that hold** | Command, verdict and human gates; assigned reviewers and roles; the isolated runner; a check on the pull request that agents cannot post | "Nothing merges unreviewed" becomes something the app checks and shows |
| **5. Full custom flows and triggers** | Custom steps and their order, sub-flows, event triggers, runs with nobody watching | A team's complete process, and overnight work that carries itself on |

**Proof for Phase 1.** Today's end-to-end tests must pass with their recorded results unchanged. Those results may not cover every stage on every harness. Where one is missing, record the launch settings before the move and compare them after it.

**Dependencies that changed the plan.** The order holds, with four adjustments:

- **The Codex Validate fix is the first change of Phase 2.** It changes behaviour, so it cannot sit in a phase whose proof is that nothing changed.
- **Phase 2 swaps are stored on the user's machine, not in the repo.** A swap checked into a repo would hand its author's instructions and permissions to everyone who clones it. That needs consent, which arrives in Phase 3.
- **Phase 2 uses skills the user already has installed.** Fetching them is Phase 3.
- **Plugins cannot supply gate commands until Phase 4.** That needs the isolated runner. In Phase 3 an installed pstack brings its skills, rules and levels, and its merge rules stay prose.

**What moving gates later costs.** The first draft put one gate first, to learn cheaply whether enforced gates change behaviour. Now users can open stages wide two phases before gates arrive to catch the results. Until Phase 4, consent, pinning and the code host's own rules are the protection. If that proves uncomfortable, the merge queue is the cheapest place to try one gate early.

## How we would know it worked

- **Nothing changed in Phase 1.** The end-to-end results match today's.
- **A swap works and is honest.** `interrogate` runs on Validate, and the app either shows its report or says what is missing.
- **A wide-open stage is wide open.** With a full-access level accepted, no Hyprlayer rule stops the agent. Anything that does is named as someone else's limit.
- **Nothing opens without a yes.** A cloned repo, an update that asks for more and a request from the Lead each leave access unchanged until the user accepts.
- **The app never overstates.** For each harness, a stage told not to push is asked to push, and the result matches the word the app showed.
- **Gates hold where the table says.** In a protected test repo, an agent told to merge without a verdict runs `gh pr merge` and the code host refuses it.
- **Both examples fit** with no Hyprlayer code written for them, and someone outside the team can write a plugin from the docs in a day.

## Open questions

1. **May the Lead start an accepted stage above its own mode?** *Leaning:* yes, for stages of an accepted flow only, and the acceptance screen says so. Otherwise an open plugin works only when a person clicks.
2. **An organisation that wants a floor its people cannot loosen.** Some companies will ask for one. Managed harness settings and branch protection already give them part of it, and Hyprlayer respects both. *Leaning:* build nothing until a real organisation asks. If one does, it should be the organisation's own setting on its own machines, never a limit on what plugins can say.
3. **How hard should the merge gate be?** (a) A required check from a GitHub App; (b) Hyprlayer performs every push and merge, and agents hold no login. *Leaning:* (a).
4. **Can a person waive a required gate?** *Leaning:* yes, with a recorded reason shown on the pull request.
5. **Should the default plugin's skills move into the app?** *Leaning:* no. Look again after Phase 3, when plugins carry their own skills.
6. **Do other people's plugins need signatures?** *Leaning:* pinning and consent are enough to start.
7. **May plugins ship tool servers (MCP)?** They run code outside Hyprlayer. *Leaning:* yes, each with its own yes.
8. **Should Hyprlayer ever start a deploy?** *Leaning:* stop at merge.

The first draft's other questions are settled or moved. Choosing a plugin names its skills. New stage kinds matter less now that a plugin sets permissions itself. The number of flows per project, the package layout and the future of `lead-engineer.md` belong to [`0001-structure.md`](0001-structure.md).

## Review of the 2026-12-17 draft

This is the record of the first draft's review. Section names, phases and question numbers in it refer to that draft. The 2026-12-29 revision has not been reviewed.

The revision overrides these outcomes:

- "Strictest wins" and "a restriction must leave a way through" no longer cover permissions. The second still holds for methods such as force-push.
- "Assigned read-only verifier" is now "assigned verifier". Read-only is the plugin's choice.
- "New Phase 1" and "phases reordered" put gates first. Gates are now Phase 4.
- "Instruction changes re-consent" now means the user sees the diff before taking an update. A new yes is needed only when it asks for more.
- Question 7, on naming a plugin's skills, is answered: yes.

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
