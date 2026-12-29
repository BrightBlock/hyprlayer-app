# RFC 0001: Five example plugins

These belong to [`0001-structure.md`](0001-structure.md). A throwaway script parsed all five and worked out each flow by that file's rules. It also replayed a run with two reviewers, late answers and a restart. No agent has run them.

| Example | The flow that comes out |
|---|---|
| 1. Hyprlayer's own | Research, Plan, Implement, Validate, Commit, Ship. Any time: Revise |
| 2. One stage swapped | The same six |
| 3. pstack | Design, Build, Challenge, Ship. Any time: Investigate, Babysit |
| 4. Wide open | Research, Plan, Implement, Validate, **Security review**, Commit, Ship. Any time: Revise |
| 5. A company on top of pstack | Design, Build, Challenge, **Compliance check**, Ship. Any time: Investigate, Babysit |

## 1. Hyprlayer's own workflow

`plugin.json`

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

`workflow.toml`

```toml
# Hyprlayer's own workflow. Built in, and the default.

flow    = ["research", "plan", "implement", "validate", "commit", "ship"]
anytime = ["revise"]          # start it when you want it

[stages.research]
skill = "hyprlayer:research_codebase"
makes = "document"
may   = { edit = "yes", network = "yes", push = "no", pr = "no" }

[stages.plan]
needs = []                    # doesn't wait: research is optional
skill = "hyprlayer:create_plan"
makes = "plan"
may   = { edit = "yes", network = "yes", push = "no", pr = "no" }

[stages.implement]
skill = "hyprlayer:implement_plan"
makes = "changes"
may   = { edit = "yes", network = "yes", commit = "yes", push = "no", pr = "no" }

[stages.validate]
skill   = "hyprlayer:validate_plan"
makes   = "verdict"
back_to = "implement"         # where the findings go after a no
may     = { edit = "docs", network = "no", commit = "no", push = "no", pr = "no" }

[stages.commit]
skill  = "hyprlayer:commit"
prompt = """
After the commit lands, ask whether to also push the branch, and push only if \
the user confirms. Never open a pull request from here. That's Ship."""
makes  = "commits"
may    = { network = "yes", commit = "yes", push = "ask", pr = "no" }

[stages.ship]
skill  = "hyprlayer:commit"
prompt = """
You publish one branch and do nothing else: no review, no fixes on the way.
Once the commit lands, push the branch. Only after that, open a pull request \
against `{{base_branch}}` with a clear title and a short placeholder body."""
makes  = "pr"                 # Hyprlayer then asks for the full description
may    = { edit = "yes", network = "yes", commit = "yes", push = "yes", pr = "yes" }

[stages.revise]
prompt = """
A pull request already exists for this branch. Address the outstanding feedback, \
then commit and push the fixes to the same branch. Do not open a new pull request."""
makes  = "changes"
may    = { edit = "yes", network = "yes", commit = "yes", push = "yes", pr = "yes" }
```

## 2. Only Validate changed

In your own settings, for one project or all:

```toml
# My own change. Everything not written here stays Hyprlayer's own.

[stages.validate]
skill = "pstack:interrogate"
agent = "claude"
may   = { edit = "anywhere", run = "yes", network = "yes" }
```

`interrogate` runs code in copies of the project, so three permissions open too. `commit`, `push` and `pr` stay `no`, because this file doesn't touch them. It gives no verdict by itself; the finish note asks for one.

## 3. pstack

`plugin.json`, shortened, with `requires` added:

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

`workflow.toml`. pstack doesn't ship this today. Until it does, a small plugin with this file can name pstack's skills.

```toml
# pstack's way of working, as a flow.

flow    = ["design", "build", "challenge", "ship"]
anytime = ["investigate", "babysit"]

[stages.design]
skill  = "pstack:architect"
prompt = """
Trace the code this touches first, with the how skill. Write up the shape you \
chose, the one you rejected and why, and the build steps."""
makes  = "document"
may    = { edit = "yes", run = "yes", network = "yes", commit = "no", push = "no", pr = "no" }
agent  = "claude"
model  = "opus"
effort = "xhigh"

[stages.build]
skill  = "pstack:poteto-mode"
prompt = """
Build the attached design with the playbook that fits the task. The design is \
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
may   = { edit = "no", run = "yes", network = "yes", commit = "no", push = "no", pr = "no" }
agent = "claude"

[stages.babysit]
skill  = "pstack:poteto-mode"
prompt = "Run the Babysit playbook on this branch's pull request. Do not merge it."
may    = { edit = "yes", run = "yes", network = "yes", commit = "yes", push = "yes", pr = "yes" }
agent  = "claude"
```

## 4. Wide open, with a security review

The `workflow.toml` is at the top of [`0001-structure.md`](0001-structure.md). Each stage is opened by name, so one we add later doesn't become open by itself.

`plugin.json`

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

`skills/security-review/SKILL.md`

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

## 5. A company on top of pstack

`plugin.json`

```json
{
  "name": "acme-flow",
  "version": "2.1.0",
  "description": "pstack, with Acme's compliance check and house rules.",
  "requires": {
    "server": "0.11.0",
    "pstack": "0.15"
  }
}
```

`workflow.toml`

```toml
# How we build at Acme: pstack, plus our compliance check and one house rule.

extends = "pstack"

[stages.build]
also = "Never force-push. To update a branch, merge main into it."

[stages.ship]
also = "Never force-push. To update a branch, merge main into it."

[stages.compliance]
label   = "Compliance check"
before  = "ship"
skill   = "acme-flow:compliance"
makes   = "verdict"
back_to = "build"
may     = { edit = "docs", run = "ask", network = "no", commit = "no", push = "no", pr = "no" }
```

`skills/compliance/SKILL.md`

```markdown
---
name: compliance
description: Check a change against Acme's data-handling rules.
---

# Compliance check

Read every change on this branch against its base. Say no when a change:

- stores personal data without an expiry
- sends personal data to a service that is not on the list in `docs/vendors.md`
- removes an entry from the audit log

Name the file and line for each. Do not fix what you find.
```

## What doesn't fit

**Our own stages.** Some of what they do today stays in Hyprlayer's launch code, for our own skills only: the starting mode, Ship's own agent and second turn, Codex's two turns, a goal's report-only review. The full list is in the main RFC, under [Phases](0001-workflow-plugins.md#phases). Our Validate changes in two ways. It says `no` to source edits, pushes and pull requests, where Claude asks today. And on Codex it can build and run tests, where it is read-only today.

**pstack**

- It picks among 22 playbooks inside one chat, and the flow can't show which.
- Landing a stack of pull requests has no stage. A flow covers one workstream.
- Its panel of models stays in its own settings. `agent` and `model` cover only the main chat.
- It needs a second plugin for clean-up and UI checks, written for another editor.

**The design itself**

- One stage can't be borrowed from another plugin. Use `extends`, or copy its lines.
- `"everything"` stops permission questions, not the questions a skill asks.
- Two plugins' prose can contradict each other, and Hyprlayer can only show both.
- A fully open agent in one project can edit the settings of another on the same machine. Real separation is a separate server.
- Gates, roles and triggers have no keys yet. Gates will be a list of their own that personal layers can't change, a role will be a name in place of `agent`, and triggers will be a list of events.
