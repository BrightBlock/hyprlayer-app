# RFC 0001: Workflow plugins

- **Status:** Draft
- **Date:** 2026-12-17, revised 2026-12-29
- **Structure:** [`0001-structure.md`](0001-structure.md) covers the folder, the flow file, how layers override each other, and what the app shows
- **Styled page:** https://claude.ai/artifact/K5B2cz2hQxxpUbCdyK4Cd6 (private until its owner shares it; it shows the 2026-12-17 draft, and this file is the version of record)

This draft sets out what workflow plugins are, who decides what, and the order to build them in. It holds no implementation plan.

## Changed on 2026-12-29

The project's owner reviewed the direction. Four things changed:

- **Plugins come first.** We build the plugin system instead of adding settings to today's fixed stages.
- **Today's workflow becomes the first plugin.** It is built in and always loaded. The first draft treated it as what happens when no plugin exists.
- **Any stage can run any skill or custom instructions.** The first draft kept each stage's permissions fixed.
- **Permissions belong to the plugin.** The first draft said "plugins only tighten": no plugin could give an agent more access than Hyprlayer's stages or the user's mode allowed. That rule is gone. The owner's reason is that the user decides which risks to accept, and a limit Hyprlayer imposes is one it must later patch for every user it gets in the way of.

The phases were reordered to match. The [review of the first draft](0001-review.md) is kept as written, with a note on the outcomes this reverses.

## In one paragraph

Every engineering team has its own way of taking a change from idea to production: which stages run, what proves one is done, who or which model does each part, and what must be true before a merge. Today a team that wants agents to follow its way writes it down as prose and hopes each agent obeys. A Hyprlayer **workflow plugin** packages that way of working. It says what each stage runs, what the stage must produce, and what its agent may do. Hyprlayer is the **referee**: it holds each piece of work's place in the flow, checks the gates and records the evidence. An agent or a person is the **player** that does the work. The workflow Hyprlayer ships today becomes the first plugin, and users can change it or replace it.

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
7. Different projects can use different plugins. A work repo, an open-source project and a scratch project need different care, and one person works on all three. Wide-open permissions that are fine in one would be reckless in another. The rules are in [the structure, section 4](0001-structure.md#a-different-plugin-for-each-project).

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

A **plugin** is a versioned folder of skills, plus one file that describes the flow. Hyprlayer reads that file and never executes it. The folder and the file are in [the structure, sections 1 to 3](0001-structure.md#1-the-folder).

A plugin does not build on another plugin. A repo's file or a user's own file goes on top of the plugin in use and holds only what differs. A team that wants one package for many repos writes its own plugin, which can name another plugin's skills.

### The default plugin

Hyprlayer's spec-driven workflow is the first plugin: research, plan, implement, validate, commit and ship. The Revise and General stages come with it. It is part of Hyprlayer, always loaded, and needs no install or consent. It has no private powers. Whatever it can say about a stage, another plugin can say too.

Rules that describe how *we* work belong to this plugin. For example, "a validator that edits code loses its approval" is a rule of our workflow. Hyprlayer supplies the facts (this session changed these files), and the plugin decides what they mean.

**Who owns its skills.** The plugin's definition ships inside the server. The skills stay with the `hyprlayer` command-line tool, because people use them without the app. The definition states the oldest skill release it works with, so a mismatch is reported instead of breaking a stage. A Commit or Ship prompt the user has edited is kept as that user's own change.

### Referee and player

The server holds the flow's state and evaluates gates. It does not do the work. The Lead, a person or a goal does the work and asks the server what may start next. A flow that runs with nobody watching comes last.

### Stages

A flow is a list of **stages**. Stage names are free, so a plugin can have "Design" or "Security review". For each stage a plugin sets what it runs, what its agent may do, who runs it and what it must leave behind.

Work *inside* one session stays prose. pstack's build playbook has one agent design, build and check its work in a single context, on purpose. The server does not gate that.

A **flow run** is one workstream's trip through a flow. It keeps the plugin version it started with until someone moves it, on the record.

### Results

Today the app reads what our own skills write. **Approve & build** needs a plan document, goals need a validation report, and the diff view shows review notes. Another skill on the same stage may write none of these.

So each stage names the **result** it must leave, from a fixed list of six: `research`, `plan`, `changes`, `verdict`, `commits` or `pr`. Hyprlayer tells the agent what is expected and checks for it when the turn ends. App features follow the result, not the stage's name. The result also gives a stage its kind: a stage that makes a `verdict` is a Validate, whatever it is called. A stage named after one of today's eight keeps that kind. The list is in [the structure, section 2](0001-structure.md#2-a-stage).

**A missing result never counts as success.** The work is kept, the app says what is missing, and the user can ask for it, decide for themselves or skip the stage. The screens are in [the structure, section 6](0001-structure.md#6-after-you-press-validate).

**A yes from a verdict stage needs two things:** the line `verdict: promote`, and no open findings. This changes goals. Today a goal looks for a report heading and judges the findings and the plan's open boxes, and it ignores the `verdict:` line. It will need the line as well. A report without the line is an error, not a pass.

**Hyprlayer marks the plan implemented** once every verdict stage in the flow has said yes. Today our `validate_plan` skill does that, so any other skill on Validate would leave the plan open. A flow with no verdict stage keeps today's other rule: a finished plan is marked when its pull request merges.

### Permission levels

A **permission level** says what a stage's agent may do, in words that belong to no harness: edit, run commands, use the network, commit, push, and so on. Each is yes, ask or no. Any combination is allowed, including "everything, never ask". The keys are in [the structure, section 2](0001-structure.md#2-a-stage).

The plugin states the level once. `launch_policy`, the one function that turns a stage into harness settings today, translates it for each harness.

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
- **A mode picked for this session.** It decides between "yes" and "ask", for that session only. A read-only mode also stops writes.
- **A changed stage.** A "no", such as "this stage never pushes", stays until the user changes the stage. Hyprlayer allows any change.
- **What the user sees.** The header shows what is in force and who set it: "Full access, set by pstack", or "Full access, your choice. This stage doesn't push."

This is close to today's rule, where a user's pick replaces the stage's default mode. The exceptions are Validate and Commit on Codex and Antigravity, which override parts of the pick. Phase 1 keeps those exceptions. Phase 2 replaces them with the rule above, so full access on Codex will mean full access in Commit too.

**When an agent starts the stage.** Today an agent cannot start another agent in a higher mode than its own. We recommend one exception. When the Lead starts a stage of an accepted flow, it runs at the accepted level, because the user agreed to that level for that stage. Every other agent keeps today's limit. The acceptance screen must say so. This is Open question 1.

### Limits Hyprlayer cannot lift

Some limits sit outside Hyprlayer: branch protection on GitHub, a company's managed settings for a harness, and what the harness itself allows. When one of these blocks a stage, the app names it as the reason. For example: "GitHub requires a review on `main`". It never presents such a limit as its own.

### Gates

A **gate** is a condition the server checks and records against an exact version of the code:

- **Command.** A command exits zero, optionally only when certain paths changed.
- **Artifact.** A file or document exists and has a checkable shape.
- **Verdict.** An assigned reviewer's verdict stage said yes. The plugin says whether a later change cancels it.
- **Judged.** A model reads something and decides. This is weaker evidence, labelled as such, and advisory by default.
- **Human.** A person approved it in the desktop.
- **Composite.** All of, or any of, other gates.

A result is **passed**, **failed**, **skipped**, **error** or **waived**. An error blocks as a failure does.

Independence needs more than knowing which agent started which. For an independent verdict, the server assigns the reviewer before it starts and accepts an answer only from that session. Any session that could write while the code changed counts as an author. Whether the reviewer must also be read-only is the plugin's choice.

### Where a gate can hold

Agents push and merge with `git` and `gh`, so a "no" from the server does not stop a shell command. A gate is as strong as the place that checks it:

| Point | Strength | Why |
|---|---|---|
| Starting a stage or an agent, finishing a goal, the merge queue, the desktop's merge button | **Hard** for work that goes through them | The server performs these actions |
| A required status check on the pull request, with branch protection on | **Hard**, if agents cannot post that check or bypass the protection | The code host refuses the merge, whoever asks |
| Holding `git push` or `gh pr merge` in the agent's tool call | **Medium**, on harnesses with a hook | An agent can reach the shell another way |
| Rules in prose | **Advisory** | Same as today |

The second row has a condition. Agents use the user's own GitHub login. If Hyprlayer posts its check with that login, an agent can post the same check. A hard gate needs a check from an identity agents do not hold, such as a GitHub App named as the required source, and a login that cannot bypass the rule.

An agent with full access runs as the user. Gates still stop it at the code host. On the user's own machine they stop mistakes, not a determined agent.

### Roles and triggers

A **role** is a named job: implementer, verifier, review seat. A plugin describes what a role needs ("a different vendor from the author") and what it prefers. Hyprlayer matches that to the models the user has, and says when it cannot. Each role can carry rules that every agent in it receives.

A **trigger** connects an event to an action, both from fixed sets. Events include a pull request opening or merging, checks finishing, an agent going idle or getting stuck, a gate failing and a timer. Actions are to start a stage, notify a person or queue an item for the Lead.

Where gates, roles and triggers attach is in [the structure, section 9](0001-structure.md#9-what-doesnt-fit). They have no file format yet.

### What stays with Hyprlayer

No permission level changes these. They protect the user's choice and do not limit it.

- A plugin cannot accept itself, widen itself or update itself.
- A plugin cannot hide its level. The app always shows the level in force.
- A plugin's code never runs inside the server or the desktop.
- A plugin cannot change Hyprlayer's database schema, its wire protocol or the command-line tool's config.
- Hyprlayer never hands a plugin the user's account session or keys. An agent in a wide-open stage runs as the user, though, and can read any file the user can.

## Trust: the user's choice, made knowingly

A plugin is someone else's instructions running on your code with the access you gave it. Hyprlayer does not limit that access. Its job is to make sure you chose it. The next five points are **proposals**, and Open question 4 asks for the owner's yes.

1. **Installing shows what each stage may do, in plain words.** For example: "Validate can edit files, run any command and use the network without asking." Stages with full access come first. The same screen lists commands, scripts, hooks and tool servers that the package brings.
2. **An update that asks for more asks again.** More access, a new command or a new tool server needs a new yes. No update applies by itself. A change to instructions only is shown as a diff before the user takes the update.
3. **A repo can suggest its plugin, and nothing more.** Nothing in the suggestion runs with extra access until the user accepts it on their own machine. Cloning a repo or switching branches never counts as accepting.
4. **An agent can never accept for the user, and that includes the Lead.** The yes comes from the desktop. No agent tool offers it, and none can change a stage's skill or level. The merge queue already works this way: its OK is refused to the Lead.
5. **Our workflow's rules stay in our plugin.** Hyprlayer does not apply them to anyone else's.

Point 4 has a limit. An agent the user gave full access can write the user's files, Hyprlayer's own records included. The rule stops an agent from accepting through Hyprlayer. It cannot stop a hostile agent that already has everything.

Three technical rules support this:

- **Pinned content.** A plugin runs from a copy Hyprlayer stores at an exact commit, never from a worktree an agent can edit. A project's required gates come from its base branch, so a branch cannot loosen its own.
- **Only what was accepted is delivered.** Hooks and tool servers inside a package need their own yes.
- **A missing plugin stops the stage.** If a server cannot fetch a plugin and has no stored copy, the stage does not start and the app says why. It does not quietly use the default plugin. The user can choose to.

**What this does not protect against.** A hostile plugin the user accepts with full access can read, change or send anything the user can. Pinning stops it from changing later. It does not make it safe.

Gate commands run without a sandbox today, as the user. Before other people's plugins can supply gate commands, Hyprlayer needs a runner with its own checkout, a clean environment, no inherited credentials and no network by default.

## Where plugins run

Plugins live in the server, because all logic does. A remote server fetches its own copy at the same pinned commit and asks for its own yes. Private and self-hosted git repositories must work with the user's own git login.

Skills go to an agent for one launch, never into the user's global folders. Not every harness can receive them today, and the app says so before a stage starts. [The structure, section 5](0001-structure.md#5-names-missing-skills-and-agents) has the table.

## Versions and conflicts

Layers, updates and work in flight are in [the structure, section 4](0001-structure.md#4-layers). Three points hold whatever the format:

- **Permission levels are not combined.** The strongest layer that sets a stage's level sets all of it. The first draft's "strictest wins" is gone for permissions.
- **Required gates are shared.** Everyone on a project meets the same merge gates, and a personal file cannot replace them.
- **Opposite instructions cannot be detected.** Hyprlayer cannot compare prose. The app shows which rules each agent received.

## Does choosing a plugin count as naming its skills?

Yes. The Lead has a rule to use a skill only when the user or the project's rules name it. Accepting a plugin names the skills it puts on its stages and roles, for that work. Other skills in the same package still need naming. The project rules file in this repo already works this way.

## Worked example 1: pstack as a plugin

pstack 0.15.46 is a published bundle of 58 skills. An entry skill routes to 22 playbooks, and 24 of the skills are principles. It ships no flow file, so someone has to write one. [The structure, example 3](0001-structure.md#example-3-pstack-as-a-plugin) does that. This is what arrives when:

| pstack today | As a plugin | Phase |
|---|---|---|
| `interrogate` reviews a change | Runs on Validate, with a level that lets reviewers build and run code | 2 |
| Its own design and build playbooks | Its own flow: Design, Build, Challenge, Ship | 3 |
| "Only a verdict from an agent that did not write the code counts" | A verdict gate with an assigned reviewer | 4 |
| `worker.md`, and `/setup-pstack` model choices | Role rules and the role table | 4 |
| The entry skill picks a playbook | A first stage that picks a sub-flow | 5 |
| The hourly audit and the stack watcher | Triggers | 5 |

## Worked example 2: this repo's rules

This repo uses pstack's skills with rules of its own. Those rules go in the repo's own file, on top of the plugin in use. Many already have a command behind them:

| This repo today | As gates, in Phase 4 |
|---|---|
| `cargo fmt`, clippy and `cargo xtask lint` before every push | A required command gate |
| A change to a model-checked file runs its TLA+ check | A command gate that depends on changed paths |
| No AI attribution in commits or pull requests | A command gate on their text |
| The merge rule (below) | A composite gate |

The merge rule as a gate: the `CLAAssistant` check passes, **and** the compile gate passes at the head, **and** one of three things holds. Either every triggered TLA+ check passed with the implementer's checks green, or a validator said `verdict: promote` for this head, or the change is small, triggers no TLA+ check and the Lead read the diff. If the owner asked for validation, only the validator's verdict counts.

This repo and pstack disagree on one method. pstack moves a stack with a force-push, and this repo forbids that and merges `main` in. A file that forbids a method must supply another way through.

## Relation to existing decisions

| ADR | What changes |
|---|---|
| 0004 Vocabulary | The eight kinds stay fixed. A session stores its stage's name beside its kind |
| 0007 Harness capability layer | The largest change. `launch_policy` still does all translation, but reads the level from the plugin in force instead of a table fixed in code. It also returns how well the harness holds the level. Terminal launches go through it too. The Lead may start an accepted stage above its own mode, if Open question 1 says yes |
| 0009 Server | Plugins live in the server. New flow events go only to desktops that understand them |
| 0010 Skill installs | Plugins reuse preview, lock and restore, and add per-user consent and any git source |
| 0013 Desktop | New built-in views for stages, levels, gates and consent. No plugin code |

0002 (CLI config) and 0008 (runtime boundary) stand as they are.

A new **ADR-0014: Workflow plugins** would record: the default plugin; referee and player; results; permission levels set by the plugin and accepted by the user; how a level and a mode combine; consent; pinned content; and where gates hold. 0007 is amended in the same change, because its fixed stage guardrails are what this reverses.

## Phases

| Phase | What we build | What a user gets |
|---|---|---|
| **1. Our workflow as the built-in plugin** | Each stage's skill or prompt, result and permission level move from code into the default plugin | No change, by design |
| **2. Swap a stage** | Another skill or your own instructions on a stage, and its permission level, for yourself in one project or in all. The app checks results and says how well each harness holds the level | "Validate runs `interrogate`", "Plan runs my planning skill", or a stage with full access |
| **3. Install other people's plugins** | Preview, consent and pinned versions from any git source. A plugin per project, and a repo's suggestion. Stage names, their order, and added stages. pstack first | A whole way of working in one go, chosen per project |
| **4. Gates that hold** | Command, verdict and human gates; assigned reviewers and roles; the isolated runner; a check on the pull request that agents cannot post | "Nothing merges unreviewed" becomes something the app checks and shows |
| **5. Sub-flows and triggers** | A flow per kind of task, event triggers, runs with nobody watching | Overnight work that carries itself on |

**Proof for Phase 1.** Today's end-to-end tests must pass with their recorded results unchanged. Those results may not cover every stage on every harness. Where one is missing, record the launch settings before the move and compare them after it.

**Dependencies that changed the plan:**

- **Three behaviour changes open Phase 2.** They are the Codex Validate fix, the stricter verdict for goals, and Hyprlayer marking the plan. Phase 1's proof is that nothing changed, so they cannot sit there.
- **Stage names and order come with Phase 3.** pstack's own flow needs them. This makes Phase 3 the largest, so custom stages should land first in it, before fetching and consent.
- **Phase 2 swaps are stored on the user's machine, not in the repo.** A swap checked into a repo would hand its author's instructions and permissions to everyone who clones it. That needs consent, which arrives in Phase 3.
- **Phase 2 uses skills the user already has installed.** Fetching them is Phase 3.
- **Plugins cannot supply gate commands until Phase 4.** That needs the isolated runner. Until then an installed plugin's merge rules stay prose.

**What moving gates later costs.** The first draft put one gate first, to learn cheaply whether enforced gates change behaviour. Now users can open stages wide two phases before gates arrive. Until then, consent, pinning and the code host's own rules are the protection. If that proves uncomfortable, the merge queue is the cheapest place to try one gate early.

## How we would know it worked

- **Nothing changed in Phase 1.** The end-to-end results match today's.
- **A swap works and is honest.** `interrogate` runs on Validate, and the app either shows its report or says what is missing.
- **A wide-open stage is wide open.** With a full-access level accepted, no Hyprlayer rule stops the agent. Anything that does is named as someone else's limit.
- **Nothing opens without a yes.** A cloned repo, an update that asks for more and a request from the Lead each leave access unchanged until the user accepts.
- **The app never overstates.** For each harness, a stage told not to push is asked to push, and the result matches the word the app showed.
- **Gates hold where the table says.** In a protected test repo, an agent told to merge without a verdict runs `gh pr merge` and the code host refuses it.
- **Both examples fit** with no Hyprlayer code written for them, and someone outside the team can write a plugin from the docs in a day.
- **Projects stay apart.** Two projects on one machine run different plugins, and accepting full access in one changes nothing in the other.

## Open questions

These are the owner's choices, for this file and [the structure](0001-structure.md) together.

1. **May the Lead start an accepted stage above its own mode?** *Recommended:* yes, for stages of an accepted flow only. Otherwise an open plugin works only when a person clicks.
2. **Whose settings win?** *Recommended:* yours in this project, then the repo's, then your general ones, then the plugin's. A mode picked for one session decides when to ask.
3. **One flow per project, or one per workstream?** *Recommended:* per project. Skipping a stage or opening a plain chat covers small jobs.
4. **What does accepting cover?** *Recommended:* the five proposals under Trust, and one project at a time unless you make the plugin your default.
5. **Is the order advice until gates arrive in Phase 4?** *Recommended:* yes. A person can start any stage. The Lead must give a reason to skip one.
6. **Does an organisation get a floor its people cannot loosen?** *Recommended:* not until a real organisation asks. Managed harness settings and branch protection already give part of it. If it comes, it is the organisation's setting on its own machines, never a limit on what plugins can say.

Smaller points have a default, and each is confirmed when its phase starts:

- The merge gate is a required check from a GitHub App. Hyprlayer does not take over every push.
- A person can waive a required gate, with a reason shown on the pull request.
- Pinning and consent are enough without signatures. A plugin's tool servers (MCP) each need their own yes.
- The default plugin's skills stay with the command-line tool. Look again after Phase 3.
- Hyprlayer stops at merge and starts no deploy.

## Earlier review

Three reviewers went through the 2026-12-17 draft. Their findings, and the outcomes this revision overrides, are in [`0001-review.md`](0001-review.md).
