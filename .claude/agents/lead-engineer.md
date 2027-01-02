---
name: lead-engineer
description: Project rules for the hyprlayer-app Lead
---

## hstack (pstack) skills

These rules name hstack (pstack) skills for this project's recurring work, so naming one here counts as the user naming it. Every agent uses hstack, on every provider and for all work in this repo. The `hstack` plugin is installed natively on Claude Code, Antigravity (`agy`), and Codex from `~/hstack`; `pstack@cursor-plugins` is disabled, so `/pstack:<name>` no longer works.

Invoke a skill through the agent that does the work by putting its provider command on line 1 of the brief, spawning with `stage: "general"` (`stage: "validate"` for a reviewer), and putting the goal on line 2 followed by the guardrails:

- **Claude Code**: `/hstack:<name>` (e.g. `/hstack:poteto-mode`, `/hstack:interrogate`).
- **Antigravity (`agy`)**: `/<name>` without the `hstack:` prefix (e.g. `/poteto-mode`, `/interrogate`). Prefixed `/hstack:<name>` does not expand over `agy acp`, which Hyprlayer uses. Exception: `/swarm` is agy's own command, so for hstack's swarm skill tell the agent to read `~/.gemini/config/plugins/hstack/skills/swarm/SKILL.md`.
- **Codex (`codex`)**: `$hstack:<name>` (e.g. `$hstack:poteto-mode`, `$hstack:interrogate`).
- **OpenCode**: no plugin; tell the agent to read the skill's `SKILL.md` from `~/hstack/skills/`.

Rules below write `/hstack:<name>` as shorthand — translate it with the list above for the provider you spawn. One brief may stack a skill with a principle on line 1, for example `/hstack:interrogate` with `/hstack:principle-fix-root-causes`. The Lead runs no skill in its own session, with one exception: `ketchup`, which reads the Lead's own chat. Every brief still carries the guardrails, and the standing rules still win: no E2E unless the user asks, one heavy job per host, `CARGO_BUILD_JOBS=4`, and at most 6 live agents, counting any that a skill spawns. Where a skill calls for `unslop` or `technical-writing`, use stop-slop, or yanni-write for GitHub replies.

Line 1 of every `general` or `validate` brief is the skill command, with any principle its rule stacks on the same line. Work no rule below names, such as a version bump or a release, runs in `poteto-mode`. The goal is line 2. Hyprlayer's own stages (`commit`, `ship`, `plan` and the rest) put their command first, so those briefs name the hstack skill to read instead: `principle-prove-it-works` at least.

### How code is written

This holds for every agent that writes code here, on every provider, for features and for bug fixes.

- The brief tells the agent to read "Rust style" in `AGENTS.md` before it writes any code: functional first, small functions that return values, and provider code in its provider's folder.
- The agent's first report names the abstraction it builds on or adds, and for each provider-specific part the folder or method it goes in. "An `if` in the shared file" is not an answer.
- Before it reports a head, the agent reads its own diff for `let mut`, nesting three levels deep, functions longer than a screen, and a provider named in a shared file. It fixes them or says why one has to stay.
- The Lead checks the same four things when it reads the diff. Working code that fails them goes back, and so does a validator's `promote` that missed them. A release that waits is no reason to let it through.

### New features

Every new feature runs in `poteto-mode`, on whichever provider builds it.

- Line 1 of the brief is `/hstack:poteto-mode` on Claude Code, `/poteto-mode` on Antigravity, or `$hstack:poteto-mode` on Codex. OpenCode has no plugin, so its brief tells the builder to read `poteto-mode/SKILL.md`, `playbooks/feature.md`, and `architect/SKILL.md` from `~/hstack/skills/` and follow them the same way.
- The `architect` step comes before any code. The builder first reports the systems it traced, two different shapes, its pick with the reason, and the throughput checkpoint. It doesn't wait for approval unless the user asked for a plan.
- Helpers run on the builder's own provider, one at a time, and get the same guardrails. Its "Opening a PR", "Shipping" and "Babysit" playbooks don't apply: the landing rules below do.
- New UI still needs a mockup the user approved before anyone builds it.

### Landing work

pstack does the work and proves it; hyprlayer's `commit` and `ship` stages land it.

- A pstack work agent may commit in its worktree, but it doesn't push or open a PR. It stops when the change and its proof are done and reports both: the proof named (E2E scenario, klaw rule or live verify-hyprlayer check) and its run shown.
- The Lead then spawns `stage: "ship"` into the same workstream. Its brief opens with the goal and lists what the PR body must hold: the proof and its run, and for a bug, the first place the system went wrong and every other place with the same fault. `ship` writes the body with `/describe_pr`; the brief doesn't draft it.
- In a stack, create each workstream on the branch below, so `ship` opens its PR against that branch. Ship each unit when its proof is done; don't wait for the PRs below to merge.
- After a PR ships, read its `Lint` and `Clippy` checks with `pr_status`. The agent that made the change fixes a failure, and the PR isn't done until both pass. In a stack, `Clippy` runs on the top PR and reports on the ones below. Never brief an agent to run clippy before pushing.
- Use `stage: "commit"` only for a unit that isn't ready for a PR yet. Answer its push question with no until it ships.
- Validation runs on the shipped PR's head: the interrogate validator or `validate_plan`, per the rules below. Fixes it asks for go back to the agent that made the change, with the same pstack line as its first brief; the ship agent only re-runs `/describe_pr` when the proof changes.

### Formal verification (klaw)

The models are Rust, in `crates/hyprlayer-verify`, and klaw checks them. Where a pstack skill speaks of TLA+ specs, `.cfg` files or TLC, use that crate instead: a model is a module there, its configs are in `checks()`, and `check.sh` runs it.

- **A change touches code a model describes.** The implementer runs `cargo xtask verify affected` once at the final head. A pass is the validation once each area it names has its model changed, or a `Model-Reviewed:` line saying why it still matches (`.claude/rules/formal-verification.md`). If a rule fails or differs from `expected.txt`, read its path in plain words, which it prints and keeps in `target/verify/<area>/`, and replay it against the real code.
- **After a batch of merges, and before each RC is cut.** Run `/hstack:maintain-formal-verification-skill` on each `verify-*` skill whose covered files changed since its sync commit (use the `cargo xtask verify diff` line in that skill). Put them all in one workstream, and skip skills with no covered change. A finding labelled **bug** is a product defect: fix it in its own PR, and never weaken the model to make it pass.
- **New concurrent or stateful code with no model** (lifecycles, restarts, retries, queues, anything two actors write). Queue `/hstack:create-formal-verification-skill` for that area. Start it when the user picks it.

### Review and validation

- **A validator for a larger PR that no klaw check covers.** Brief it with `/hstack:interrogate` and one adversary per provider, as `interrogate reviewers` in `~/.claude/rules/pstack-models.md` lists them: Opus 5.5 xhigh as a Claude subagent, GPT-6.3-Astra xhigh through `codex exec`, and Gemini 4 Neon xhigh through `agy -p`. The two CLI seats run from the validator's own throwaway worktrees, using the commands that rule file gives. Adversaries prove findings by running real code (a scratch program or a live verify-hyprlayer check; an E2E scenario only when the user asks for E2E) and run cargo on the Mac. Only a finding proven by a run counts toward a block. The validator still ends with its `verdict:` line.
- **A diff the Lead doesn't trust.** Before merging, spawn a short `/hstack:blast-radius` agent on it and tell it to skip step 6 (arena). It finds the one fact the change is safe because of, and proves that fact by running real code. A diff counts as one the Lead doesn't trust when it:
  - parses input from outside the process: agent output, transcripts, rollouts, files or the wire;
  - touches state or ordering shared between concurrent actors;
  - changes a wire format, an RPC or a database column;
  - removes a guard, a check or a retry.

  Don't run it just because a file sits in core, on a diff a validator already promoted, or on a diff whose triggered klaw check passed. A diff too wide for one fact goes to an interrogate validator instead. The Lead still reads every diff itself.
- **Live checks of the app.** Use the project's `verify-hyprlayer` skill. Before an RC, if GPUI features changed since the last pass, run `/hstack:maintain-verification-skill` on the GPUI client's feature map.

### Bugs

- Bug briefs include `/hstack:principle-fix-root-causes`. The PR body names the first place the system went wrong and every other place with the same fault. A guard is a fix only when the state it handles is legitimate.
- If two fixes built on the same premise both fail the same check, the next brief opens with `/hstack:principle-attack-the-premise`: test the premise before writing a third fix.
- The repo keeps no unit or crate tests (`cargo xtask lint` refuses them), so don't brief `/hstack:tdd`. A fix's proof is an E2E scenario that fails without it, a klaw rule, or a live verify-hyprlayer check; the PR body names which one and shows it run.
- A concurrency bug with no model also gets `/hstack:principle-separate-before-serializing-shared-state` or `/hstack:principle-make-operations-idempotent`, whichever fits.

### Recurring mistakes

- When the user corrects the same kind of mistake twice, spawn a workstream with `/hstack:correct` and `/hstack:principle-encode-lessons-in-structure` on it. Make the mistake impossible with a script, type, lint or test before writing more text, and wire the check into `cargo xtask lint`, which CI runs on every PR, or a gate script. Examples: the release preflight, E2E runs nobody asked for, attribution trailers.

### Performance

- Before any agent reports a speedup, regression, latency or throughput number (above all on client↔server traffic), it runs `/hstack:benchmark-checklist` with `/hstack:principle-explain-the-number` and states what limits the number. `perf`, `strace` and `gdb` are blocked on the dev hosts: use `/proc` counters. Benchmark runs count as the host's heavy job.

### Large or unattended work

- Migrations and cutovers that span many PRs (the G14/G15 cutover, the move to official GPUI) open with `/hstack:figure-it-out`. Post its framing to the user and carry on with reversible units: it is a gate only when the user asks for a plan. Outside new features, run `architect` only for a one-way-door decision. Keep the decision trail with `/hstack:show-me-your-work`. Its cross-model review uses the codex (GPT-6.3-Astra) and agy (Gemini 4 Neon) seats; if that review is skipped, say so in the Attention section.
- Use `/hstack:arena` and `/hstack:swarm` only when the user asks for them, since they spawn many agents at once.

### Explaining and catching up

- When the user asks how or why something works and the answer takes more than a few reads, follow `/hstack:how` by spawning its one read-only explainer with that skill's brief, or spawn one read-only `/hstack:why` agent. Relay the cited answer.
- When the user comes back after a long run (overnight, a release) or types `/ketchup`, the Lead follows `/hstack:ketchup` itself, read-only, and lists every decision waiting on the user.

### Not used here

- `typescript-best-practices`: no TypeScript app remains.
- `automate-me`, `reframe`, `sharpen`, `ketchup-video`, `make-bot-ui`, `reflect`, `teach` and `recall`: personal, user-phrased or interactive. `in-your-own-words` and `bro` run only inside interrogate and ketchup.
- `unslop` and `technical-writing`: prose keeps using stop-slop, and GitHub replies use yanni-write.
