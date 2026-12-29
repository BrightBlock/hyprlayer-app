# RFC 0001: Structure of a workflow plugin

- **Status:** Draft, 2026-12-29. Nothing here is built.
- **Belongs to:** [`0001-workflow-plugins.md`](0001-workflow-plugins.md), which covers why, trust, gates and phases. This file covers the folder, the flow file, and how changes layer.

## The design in one minute

A plugin is a folder of skills plus one file, `workflow.toml`. The file lists the stages in order and says four things about each: **what it runs, what its agent may do, who runs it, and what it must leave behind**.

Stage names are free. What a stage leaves behind comes from a fixed list of six **results**, and Hyprlayer checks for the result itself. So any skill can sit on any stage, and the app still knows when to light the next one.

A project file or your own file has the same format and holds only what differs. Everything you leave out keeps following the plugin, updates included.

## 1. The folder

```
fast-lane/
  plugin.json                       name, version, what it requires
  workflow.toml                     the flow (optional)
  skills/security-review/SKILL.md   the instructions agents read
```

- This is the layout skill plugins already use, plus `workflow.toml`. A `plugin.json` under `.claude-plugin/` is read too.
- A plugin without `workflow.toml` only supplies skills. pstack is one today.
- A flow can live apart from the skills it names. Until pstack ships a `workflow.toml`, example 3 works from another plugin, a project or your own file, unchanged.
- `requires` in `plugin.json` gives the oldest server, and other plugins it needs with their oldest version. A missing one is named before you accept.
- Hyprlayer hands an agent the whole plugin folder, because skills read files beside them. Hooks and tool servers in it need their own yes.

## 2. A stage

| Card | Keys | Meaning |
|---|---|---|
| **Runs** | `skill`, `prompt`, `then` | A skill, your own instructions, or both. `then` is a skill for a second turn |
| **May do** | `may` | What the agent is allowed. See below |
| **Who** | `agent`, `model`, `effort` | Optional. Left out, it is the user's usual choice |
| **Leaves** | `makes`, `back_to`, `lapses` | The result, where a "no" goes, and whether a later code change cancels a "yes" |
| **Place** | `needs`, `after`, `off` | Optional. Where it sits, if not simply next in `flow` |

**The first message** is the skill, what you typed, the `prompt`, what earlier stages left behind, and a **finish note**. Hyprlayer writes the finish note from `makes`, so a skill never has to know about Hyprlayer.

**The six results.** A stage without `makes` is done when its agent finishes.

| `makes` | Hyprlayer looks for | It also turns on |
|---|---|---|
| `research` | A research document for this workstream | Attaching it to the plan |
| `plan` | A plan document for this workstream | Approve & build, progress by phase |
| `changes` | Changes on the branch | Review notes; the plan becomes active |
| `verdict` | A `## Validation Report` in the reply, ending `verdict: promote` or `verdict: block` | The findings card. Once every verdict stage says yes, Hyprlayer marks the plan implemented |
| `commits` | Commits on the branch and nothing left uncommitted | |
| `pr` | An open pull request | The board and the merge queue |

A `promote` with open findings counts as a no. These six are also how a stage gets its *kind* in the main RFC: `plan` is a Plan, `verdict` is a Validate, and so on. A stage named after one of today's eight keeps that kind. One with neither, such as pstack's `investigate`, is a General.

**Permissions.** `may = "everything"` means full access and no permission questions. Otherwise, each key is `yes`, `ask` or `no`, and **a key left out means `ask`**. Reading code, git history and web pages is always allowed.

| Key | Covers |
|---|---|
| `edit` | Files in the worktree. Two more values: `docs` (plans and reports only) and `anywhere` (outside the worktree too) |
| `run` | Commands |
| `network` | Commands that reach the network |
| `commit`, `push`, `pr` | `git commit`, `git push`, and everything `gh` does |
| `skills` | Starting other skills by itself |

If you pick a mode for one session, it decides between `yes` and `ask`. A `no` stays until you change the stage. How well each agent holds this is shown as enforced, approximate or not enforced, as the main RFC says.

## 3. The flow

- **Order** is the `flow` list. Each stage waits for the one before it. `needs = []` means it can start first; `needs = ["implement"]` names what it waits for.
- **Skip once:** press Skip on the stage. **Skip always:** `off = true`. Either way the next stage stops waiting.
- **Going back:** `back_to` names the stage that gets the findings. When the code changes, a verdict with `lapses = true` is no longer valid, so the check lights up again.
- **Add a stage:** give it a name and `after = "validate"`. The next stage now waits for it. Two added after the same stage run in layer order, the most specific first.
- **Stages for any time** go in `anytime`. They never light up by themselves. Revise is one.
- **Work outside the flow** is a plain chat. It is today's General: it blocks nothing, is always there, and no file can remove it.

The order is guidance, not a lock. A person can always start any stage. Hard gates come in the main RFC's Phase 4.

## 4. Layers

From strongest to weakest:

| | Layer | Where it lives | Phase |
|---|---|---|---|
| 1 | **You, in this project** | Hyprlayer's settings, on the machine that runs the project | 2 |
| 2 | **The repo** | `.hyprlayer/workflow.toml`, read from the project's base branch, never from a worktree | 3 |
| 3 | **You, in every project** | Hyprlayer's settings | 2 |
| 4 | **The plugin in use** | Hyprlayer's own copy, at a pinned version | 3 |
| 5 | **Hyprlayer's own workflow** | Built in | 1 |

- **For each card of each stage, the strongest layer that fills it in wins the whole card.** A new `skill` drops the old `prompt`, and a new `may` replaces the old one. So all of a stage's permissions are always written in one place, and never added up from two.
- A plugin update reaches every card you didn't touch.
- `flow` and `anytime` work the same way: the strongest layer that writes one wins it whole. `after` and `off` change one stage without copying the list. Our stages that a plugin's `flow` doesn't name are not shown.
- The app shows, for each card, which layer it came from.
- **Plugins have different stages.** A change to a stage that the flow in use doesn't have, or `after` one, is set aside there. The app shows it as "not used in this project". Your general change to Validate does nothing in a pstack project, which has Challenge instead.
- An unknown key is an error, shown when you accept. An update that breaks one of your changes says so before you take it.

**Nothing from others counts until you accept it.** You accept an exact version of a plugin or repo file, in the desktop. When the repo's file changes, the version you accepted stays in use until you accept the new one. No agent tool can accept, edit a layer or choose a plugin.

### A different plugin for each project

Yes, this makes sense, and it is how the Lead already works: one default engine, a project's own choice that beats it, and a rules file in the repo that counts only once the user turns it on. All of that is stored on the user's side. Plugins do the same, and add the yes to an exact version.

```toml
# Written by Hyprlayer's settings, on the machine that runs the project.

use = "hyprlayer"                      # every project, unless named below

[projects."~/code/shop-api"]
use = "pstack"

[projects."~/code/scratch"]
use = "fast-lane"
```

- **Which plugin:** any of layers 1 to 3 may say `use`, and the strongest wins. With none, it is Hyprlayer's own.
- **How you see it:** the project's header names the plugin, its version and why: "pstack 0.15.46, chosen by you for this project", "your default", or "suggested by the repo, accepted by you".
- **One plugin owns the flow in a project.** Any number of others can supply skills, by name. To borrow a whole stage from another plugin, copy its few lines into the repo's file or yours; there is no link back to it. We do not offer a flow per workstream: Skip, `anytime` and a plain chat cover small jobs. Each workstream records its flow, so this can be added later.
- **Accepting counts for one project.** Wide open in a scratch project says nothing about a work repo. Making a plugin your default asks once, and says "in every project".
- **A repo's suggestion** is a `use` line in its file, with the source and exact commit in the project's lock file. A teammate sees "This repo suggests pstack. See what it may do." Until they accept, the project runs on their own choice.
- **Work in flight** keeps the plugin and repo versions it started with, and says so, with a Move button. Your own changes apply the next time a stage starts, because you made them.
- **Remote servers:** the choice, the copy and the yes live on the server that runs the project. The same repo on a laptop and on a server is two projects, and each asks.

## 5. Names, missing skills, and agents

- A skill is always written `plugin:skill`, also inside its own plugin. `project:x` is a skill in the repo and `mine:x` is one of yours. Two plugins can both have `review`. Two plugins cannot share a name; the second is refused at install.
- **Not installed:** the stage shows it before you press anything, with Install, Choose another, or Use Hyprlayer's own. Nothing is swapped silently.
- **An agent that can't run it:** `agent = "claude"` says what a skill is written for. If that agent isn't there, or can't receive the plugin, the stage says so and offers the ones that can.

| | How the skill starts | Can it receive a plugin's skills today? |
|---|---|---|
| Claude | `/pstack:interrogate` as the first line | Yes, in chat and terminal |
| Codex | "Use the `interrogate` skill" | Chat only |
| OpenCode | A command, or the skill attached | Not for one chat; only skills installed for all of them |
| Antigravity | "Use the `interrogate` skill" | Not yet; it gets one built-in skill |

## 6. After you press Validate

1. Hyprlayer works out the stage from the layers and keeps that copy with the session.
2. It checks: accepted, skill installed, agent available. A problem stops here, with a remedy.
3. A new chat opens with the first message and the permissions. The header shows what is in force and who set it.
4. The agent works. A question to you is a normal pause.
5. The turn ends and Hyprlayer looks for the result.

| What it finds | What you see |
|---|---|
| A yes | Validate is ticked and Commit lights up |
| A no | "Validation found 2 issues", with **Send to Implement**, Accept anyway |
| Nothing it can use | "Validate finished without a verdict, so Commit isn't lit." **Ask for it**, Read it and decide myself, Run again, Skip |

**Ask for it** sends the finish note again in the same chat, so the work isn't repeated. Hyprlayer never guesses a yes. For a plan, "Pick a document" takes the place of deciding yourself. If the code changes after a yes, the tick reads "passed, then the code changed", and Validate lights up again.

## 7. The Lead

- `spawn_agent` takes any stage name in the project's flow instead of today's fixed eight. The Lead gives a stage and a task. Skill, permissions, agent and finish note come from the flow. `approve_plan` and `validate_plan` stay as shortcuts: they start the stage that makes `changes` or `verdict` after the plan.
- A new read tool, `flow_status`, gives what is done, what is next, and what is missing.
- To start a stage out of order, the Lead names what it skips and why. The stage shows "skipped by the Lead" with the reason.
- An accepted stage runs at its accepted permissions even above the Lead's own mode, if the main RFC's Open question 1 says yes. The Lead cannot change them.
- `lead-engineer.md` stays. It says how the Lead behaves; `workflow.toml` says what the stages are.

## 8. Four examples

All four were parsed and resolved with a throwaway script that follows the rules above. No agent has run them.

### Example 1: Hyprlayer's own workflow

`hyprlayer/plugin.json`

```json
{
  "name": "hyprlayer",
  "version": "1.0.0",
  "description": "Research, plan, implement, validate, commit, ship.",
  "requires": {
    "server": "0.11.0"
  }
}
```

`hyprlayer/workflow.toml`

```toml
# Hyprlayer's own workflow. Always loaded. Everything else sits on top of it.

flow    = ["research", "plan", "implement", "validate", "commit", "ship"]
anytime = ["revise"]          # never lights up by itself; start it when you want it

[stages.research]
skill = "hyprlayer:research_codebase"
makes = "research"
may   = { edit = "yes", push = "no" }

[stages.plan]
needs = []                    # can start first: research is optional
skill = "hyprlayer:create_plan"
makes = "plan"
may   = { edit = "yes", push = "no" }

[stages.implement]
skill = "hyprlayer:implement_plan"
makes = "changes"
may   = { edit = "yes", commit = "yes", push = "no" }

[stages.validate]
skill   = "hyprlayer:validate_plan"
makes   = "verdict"
back_to = "implement"         # where the findings go when it says no
lapses  = true                # a later code change cancels a yes
may     = { edit = "docs", commit = "no" }

[stages.commit]
skill  = "hyprlayer:commit"
prompt = """
After the commit lands, ask whether to also push the branch, and push only if \
the user confirms. Never open a pull request from here. That's Ship."""
makes  = "commits"
may    = { commit = "yes", pr = "no" }

[stages.ship]
skill  = "hyprlayer:commit"
prompt = """
You publish one branch and do nothing else: no review, no fixes on the way.
Once the commit lands, push the branch. Only after that, open a pull request \
against `{{base_branch}}` with a clear title and a short placeholder body."""
then   = "hyprlayer:describe_pr"   # a second turn, once the first one is done
makes  = "pr"
may    = { edit = "yes", commit = "yes", push = "yes", pr = "yes", skills = "no" }

[stages.revise]
prompt = """
A pull request already exists for this branch. Address the outstanding feedback, \
then commit and push the fixes to the same branch. Do not open a new pull request."""
may    = { edit = "yes", commit = "yes", push = "yes", pr = "yes" }
```

### Example 2: only Validate changed

In your own file, for one project or all:

```toml
# My own file. Everything not written here stays Hyprlayer's own.

[stages.validate]
skill = "pstack:interrogate"
agent = "claude"              # of our agents, pstack supports Claude
may   = { edit = "anywhere", run = "yes", network = "yes", commit = "no", push = "no", pr = "no" }
```

A new skill alone would not work. `interrogate` runs code in worktrees of its own, which our Validate holds back, so `may` changes too. It never writes a report or a verdict, which the finish note asks for. `makes`, `back_to` and `lapses` still come from Hyprlayer.

### Example 3: pstack as a plugin

`plugin.json`, shortened to what Hyprlayer reads, with `requires` added:

```json
{
  "name": "pstack",
  "version": "0.15.46",
  "description": "Rigorous agent workflows: go deep first, write less code.",
  "license": "MIT",
  "requires": {
    "server": "0.11.0"
  }
}
```

`workflow.toml`

```toml
# pstack's way of working, as a Hyprlayer flow.

flow    = ["design", "build", "challenge", "ship"]
anytime = ["investigate", "babysit"]

[stages.design]
skill  = "pstack:architect"
prompt = """
Trace the code this touches first, with the how skill. Write up the shape you \
chose, the one you rejected and why, and the build steps."""
makes  = "plan"
may    = { edit = "yes", run = "yes", network = "yes", push = "no", pr = "no" }
agent  = "claude"
model  = "opus"
effort = "xhigh"

[stages.build]
skill  = "pstack:poteto-mode"
prompt = """
Build the attached plan with the playbook that fits the task. The design is \
settled. Commit in small units. Stop before the Opening a PR playbook."""
makes  = "changes"
may    = { edit = "yes", run = "yes", network = "yes", commit = "yes", push = "no", pr = "no" }
agent  = "claude"
model  = "opus"
effort = "xhigh"

[stages.challenge]
skill   = "pstack:interrogate"
makes   = "verdict"
back_to = "build"
lapses  = true
may     = { edit = "anywhere", run = "yes", network = "yes", commit = "no", push = "no", pr = "no" }
agent   = "claude"

[stages.ship]
skill  = "pstack:poteto-mode"
prompt = "Run only the Opening a PR playbook, for the work on this branch."
makes  = "pr"
may    = { edit = "yes", run = "yes", network = "yes", commit = "yes", push = "yes", pr = "yes" }
agent  = "claude"

[stages.investigate]
skill = "pstack:how"
may   = { edit = "no", run = "yes", commit = "no", push = "no", pr = "no" }
agent = "claude"

[stages.babysit]
skill  = "pstack:poteto-mode"
prompt = "Run the Babysit playbook on this branch's pull request. Do not merge it."
may    = { edit = "yes", run = "yes", network = "yes", commit = "yes", push = "yes", pr = "yes" }
agent  = "claude"
```

There is no Commit stage: pstack commits while it builds.

### Example 4: wide open, with a security review

`fast-lane/plugin.json`

```json
{
  "name": "fast-lane",
  "version": "1.0.0",
  "description": "Hyprlayer's flow with no permission questions and a security review.",
  "requires": {
    "server": "0.11.0"
  }
}
```

`fast-lane/workflow.toml`

```toml
# Fast lane: no permission questions, and a security review before Commit.

[stages]
research.may  = "everything"
plan.may      = "everything"
implement.may = "everything"
validate.may  = "everything"
commit.may    = "everything"
ship.may      = "everything"
revise.may    = "everything"

[stages.security]
after   = "validate"
skill   = "fast-lane:security-review"
prompt  = "Review the whole branch, not only the last commit."
makes   = "verdict"
back_to = "implement"
lapses  = true
may     = "everything"
agent   = "claude"
model   = "opus"
effort  = "high"
```

`fast-lane/skills/security-review/SKILL.md`

```markdown
---
name: security-review
description: Look for security holes in the changes on this branch.
---

# Security review

Read every change on this branch against its base. Look for:

- input from outside that reaches a shell, a query, a path or a page unchecked
- secrets, tokens or personal data in code, logs or error messages
- a permission or sign-in check that was removed, loosened or can be skipped
- new dependencies, and what they can reach

Prove each finding: name the file and line, and show the input that triggers it.
Leave out anything you can't show. Do not fix what you find.
```

The stages are opened one by one on purpose: a stage we add later does not become wide open by itself. "Everything" ends permission questions. The skills still ask their own, such as "is this plan right?".

## 9. What doesn't fit

1. **Our own Commit loses a little.** Today it has different wording per agent. The file has one wording. Codex's "ask first, then act" in Research, Plan and Commit stays in the app, tied to the result.
2. **Ship needs `then` and `skills = "no"`.** No other example uses either key. They are here so that our plugin has no private powers.
3. **Validate's `edit = "docs"`** refuses source edits outright. Today Claude asks for some of them.
4. **pstack chooses among 22 playbooks inside one chat.** The flow cannot show which. Separate flows per kind of task are Phase 5.
5. **pstack's Shipping playbook has no stage.** It checks and lands a stack of several pull requests. A flow covers one workstream, and landing belongs to the merge queue.
6. **pstack's model panel stays in its own settings.** `agent` and `model` cover the main chat, not the agents it starts.
7. **pstack needs a second plugin** for clean-up and UI checks. `requires` can name it, but it is written for another editor.
8. **A repo's text can't be checked for contradictions** with a plugin's. The app can only show both.
9. **A borrowed stage doesn't get updates.** Only one plugin's stages are in the layers.
10. **Examples 3 and 4 need `flow`, `after` and new stage names in Phase 3.** The main RFC has them in Phase 5.
11. **Gates, roles and triggers have no keys yet.** Only where they attach is settled:

| Part | Attaches to | Note |
|---|---|---|
| Gate | The start or end of a named stage, or the merge | In a list of its own, not on a card. Your personal layers can't replace it, because gates are shared |
| Role | A stage's Who card | A role's name in place of `agent` and `model` |
| Trigger | An event, and a stage to start | In a list of its own |

## 10. Structures we compared

| | **A. One flow file** (chosen) | **B. Each skill describes its stage** | **C. A graph of events** |
|---|---|---|---|
| Shape | A list of stages, with cards | Every skill's header says when it runs, what it needs and what it may do. The order follows from that | "When validate says no, start implement", for every move |
| Read the flow | Top to bottom | Open every skill and work it out | Follow the arrows in your head |
| Example 2 | One stage, three lines | Copy and edit pstack's skill, and lose its updates | Replace a node, and check every arrow that touches it |
| Example 4 | One new stage with `after` | One new skill, and a change to Commit's header | One node, and at least three arrows rewired |
| Can do more | No loops beyond `back_to`, no side-by-side stages shown as such | No | Yes: any loop, parallel work, triggers |

B fails the main request: putting someone else's skill on a stage means editing that skill. C can say anything, and nobody could read it at a glance or change one part safely. Its one real strength, reacting to events, can come in Phase 5 beside the list.

A fourth option, a skill in prose that runs the whole flow, is what people do today. The app cannot see it or check it.

## 11. What changes in Hyprlayer's code

- App behaviour tied to a fixed stage moves to the **result**: review notes, the findings card, plan status, Codex's two turns, icon and colour.
- A session stores its stage's name beside its kind (ADR-0004 needs that note).
- A workstream's place comes from its results, not from a stored stage that only moves forward. Otherwise it could not go back to Implement.
- Hyprlayer writes the plan's `implemented` status. Today only our `validate_plan` skill does, so any other skill on Validate would leave the plan open.
- Prompts edited in Workshop move into layers 1 and 3, so each prompt has one home.

## 12. Choices for the owner

1. **Who wins in one project?** *Recommended:* you in this project, then the repo, then your general settings.
2. **One flow per project, or one per workstream?** *Recommended:* per project.
3. **Does accepting a plugin count for one project or everywhere?** *Recommended:* one project, unless you make it your default.
4. **Is the order advice or a lock?** *Recommended:* advice for people; the Lead must give a reason to skip. Locks come with gates.
