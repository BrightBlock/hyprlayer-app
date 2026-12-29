# RFC 0001: Workflow plugins

- **Status:** Draft
- **Date:** 2026-12-17, revised 2026-12-29 after two outside reviews
- **Structure:** [`0001-structure.md`](0001-structure.md) covers the folder, the flow file, how changes layer, and what the app shows. [`0001-structure-examples.md`](0001-structure-examples.md) has five complete plugins

This draft sets out what workflow plugins are, who decides what, and the order to build them in. It holds no implementation plan.

## In one paragraph

Every engineering team has its own way of taking a change from idea to production. Today a team that wants agents to follow its way writes it down as prose and hopes each agent obeys. A Hyprlayer **workflow plugin** packages that way of working. It says what each stage runs, what its agent may do and what it must leave behind. Hyprlayer is the **referee**: it records every run, knows what is done and says what may happen next. An agent or a person is the **player** that does the work. The workflow Hyprlayer ships today becomes the first plugin, and users can change it or replace it.

## What changed on 2026-12-29

**The owner's direction.** Plugins come first, instead of more settings on today's stages. Today's workflow becomes the first plugin and is always there. Any stage can run any skill or custom instructions. Different projects can use different plugins. Plugins set their own permissions, as open as they like, and the user accepts the risk. That last point reverses the first draft's rule that "plugins only tighten". A limit Hyprlayer imposes is one it must later patch for every user it gets in the way of.

**What two outside reviews changed.** Both said `block`. Their main points are now in the design:

- Hyprlayer keeps a record of every stage run. Before, it guessed the place in the flow from what was on the branch, so going back to Implement could not work.
- An agent reports its result through a tool. Before, the app searched its prose, and a small model judged the findings.
- Changing one permission leaves the others alone, and a plugin can extend one other plugin.
- The app is honest about each permission on each agent. With commands allowed, "never push" is best effort.
- A plan stays open while checks for a person are left.
- The first phase gives users something, and Hyprlayer's own merge buttons can wait for a review from Phase 2.

**What we did not take, and why:**

| Suggestion | Why not |
|---|---|
| A permission left out should mean "no" | We keep "ask". A forgotten line then asks you instead of breaking the skill. A person who picks a mode without questions has chosen that |
| Your own edits should wait for a "Move" in running work | You made them for the next start, so they apply there. The run record says what ran |
| Borrow one stage from another plugin by reference | Later. Extending a plugin covers a company's case |
| Permission profiles instead of single permissions | We keep single permissions, one "everything", and honest labels |
| A flow per workstream, or per folder of a monorepo | Later. The record per workstream leaves room |
| Only a person, never the Lead, may count a yes with checks not run (Antigravity) | A Lead in full access already merges by itself, and its reason is recorded |
| Arrows between stages | We keep the list. Both reviewers called it easier to read |

The [review of the first draft](0001-review.md) is a separate, older record.

## Background for readers new to Hyprlayer

Hyprlayer is a desktop app for running coding agents on a project: Claude Code, Codex, OpenCode and Antigravity, in its own chat or in a terminal. This file calls those programs **engines**. The flow file's key for one is `agent`.

- **Server and desktop.** All logic runs in `hyprlayer-server`, which may be on another machine. The desktop shows it. One server serves one user.
- **Workstream.** One piece of work: a branch, usually in its own git worktree, with the agents working on it.
- **Stage.** The kind of work a session does: Research, Plan, Implement, Validate, Commit, Ship, Revise or General. Today each stage's prompt and permissions are fixed in code. Only the Commit and Ship prompts can be edited, in **Workshop → Prompts**.
- **Permission mode.** The user's choice of how often an agent stops to ask, from read-only planning to full access.
- **The Lead.** A long-running agent per project that starts other agents and lands their work.
- **Goal.** A loop that keeps an agent working until its checks pass or a budget runs out.
- **Merge queue.** Hyprlayer's queue tests finished pull requests together and merges them in order.
- **Skill.** A folder of instructions an agent reads. Today's stage skills ship with the separate `hyprlayer` command-line tool.

Agents commit, push and open pull requests with `git` and `gh` in their own shell. Hyprlayer is not in the path of those commands.

## The problem

Take one rule: *code merges only after an agent that did not write it has checked it.* In pstack, a published bundle of skills, it is a paragraph. In this repo it is a section of `AGENTS.md`. In Hyprlayer it is a sentence in the Lead's rules.

1. **Nothing enforces it.** A long session or a different model drops it.
2. **It reaches only some agents.** Hyprlayer gives configurable rules to the Lead and nobody else.
3. **Nobody can see it.** The desktop cannot show "waiting for an independent review".
4. **The stages are ours, not the user's.** A user cannot put another review skill on Validate, or loosen a stage they find too tight, until we change the code.

## Goals

1. A team can express its flow as one versioned package, with no change to Hyprlayer's code. Our own workflow is written the same way.
2. The user sees what each stage may do, and nothing gets more access than the user accepted.
3. The app never claims more than it can hold. Where an engine or a check is weaker, it says so.
4. Different projects can use different plugins, because a work repo and a scratch project need different care. Wide-open permissions that are fine in one would be reckless in the other. The rules are in [the structure](0001-structure.md#5-a-plugin-for-each-project).
5. A user who changes nothing sees no difference beyond the fixes listed under Phases.

**Not goals:** running a plugin's code inside Hyprlayer, adding panels or commands to the app, deciding how much access is too much, deploying, a marketplace, and a gate on every step.

**Why not just add settings?** A skill picker and a permission picker on today's stages would be quicker. Each would be a second way to say what a plugin says, and we would replace it later.

## How it works

### Plugins

A plugin is a versioned folder of skills plus one file that describes the flow. Hyprlayer reads the file and never executes it. A plugin starts from nothing unless it extends one other plugin. A company can extend pstack, add its own review and keep getting pstack's updates. A repo and a user can change single things on top. Extra instructions (`also`) never drop anyone's permissions. Only a new `skill` or `prompt` does. The formats and the rules for layers are in [the structure](0001-structure.md).

**Our own plugin** is built in, always installed, the default and the fallback. The skills it names stay with the `hyprlayer` command-line tool, because people use them without the app. The plugin states the oldest skill release it works with. A Commit or Ship prompt the user has edited carries over as that stage's `prompt`, in every project. It replaces the skill, as it does today. A few behaviours stay in Hyprlayer's code for our own skills only, and the last list under Phases names them.

**Naming skills.** The Lead uses a skill only when the user or the project's rules name it. Accepting a plugin counts as naming the skills on its stages. Other skills in the same package still need naming.

### The run record

Hyprlayer keeps a record for every run of a stage in a workstream. It holds:

- the flow and the stage's settings as they were when the run started
- the session, and who started it
- the code it started on and the code it ended on
- the result, and how we know: the agent reported it, Hyprlayer saw it, or someone decided, with their reason
- what cancelled the result, if anything did

"The code" means the branch's own changes against its base, committed or not. Any change to them cancels a yes. Two things do not:

- **Committing** what was reviewed.
- **Bringing in the base branch**, by merge or rebase, when git does it without a conflict. Hyprlayer repeats it from the reviewed code and checks that the result is the same. A conflict resolved by hand cancels the yes.

Plans and reports that a stage writes are not "the code". A yes does not cover how the branch works with newer code in the base. The merge queue tests that combination. The plain **Merge** button does not.

The place in the flow comes from these records. They are stored by the server and survive a restart.

| What happens | What the record says |
|---|---|
| A review says no | The findings go to the stage it names, usually Implement, which now **needs work**. A new run that changes the code clears that. So does a new review of the same code that says yes, for example once a missing check has been run |
| The code changes after a yes | The yes is cancelled and stays in history. The review lights up again |
| You change what a review runs, or a **Move** does | Its earlier yes stops counting |
| A review finishes on older code | It goes to history and never counts |
| A review says yes, but could not run some checks | **Yes, 2 checks not run**. It does not pass by itself. A person decides, or the Lead when it runs in full access, and the reason is recorded |
| Two reviews in one flow | Both need a yes on the current code. A review in `anytime`, or turned `off`, holds neither a merge nor a plan |
| A second no while work is already sent back | It joins the open one. Implement gets both lists |
| A stage is skipped, or a no is accepted | **Skipped** and **accepted anyway** are their own records. Neither reads as passed. The Lead may skip, with a reason, but only a person can accept a no |
| The branch had commits or a pull request before the stage ran | **Already there**, not passed. A person can count it |

**Send to Implement** goes on in the last Implement chat, as it does today, because that agent knows the work. A new chat starts instead if that one is archived, its engine is unavailable, or its skill, instructions or permissions are no longer the stage's. The user can always choose a new one.

### How a stage reports its result

Each stage names the result it must leave, from the `makes` list in [the structure](0001-structure.md#1-what-a-stage-leaves-behind). Hyprlayer checks what it can see for itself, such as commits, a document or a pull request.

A review's answer is an opinion, so the agent has to give it. It calls a Hyprlayer tool, `report_result`, with a yes or no, its findings, the checks it could not run and the checks left for a person. No small model decides a pass. An open finding makes a yes a no.

The tool writes only to the caller's own run. It must therefore work where other changing tools are refused today: when agent tools are set to read-only, for a goal's report-only review, and for Codex outside full access.

| | Has Hyprlayer's agent tools today |
|---|---|
| Claude, Antigravity | Yes, in chat and terminal |
| Codex | Yes, in chat and terminal, from version 0.164. Hyprlayer itself supports 0.155.1 and up |
| OpenCode | In a terminal. Not in chat, where all sessions share one server process |
| Any engine, with agent tools set to off | No |

**Where the tool is missing**, the agent ends its last reply with a short fixed block instead. Hyprlayer reads only the end of the final reply of that run, and the block must carry a short code given to that run, so a quoted or older one can't match.

**When no result comes**, the stage shows "Validate hasn't reported yet", with buttons to ask for it, decide yourself, run it again or skip. It is not shown as a failure, because the agent may have ended its turn on a question. A goal asks once by itself, then records an error. When a yes has checks that were not run, a goal pauses until someone decides.

**What a yes proves.** It is one reviewer's word, tied to one session and one version of the code. It is not proof that the code is right.

### When a plan is finished

Hyprlayer marks a plan implemented when every review in the flow has said yes on the current code and no check for a person is left. If some are left, the app lists them and the person closes the plan. A merge follows the same rule. Today a merge marks a plan implemented even with manual checks open.

### Permissions

A stage's permissions are single answers of yes, ask or no: edit, run commands, use the network, commit, push, and open pull requests. "Everything" is shorthand for all six keys and merges key by key, so questions stop only while no key says `ask`. The keys and how they overlap are in [the structure](0001-structure.md#6-permissions-honestly).

`launch_policy`, the one function that turns a stage into engine settings today, translates them. The engines differ in what they can hold:

| Engine | Edit | Run commands | Commit, push, pull request | Network |
|---|---|---|---|---|
| **Claude**, chat and terminal | Its edit tools can be refused, but are not fenced to the worktree. A command can still write | Held: yes, ask or no | Refused by the command's text. A script gets around it | Its web tools only. A command can use the network |
| **Codex**, chat | Held by its sandbox: nothing, the worktree, or anywhere. Commands included | One setting for all commands | Cannot single one out. It asks before every command instead | On or off. It cannot ask |
| **Codex**, terminal | The user's own Codex settings, or full access | Same | Same | Same |
| **OpenCode**, chat | The user's own OpenCode settings | Same | Same | Same |
| **OpenCode**, terminal | Yes, ask or no, when another agent started it | Same | Not separate from other commands today | Not held |
| **Antigravity**, chat | A check before each tool call can refuse a file | The mode decides when to ask | Refused by the command's name. A script gets around it | Not held |
| **Antigravity**, terminal | The mode only | The mode only | Not held | Not held |

Three rules follow:

- **The app labels each permission, not the stage.** It shows **held**, **best effort** or **not held** for the engine that will run, before the stage starts.
- **With commands allowed, a "no" on commit, push or pull request is best effort on every engine.** The app says it in plain words: "This stage is told not to push. It can run commands, so a script could."
- **Nothing gets wider in silence.** If an engine cannot refuse, it asks. If it cannot ask either, the app says "not held".

**The user's mode and the stage's permissions.** The user's choice wins, stricter or more open. With no choice, the accepted permissions apply in full, even if they are more open than the mode the user picks elsewhere. A mode picked for one session decides between "yes" and "ask". A "no" stays until the user changes the stage, which Hyprlayer always allows. The header shows what is in force and who set it: "Full access, set by pstack".

**Limits Hyprlayer cannot lift.** Branch protection, a company's managed settings and an engine's own rules can block a stage. The app names them: "GitHub requires a review on `main`".

### What the Lead may start

Today an agent cannot start another in a higher mode than its own. We recommend one exception: the Lead may start an **accepted stage** at its accepted permissions, even above its own mode. The exception is narrow:

- It covers that stage, in that project, on the engine shown when the user accepted it.
- The Lead writes the task. It cannot change the skill, the instructions or the permissions.
- It cannot move the stage to an engine that holds the permissions less well. If the accepted engine now holds them less well, for example because its own settings changed, a person confirms first.
- The accept screen says "The Lead may start this without asking you".

A stage with full access will do what its task says, and the Lead writes the task. That is the risk being accepted.

### Skills on each engine

Skills go to an agent for one launch, never into the user's global folders. Two plugins may both have a skill called `review`, and they must not mix:

- **Claude** separates them by plugin name. Hyprlayer passes it one plugin folder today and needs to pass several.
- **Codex and Antigravity** don't. Codex gets one flat list of skill folders, the user's own included, and Antigravity gets one fixed skill. Hyprlayer will add only the plugins a stage uses and point to the skill's file by its path.

How a skill is written and started on each is in [the structure](0001-structure.md#7-skills).

## Trust: the user's choice, made knowingly

A plugin is someone else's instructions running on your code. Hyprlayer does not limit its access. Its job is to make sure you chose it. These are **proposals** for the owner to confirm (choice 4):

1. **Accepting shows the whole result.** The screen lists every stage with its permissions in plain words, full access first, what each layer changed, added instructions included, and any scripts, hooks and tool servers. Hooks and tool servers need their own yes.
2. **A yes is to one exact version.** No update applies by itself. Taking one shows what changed and is a new yes, also when only the instructions changed: under "everything", new instructions are new powers.
3. **A repo can suggest a plugin or changes, and nothing more.** Cloning or switching branches never counts as accepting. The repo's file is read from the base branch, never from a worktree an agent can edit.
4. **An agent can never accept for the user, the Lead included.** The yes comes from the desktop. No agent tool offers it or can change a stage. The merge queue already refuses its OK to the Lead.
5. **Our workflow's rules stay in our plugin.** Hyprlayer does not apply them to anyone else's.

**What this does not protect against.** A plugin with full access can read, change or send anything the user can. That includes Hyprlayer's own records and the settings of other projects on the same machine. Real separation is a separate server.

### Whose yes, and where it counts

A yes belongs to one user, on one server, for one repo in one project folder. The exception is a plugin you make your default: that yes covers all your projects on that server. Hyprlayer knows a repo by its main remote's address, or by its first commit if it has no remote.

| Case | Answer |
|---|---|
| Another repo appears at the same path | It starts on your default. The old repo's choices and yes don't carry over |
| The folder is moved or renamed | The app recognises the repo and offers to bring its settings along |
| A product spread over several repos | Each repo is its own project, with its own plugin and yes |
| A monorepo | One flow for the whole repo, for now |
| A fork | A different repo. It asks again |
| A second machine or server | Asks there too |
| A teammate says no | The project runs on their own choice of plugin. Checks on the code host still apply to their pull requests |

### The lock file

`.hyprlayer/workflow.lock` sits beside the repo's flow file and is committed. For each plugin the repo's file uses or takes a skill from, and any plugin those extend or require, it holds the name, the git address, the version, the exact commit and a hash of the content. It holds no yes and no secrets.

Plugins are fetched with the user's own git login. A teammate without access to a private plugin sees "This repo suggests `acme-flow`. You don't have access to it", with the address. The project runs on their own choice. A stage that needs a skill from it does not start, and says why. Nothing is replaced silently.

## Gates

Until Phase 4, a plugin's rules are **advisory**: they guide people and agents, and the app shows when they are not met.

**One early exception, from Phase 2.** We recommend that Hyprlayer's own **Merge** button and merge queue hold a pull request until the flow's reviews have said yes on its current code. A person can go ahead anyway with one click, which is recorded. The Lead cannot go past a no or a missing review. A review the Lead skipped still counts as missing. This limits only Hyprlayer's own doors:

- The Lead can also merge from its shell. A guard already reads the Lead's `gh` commands and can refuse `gh pr merge` while a review is missing. It stops mistakes: `gh api` can still merge.
- With the auto-merge setting on, GitHub does the merge later and may take newer commits. The hold has to turn auto-merge off for that pull request, or say it no longer covers it.
- A flow without a review has nothing to wait for.

**In Phase 4** a plugin can add gates of these kinds: a command exits zero, a file has a checkable shape, an assigned reviewer said yes, a person approved, or a mix. A model's own judgement is advisory by default. A gate that crashes blocks, as a failure does. For an assigned review, the server picks the reviewer before it starts, and any session that changed the code counts as an author.

How strong a gate is depends on where it is checked:

| Where | What it stops |
|---|---|
| Hyprlayer's own buttons, queue and stage starts | Anything that goes through them |
| A required check on the pull request, posted from the user's machine | Mistakes. An agent with full access there can post the same check or use the same key, a GitHub App's included |
| A required check that runs elsewhere, such as a build server that repeats the work itself | An agent on the user's machine too, if its login cannot bypass branch protection |
| Rules in prose | Nothing by force |

So whoever can **publish** a pass decides what it is worth. A check that only repeats what the user's machine told it is still the user's machine talking. Each pass and each waiver names one exact commit. After a clean merge of the base, Hyprlayer carries over only its own passes and the waivers. A check that runs elsewhere runs again on the new commit. Only a person can **waive** a gate, in the desktop, with a reason shown on the pull request. A waiver ends when the branch's own changes do. The code host's own rules can only be waived there.

Commands from a gate run as the user today. Before a plugin can bring its own, Hyprlayer needs a runner with a separate checkout, a clean environment, no logins and no network by default. The code under test runs in there too.

**Roles** (which model takes which job) come with gates. **Triggers** (start a stage when something happens) come in Phase 5.

## Phases

| Phase | What we build | What a user gets |
|---|---|---|
| **1. Swap a stage** | Our workflow moves into the plugin file. Run records, `report_result` and the labels per permission. Then the stage editor | Any skill, instructions and permissions on any stage, in one project or in all |
| **2. Whole flows** | Installing a plugin, accepting it, own stage names and order, extending a plugin, a plugin per project, and the hold on our own merge buttons | A complete way of working in one go. pstack first |
| **3. Shared in a repo** | The repo's file, the lock file, updates, remote servers | A team gets the same flow from its repo, each person after their own yes |
| **4. Gates** | Gates, waivers, roles, the separate runner, and a check that runs elsewhere | "Nothing merges unreviewed" is held, not only advised |
| **5. Sub-flows and triggers** | A flow per kind of task, events, runs with nobody watching | Overnight work that carries itself on |

**Phase 1 in two steps.** First our workflow moves into the file and nothing changes for the user. The proof is that each stage, on each engine, starts with the same settings, first message and follow-up turn as before. We record those before the move, because today's end-to-end results may not cover every pairing. Then come the editor and these fixes, which do change behaviour:

- Validate on Codex can build and run tests, asking as the user's mode says. Today it is read-only in every mode, full access included. A build writes files, so Codex gets a writable worktree there, and `edit = "docs"` shows as not held. How Claude asks about commands does not change.
- Our Validate refuses source edits, pushes and pull requests. Today Claude asks.
- The mode a user picks for Validate or Commit on Codex and Antigravity decides when the agent asks. Today those stages override it. A "no" still stays, with its label.
- Goals use the reported result instead of a small model's reading of the report.
- A plan waits for its manual checks.

**What the file cannot say about today's behaviour.** These stay in Hyprlayer's launch code, for our own skills:

- **Starting mode.** Plan and Implement accept edits without asking, and the rest ask. On Codex the same difference decides whether commands ask at all.
- **Plan** on Claude is refused Claude's own planning mode.
- **Ship** runs as its own Claude agent, may not start skills, and gets a second turn that writes the description. That turn belongs to our Ship stage, so an edited Ship prompt keeps it, unless the prompt already writes the description. Today only terminals make that exception, and a chat always runs the turn.
- **Codex** runs Research, Plan and Commit as two turns: ask first, then act. Commit's wording also differs by engine.
- **Research on Codex** asks only to leave the sandbox, not before every command.
- **Implement** gets instructions for review notes in our own format.
- **A goal's review is report-only.** It may not edit anything. We keep that for our own Validate. A swapped-in review such as `interrogate` needs to write, so it runs with the permissions its stage was given. If it changes the code, its yes is for older code and does not count.

## Worked examples

**pstack** 0.15.46 has 58 skills: an entry skill with 22 playbooks, 24 principles and the rest. It ships no flow file. [Example 3](0001-structure-examples.md#3-pstack) shows one. Its review skill works on our Validate in Phase 1, and its own flow in Phase 2. Assigned reviewers and its model choices need Phase 4, and its hourly audit needs Phase 5.

**This repo** uses pstack's skills with rules of its own. In Phase 3 its file uses `also` to add instructions such as "never force-push" without replacing pstack's. In Phase 4 its lint, its model checks and its merge rule become gates.

## Relation to existing decisions

| ADR | What changes |
|---|---|
| 0004 Vocabulary | The eight kinds stay fixed, and a session also stores its stage's name. One of our own stage names keeps its kind. Any other stage gets its kind from what it `makes`, and `document` gives Research |
| 0007 Harness capability layer | The largest change. `launch_policy` still does all translation, but reads the permissions from the flow in use, and returns how well the engine holds each. The Lead's exception is added |
| 0009 Server | Plugins and run records live in the server. New events go only to desktops that understand them |
| 0010 Skill installs | Plugins reuse preview, lock and restore, and add the yes and any git source |
| 0013 Desktop | New built-in views for stages, permissions and accepting |

A new **ADR-0014: Workflow plugins** would record the default plugin, run records, reported results, who sets permissions, what a yes covers, and where gates hold.

## How we would know it worked

- `interrogate` runs on Validate, reports a no, the findings go to Implement, and a second review says yes, across a server restart.
- A review that finishes on older code never lights up Commit. A clean merge of the base keeps a yes, and a hand-resolved conflict cancels it.
- On each engine, a stage told not to push is asked to push, and the result matches the label the app showed.
- With full access accepted, no Hyprlayer rule stops the agent. Whatever does is named.
- A cloned repo, an update and a request from the Lead each leave access unchanged until the user says yes.
- Two projects on one machine run different plugins.
- Someone outside the team writes a working plugin from the docs in a day.

## Choices for the owner

One list, for this file and [the structure](0001-structure.md) together.

1. **May the Lead start an accepted stage above its own mode?** *Recommended:* yes, within the limits above. Otherwise an open plugin works only when a person clicks.
2. **Whose settings win?** *Recommended:* yours in this project, then the repo's, then your general ones, then the plugin's.
3. **One flow per project, or one per workstream?** *Recommended:* per project. Skipping a stage or opening a plain chat covers small jobs.
4. **What does a yes cover?** *Recommended:* the five proposals under Trust. One exact version, one project at a time, unless you make the plugin your default.
5. **Should our own Merge button and merge queue wait for the flow's reviews from Phase 2?** Until Phase 4 the order of stages is only advice. *Recommended:* yes, with one click for a person to go ahead. It is cheap and closes most of the gap before real gates.
6. **Does an organisation get a floor its people cannot loosen?** *Recommended:* not until a real one asks. Managed settings and branch protection already give part of it.

Smaller points have a default, each confirmed when its phase starts: pinning and a yes are enough without signatures, our skills stay with the command-line tool, and Hyprlayer stops at merge.
