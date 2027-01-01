# RFC 0001: Review of the 2026-12-17 draft

This is the record of the review of [RFC 0001](0001-workflow-plugins.md)'s first draft. Section names, phases, question numbers and pstack counts in it refer to that draft, and it says "step" where the RFC now says "stage". Two outside reviews, by Codex and Antigravity, first blocked the 2026-12-29 revision. Their points went in, and both then approved it. The outcome is in the RFC under [What changed on 2026-12-29](0001-workflow-plugins.md#what-changed-on-2026-12-29).

The revision overrides these outcomes:

- "Strictest wins" and "a restriction must leave a way through" are gone. The strongest layer that writes a key decides it, and a rule such as "never force-push" is an added instruction.
- "Assigned read-only verifier" is now "assigned verifier". Read-only is the plugin's choice.
- "New Phase 1" and "phases reordered" put gates first. Gates are now Phase 4. Hyprlayer's own merge buttons may wait for reviews from Phase 2, if the owner agrees.
- "Instruction changes re-consent" now covers every update: each one is a new yes, also when only the instructions changed.
- Question 7, on naming a plugin's skills, is answered: yes.

The draft was reviewed by three seats, run two at a time. Each finding below is marked **accepted** (the brief changed), **rejected** (with the reason), or **open** (moved to Open questions).

## Advisor: Claude Fable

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

## Adversary 1: Antigravity (Gemini 4 Neon)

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

## Adversary 2: Codex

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

## Rejected or left open

No finding was rejected outright. Three became open questions rather than decisions, because they are product calls: how hard the merge gate should be (Open question 1), whether plugins may ship MCP servers (6), and whether activating a plugin counts as naming its skills (7). Codex's suggestion of an exclusive publishing service that holds all forge credentials is Open question 1's option (b), not the leaning.
