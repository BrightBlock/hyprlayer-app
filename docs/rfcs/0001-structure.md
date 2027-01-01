# RFC 0001: Structure of a workflow plugin

- **Status:** Draft, revised 2026-12-29 after two outside reviews. Nothing here is built.
- **Belongs to:** [`0001-workflow-plugins.md`](0001-workflow-plugins.md), which covers why, trust, gates and phases.
- **Examples:** [`0001-structure-examples.md`](0001-structure-examples.md) has five complete plugins, and what doesn't fit.

## The format on one screen

A plugin is a folder of skills plus one file, `workflow.toml`:

```
fast-lane/
  plugin.json                       name, version, what it requires
  workflow.toml                     the flow
  skills/security-review/SKILL.md   the instructions agents read
```

```toml
# Fast lane: no permission questions, and a security review before Commit.

extends = "hyprlayer"

[stages]
research.may  = "everything"
plan.may      = "everything"
implement.may = "everything"
validate.may  = "everything"
commit.may    = "everything"
ship.may      = "everything"
revise.may    = "everything"

[stages.security]
label   = "Security review"
after   = "validate"
skill   = "fast-lane:security-review"
prompt  = "Review the whole branch, not only the last commit."
makes   = "verdict"
back_to = "implement"
may     = "everything"
agent   = "claude"
```

| A stage says | Keys |
|---|---|
| **What it runs** | `skill`, `prompt` (your own instructions), or both. `also` adds instructions and replaces nothing |
| **What its agent may do** | `may`: `edit`, `run`, `network`, `commit`, `push`, `pr`, or `"everything"` |
| **Who does it** | `agent`, `model`, `effort`. Left out, your usual choice |
| **What it leaves behind** | `makes`, and `back_to` for where a "no" goes |
| **Where it sits** | `flow` lists the order. `after`, `before`, `needs`, `off` and `label` are for exceptions |

`flow` and `anytime` list a plugin's stages. `extends` starts from another plugin. That is the whole format.

A plugin without `workflow.toml` only supplies skills. A flow can also live apart from the skills it names.

## 1. What a stage leaves behind

Any skill can sit on any stage, because Hyprlayer checks for the **result**, not for the skill. There are six:

| `makes` | Hyprlayer looks for |
|---|---|
| `document` | A document this run wrote, such as research or a design. The stage counts as Research |
| `plan` | A plan document this run wrote, with steps to tick off |
| `changes` | Code this run changed, committed or not |
| `verdict` | The agent's yes or no |
| `commits` | Commits from this run, and nothing left uncommitted |
| `pr` | An open pull request for this branch |

A stage without `makes` is done when its agent finishes. Later stages are given what earlier ones made.

**The verdict comes through a tool.** The agent calls `report_result` with its answer, its findings, the checks it did not run, and the checks left for a person. Hyprlayer knows which run is calling, so a quoted or old report can't count. A yes with an open finding counts as a no. No model reads the reply to decide a pass. Hyprlayer adds a short **finish note** to the first message, so the skill needn't know any of this.

Which agents have the tool today, and what the others do instead, is in the main RFC under [How a stage reports its result](0001-workflow-plugins.md#how-a-stage-reports-its-result).

**What a verdict proves:** that this reviewer said yes, in this session, about this version of the code. It is one agent's word, not proof that the code is right.

## 2. Going forward and back

The place of a workstream comes from a record of its runs, not from what lies on the branch. The main RFC says [what a record holds](0001-workflow-plugins.md#the-run-record). For a flow it means:

- **A yes counts only for the code it was given.** "The code" is the branch's own changes against its base, committed or not. Plans and reports a stage writes are not part of it, so a review that writes its report doesn't cancel its own yes. Committing, or a clean merge or rebase onto the base, keeps a yes. Any other change cancels it, and the review lights up again. So does changing what the review runs, by your own edit or a **Move**. A yes that comes late, or from a reviewer that changed the code itself, is kept in the history and doesn't count.
- **A yes with checks not run** waits. You decide, or the Lead in full access.
- **A no goes back.** The stage in `back_to` needs work until a new run changes the code, or a new review of the same code says yes, for example once a missing check has been run. The findings go to its last chat, as **Fix all** does today, if that chat can go on and its skill, instructions and permissions are still the stage's. Otherwise they go to a new chat. A second no while one is open joins it.
- **Two verdict stages** both need a yes on the current code. Reviews in `anytime` or turned `off` don't hold a merge or a plan.
- **Skipped**, **accepted anyway** and **decided by a person** are three different records, and each covers only that code.
- **Work that was there before** a stage ran shows as "already there", not as a pass.

## 3. The flow

- Each stage waits for the one before it in `flow`. `needs = []` doesn't wait; `needs = ["plan"]` waits for that one.
- `after` or `before` adds a stage, and the one behind it now waits for it. Several in the same spot run in this order: the plugin's, the repo's, yours.
- `off = true` takes a stage out. What waited for it waits for the one before it, and stages placed beside it keep their place.
- `anytime` stages never light up by themselves. A plain chat is always there and blocks nothing.
- A stage's name is its identity and `label` is what people see, so a label can change freely.
- A loop, or a `back_to` that isn't an earlier stage, is refused when the file is read.

The order is advice until gates arrive in Phase 4: a person can start any stage. Whether Hyprlayer's own Merge button waits for the reviews from Phase 2 is a choice for the owner.

## 4. Changing part of a flow

A plugin starts from nothing, unless it says `extends = "<plugin>"`. Then it starts from that plugin and keeps getting its updates. One level only. Hyprlayer's own workflow is built in and is the default, but it does not sit under other plugins.

On top of the flow in use, from strongest to weakest:

| | | Where it lives | Phase |
|---|---|---|---|
| 1 | **You, in this project** | Your settings, on the server that runs the project | 1 |
| 2 | **The repo** | `.hyprlayer/workflow.toml`, read from the base branch | 3 |
| 3 | **You, in every project** | Your settings | 1 |
| 4 | **The plugin**, on top of the one it extends | Hyprlayer's own copy | 2 |

**Each key is decided on its own, and the strongest layer that writes it wins.** Setting `run` leaves a `no` on `push` alone. Lists are replaced whole. Four rules prevent surprises:

- What a stage runs is one thing. Whoever writes `skill` or `prompt` replaces both, so a stage can run only your own instructions. To keep the skill and change the prompt, write both. A new `agent` drops the old model.
- `also` adds up, and never drops anyone's permissions. A repo can add "never force-push" to a stage without copying it.
- When a layer writes a new `skill` or `prompt`, permissions from *your* weaker layers no longer apply to it. You gave them to something else.
- When an update changes a key you also changed, Hyprlayer asks which to keep. Everything else follows the update.

**Nothing disappears quietly.** Your general change to a stage this flow lacks waits, shown as "not used in this project". When a plugin, a repo or your setting for this project names a missing stage, Hyprlayer names the problem and asks. It doesn't take an update that causes one until you decide.

Before you accept a flow or start a stage, you see the full resulting list, with what each layer changed.

## 5. A plugin for each project

You pick a default and can pick another for any project, as with the Lead's engine today:

```toml
# Your choices, written by Hyprlayer's settings.

use = "hyprlayer"             # every project, unless named below

[projects.shop-api]
use = "pstack"

[projects.scratch]
use = "fast-lane"
```

- **Which one:** your choice for the project, then the repo's suggestion if you accepted it, then your default, then Hyprlayer's own. The header says which, and why.
- **One flow in a project.** Other plugins can supply skills to it. A flow per workstream can come later.
- **Accepting covers** one repo in one project, on one server, for one exact version. Every update needs a new yes, even one that only changes instructions. Making a plugin your default asks once, for all projects.
- **Work under way** keeps a stored copy of the flow it started with. **Move** shows what would change, and cancels a yes from a stage that changed. Your own edits apply the next time you start a stage, and the record says which version ran.

Moved folders, forks, several repos, monorepos, a teammate who says no and the lock file are in the main RFC, under [Whose yes](0001-workflow-plugins.md#whose-yes-and-where-it-counts).

## 6. Permissions, honestly

Each key is `yes`, `ask` or `no`. **A key nobody wrote means `ask`.** Reading code and history is always allowed.

| Key | Means |
|---|---|
| `edit` | Files in the worktree. Also `docs` (plans and reports only) and `anywhere` |
| `run` | Commands of any kind |
| `network` | Commands that go online. The agent's own web reading is separate and stays allowed, so `no` does not mean offline |
| `commit`, `push`, `pr` | `git commit`, `git push`, and `gh` |

`"everything"` is short for all six keys at their most open (`edit = "anywhere"`, the rest `yes`), merged key by key like any others, so permission questions stop only while no key says `ask`. Where two keys meet, the narrower one decides: `push = "no"` beats `run = "yes"`. `network = "no"` with `push` or `pr` set to `yes` is refused. A mode you pick for one session decides when to ask, and leaves every `no`.

**A `no` is only as good as the agent program.** With `run = "yes"`, an agent can push from inside a script. So a `no` on `commit`, `push` or `pr` is **best effort** at most: it stops mistakes, not intent. What each agent program can hold is in the main RFC's [table](0001-workflow-plugins.md#permissions). Two things to know when you write a file: Codex can't ask about one kind of command, so it asks about all of them. And `edit = "docs"` is **not held** on Codex when the stage may run commands: a build writes files, so the whole worktree is writable.

**The accept screen shows each key with its label**, held, best effort or not held, for the agent that will run the stage, not one label per stage:

> **Validate** runs `pstack:interrogate` on Claude. The Lead may start it.
> Runs any command, goes online, and edits files anywhere, without asking.
> Told not to commit, push or open pull requests. **Best effort:** a script can still do it.
> Added instructions: none. *(Anything a layer adds with `also` is shown here in full.)*

## 7. Skills

- A skill is written `plugin:skill`. `project:x` is one in the repo, and `mine:x` is yours.
- **Claude** gets each plugin's folder and starts with `/pstack:interrogate`. It accepts several folders at once.
- **Codex and Antigravity** get the exact path: "Read and follow `…/pstack/skills/interrogate/SKILL.md`". So two plugins can both have `review`. We don't rename folders, because skills read the ones beside them. This is untested. An OpenCode chat can't be given a skill today, so the stage says so.
- **Skill missing, or the agent can't run it:** the stage says so before you start it, and offers a fix. Nothing is swapped quietly.
- Some launch habits stay in Hyprlayer's code, for our own skills only: Ship's second step, Codex planning in two steps, the format of review notes. Other plugins can't ask for them.

## 8. Pressing Validate

1. Hyprlayer works out the stage, checks that you accepted it, and that its skill and agent are there.
2. A chat opens with the skill, the plan and the finish note. Its header shows the permissions and who set them.
3. The agent works, then calls `report_result`.

| Answer | What you see |
|---|---|
| **Yes** | Validate is ticked and the next stage lights up |
| **Yes, 2 checks not run** | You decide, or the Lead in full access: count it, or run again |
| **No** | The findings, with **Send to Implement** and **Accept anyway** |
| **None yet** | "Validate hasn't reported yet." Reply, **Ask for it**, **Decide myself**, **Run again** or **Skip** |

## 9. The Lead

- It starts a stage by name with a task. The flow supplies the skill, permissions and agent.
- It may start an accepted stage above its own mode, if the owner says yes to that choice: only in that project, and only on the agent shown when you accepted. It can't switch to an agent that holds the permissions less well.
- To skip a stage it must give a reason, which is recorded. It can't accept, change or choose a flow.
- `approve_plan` starts the next stage that makes `changes`; `validate_plan` starts the next verdict stage still without a yes.
- `lead-engineer.md` stays, for how the Lead behaves.

## 10. Structures we compared

- **One list of stages** (chosen). It reads top to bottom, and a swap is a few lines.
- **Each skill describes its own stage.** Putting someone else's skill on a stage would mean editing that skill.
- **A graph of arrows between stages.** It can say more. Both reviewers sketched one, and both found the list easier to read. Hyprlayer builds the arrows from the list.

The owner's choices are in the main RFC, under [Choices for the owner](0001-workflow-plugins.md#choices-for-the-owner).
