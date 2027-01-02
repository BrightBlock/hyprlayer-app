# Formal verification uses klaw, never TLA+

Models of this repo's concurrent protocols are Rust modules in `crates/hyprlayer-verify`, checked by klaw. This overrides any
skill that names another tool: where `/hstack:create-formal-verification-skill` or `/hstack:maintain-formal-verification-skill`
says TLA+, TLC, a spec, a `.cfg` file or `/statechart`, do what this page says. Add no `.tla` or `.cfg` file and no Java.

## A new model

1. Write `crates/hyprlayer-verify/src/models/<area>.rs`, or `<area>/<model>.rs` when an area has several. Implement `Model`
   from `src/check.rs`; `goal_runners.rs` is the pattern. One `Action` is one indivisible step in the code.
2. Give each `Rule` its meaning in one plain sentence, and `say` and `scene` the user's words: they print the path to a broken rule.
3. List the configs in `checks()` and add the area to `AREAS` in `src/models/mod.rs`. Give it a section in `affected.toml`
   with the code it describes.
4. Add `.claude/skills/verify-<area>/` with `SKILL.md`, `check.sh` and `expected.txt`, like `verify-goal-runners`. `SKILL.md`
   names the code each action stands for, the bounds, and the commit the model was last confirmed against.
5. Plant a bug for each rule, see that rule fail, and undo it. A rule that cannot fail is not a check.
6. If it is slow, drop values nothing reads again in `without_dead_values`, prove it with `--audit`, and leave the bounds alone.
   Plant the bugs with and without `--every-value`: the audit of a correct model can miss a dropped value that a bug would need.

## When you change code a model describes

`crates/hyprlayer-verify/affected.toml` lists each area's code. A model never sees the code, so a pass after a code change says
nothing until somebody has compared the two.

1. Run `cargo xtask verify affected`. It checks the areas the branch reaches and names those whose model did not change.
2. Read the diff of each against its `SKILL.md`. If the code no longer does what an action says, change the model.
3. If the model still matches, say why in the commit message: `Model-Reviewed: merge-line, native-chat: only changes what is shown`.
   `cargo xtask lint` fails until the last commit that changes the code, or a later one, has that line. Never write it unread.

## Boundaries

- A model checks the design. It never calls the server's code, a database, files or the network: the E2E scenarios do that.
- When a rule fails, walk its path through the code before you change anything. Fix the model if the code cannot take a step.
  If it can, it is a product bug: report it, and never weaken the rule or the model to make it pass.
