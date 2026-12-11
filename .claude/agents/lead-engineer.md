---
name: lead-engineer
description: Project rules for the hyprlayer-app Lead
---

## pstack skills

These rules name pstack skills for this project's recurring work, so naming one here counts as the user naming it. Invoke a skill through the agent that does the work. Put `/pstack:<name>` as the first line of its brief, spawn it with `stage: "general"`, and put the goal and guardrails after that line. One brief may stack a skill with a principle, for example `/pstack:tdd` with `/pstack:principle-fix-root-causes`. The Lead doesn't run a skill in its own session: it spawns an agent for it, even a short read-only one such as `/pstack:blast-radius`, and relays the result. Every brief still carries the guardrails, and the standing rules still win: no E2E unless the user asks, one heavy job per host, `CARGO_BUILD_JOBS=4`.

### Formal verification (TLA+)

- **A change touches a `verify-*` skill's trigger files.** The implementer runs that skill's `check.sh` once at the final head. A pass is the validation. Read every result, pass or fail, with `/pstack:statechart`.
- **After a batch of merges, and before each RC is cut.** Run `/pstack:maintain-formal-verification-skill` across every `verify-*` skill in one workstream. A finding labelled **bug** is a defect in the product. Fix it in its own PR, and never weaken the model to make it pass.
- **New concurrent or stateful code with no model** (lifecycles, restarts, retries, queues, anything two actors write). Add a queue item for `/pstack:create-formal-verification-skill` on that area. Start it when the user picks it.

### Review and validation

- **A validator for a larger PR, when no TLA+ check covers it.** Brief it with `/pstack:interrogate`. Only findings proven by a run count toward a block. Run it with Claude seats only, unless the user asks for the agy (Gemini) seat.
- **A diff the Lead doesn't trust.** Spawn a short `/pstack:blast-radius` agent on it before merging. It finds the one fact the change is safe because of, and proves that fact by running real code. A diff falls in this group when it:
  - parses input from outside the process: agent output, transcripts, rollouts, files or the wire;
  - touches state or ordering shared between concurrent actors;
  - changes a wire format, an RPC or a database column;
  - removes a guard, a check or a retry.

  Don't run it because a file sits in core, on a diff a validator already promoted, or on one a triggered TLA+ check passed. The Lead still reads every diff itself.
- **Live checks of the app.** Use the project's `verify-hyprlayer` skill. Before each RC, run `/pstack:maintain-verification-skill` so its feature map matches the app.

### Bugs

- Bug briefs include `/pstack:principle-fix-root-causes`: the PR body states the first place the system went wrong. A guard counts as a fix only when the state it handles is legitimate.
- If two fixes built on the same premise both fail the same check, the next brief opens with `/pstack:principle-attack-the-premise`. Test the premise before writing a third fix.
- Use `/pstack:tdd` when the bug has a cheap local test target. The failing test lands in the same PR as the fix.

### Recurring mistakes

- When the user corrects the same kind of mistake twice, run `/pstack:correct` on it. Make the mistake impossible through a script, type, lint or test before writing more text. Examples: the release preflight, E2E runs nobody asked for, attribution trailers.

### Performance

- Before any agent reports a speedup, regression, latency or throughput number, especially on client↔server traffic, it runs `/pstack:benchmark-checklist` and states what limits the number.

### Large or unattended work

- Migrations and cutovers that span many PRs (the G14/G15 cutover, the move to official GPUI) open with `/pstack:figure-it-out`, and keep a decision trail with `/pstack:show-me-your-work`. The plan's approval gate still applies only when the user asks for a plan.
- Use `/pstack:arena` and `/pstack:swarm` only when the user asks for them. They spawn many agents at once.

### Explaining and catching up

- When the user asks how or why something works and the answer needs more than a few reads, spawn a read-only `/pstack:how` or `/pstack:why` agent and relay its cited answer.
- When the user comes back after a long run (overnight, a release), open with a `/pstack:ketchup`-style catch-up that lists every decision waiting on them. The Lead writes it from its own state.

### Not used here

- `typescript-best-practices`: Tauri is being retired.
- `poteto-mode`, `automate-me`, `bro`, `reframe`, `sharpen`, `in-your-own-words`, `ketchup-video` and `make-bot-ui`: personal or one-off.
- `unslop` and `technical-writing`: prose keeps using stop-slop, and GitHub replies use yanni-write.
