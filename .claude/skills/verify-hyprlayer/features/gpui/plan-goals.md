# Plan and goals (GPUI)

Every capture here gets [the visual checklist](README.md#visual-checklist).

**Seeding.**
- **A tracking plan.** Write `PLAN` from `crates/hyprlayer-e2e/src/plans.rs` (status `active`, 4 phases, manual checks) into `<HHOME>/thoughts/repos/proj/shared/plans/` with `$C sh`. The parent dir must be `plans`.
- **A plan session.** `$C rpc $R start '{"ws":"<id>","input":"/implement_plan <abs plan .md>"}'`.
- **Stub controls.** In `<gc>` ([board-lead.md](board-lead.md)): `tick-plan` (`<plan path>\n<turn>`), `evaluator`, `validation-report`, `validation-summary`.

## Plan panel
- **Drive.** `click aside-view:plan`, then:
  - The phases: `plan-phase:<label>` folds one. `plan-check:<key>` ticks a box through `save_doc`. `plan-manual`, `plan-completed`, `plan-badge`.
  - The doc: `plan-open-doc` and `plan-show-in-chat`.
  - A draft: `plan-approve` and `plan-build-mode:once|until`.
  - Until: `plan-scope:all|range|one`, `plan-limit:<k>`, `plan-review`, `plan-approve-until`.
- **Pass.** `state.shell.aside.plan` has `{file, mode:"draft"|"tracking", status, phases[].rows[].state, progress, approve, buildMode, until}`. A tick shows in `get_doc`.
- **Visual.** "Approving…" dims while busy. Phases fold without the panel jumping.
- **Reach.** here. If Settings sets Implement to run in a terminal, Approve launches a PTY claude (shared).

## Goal sheet
- **Drive.** Open it with `composer:goal`, `plan-goal-action`, `plan-phase-goal:<label>` or `goal-aside-edit`.
  - Pages: `goal-nav:goal|phase:<n>|other|manual`.
  - The goal: `goal-condition` and `goal-work`, with limits `goal-limit:iterations|budget|time`.
  - Checks: `goal-check:<id>`, `goal-add`, `goal-remove:<id>`.
  - Where it runs: `goal-runin:this|new`, `goal-harness:<h>`, `goal-model:<id>`.
  - `goal-submit` starts it.
- **Pass.** The goal tab's `view` has `{mode, ready, page, checks, blocked, fields, runIn}`. Read it back with `$C rpc $R list_goals '{"workstream_id":"<id>","active_only":false}'`.
- **Visual.** It opens as a tab. A blocked submit says why, next to the button.
- **Reach.** here. `derive_goal` is deterministic.

## Goal aside and checks
- **Drive.**
  - Open: `click aside-view:goal`.
  - Controls: `goal-aside-pause|resume|stop|edit|extend|start-again`.
  - The history: `goal-timeline-row:<n>`, `goal-check-output:<i>` and `goal-check-tail-all:<i>`.
- **Pass.** `state.shell.aside.goal` has `{status, pill, controls, enabled, tiles, rows, checks:{failed, passed, notRun}}`. The aside opens on Goal by itself once per goal (`navigation/goal.rs`).
- **Reach.** here.

## Goal chip
- **Drive.** With a goal running, `click goal-chip`, then `goal-chip-pause|resume|stop|edit|extend`.
- **Pass.** `state.shell.controls.goal` has `{text, open, popover}`.
- **Visual.** A 288 px popover above the status bar.
- **Reach.** here.

## Goal finished card and handoff
- **Drive.** Once a goal ends:
  - The card: `goal-card-pause|resume|stop|edit|extend|start-again`, `goal-card-reply` and `goal-card-take-over`.
  - The handoff: `goal-handoff-validate|review|ship`, `goal-fix-until-met` and `goal-implement-until-validated`.
- **Pass.** `state.session.goalCard` has `{status, title, tone, buttons, enabled, handoff}`.
- **Reach.** here.

## Goal notice
- **Drive.** Launch under record, start a goal, then open another workstream so its session isn't visible. Let the goal meet, hit its limit or pause.
- **Pass.** `state.effects` gets a `notify` with "Goal met", "Goal stopped at its limit", "Goal failed: …" or "Goal needs you…".
- **Reach.** here.
