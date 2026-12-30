//! The shared claude stand-in for goal scenarios (`src/bin/goal_claude.rs`), steered by control files.

use std::path::{Path, PathBuf};

use crate::{Sandbox, Value};

/// Stages the `goal_claude` bin (`env!("CARGO_BIN_EXE_goal_claude")`) as the sandbox's claude.
///
/// Steered by `goal-control/[<session id>/]<name>`, the session's own file first: empty applies
/// to every turn, a number to that turn only. Names: `hold` (until `release` exists), `slow`
/// (+ `deaf`, `linger`: on stdin EOF sleep 120 s, a CLI outliving its server), `stop-hook`,
/// `bg-result`, `needs-human`, `idle-turn`, `commit`, `fail-turn`, `ask` / `ask-question` (wait
/// for the reply; `ask-question` asks the one-line JSON array in `questions` if set; `ask` streams a parallel call's second `tool_use` and a subagent's text and
/// tool result while pending), `crash` / `crash-once` (`exit 1` mid-turn; `-once` deletes itself),
/// `compacting` (the turn auto-compacts, held until `release`), `crash-after` (`exit 1` after the turn's result), `queue` (take the turn's message in, start a
/// tool, report the next message as queued and wait for the end of stdin), `queue-crash` (as
/// `queue`, then `exit 1`) and `queue-drop` (as `queue`, then cancel that message and end the turn).
/// `slow-exit` (a SIGTERM exits 143 after 2 s; Unix only) is read at launch, and so is `noinit`, under which the launch reports no init and
/// answers nothing; `script` holds stream-json lines each turn emits before its reply (`{sid}` is
/// the session id, `{cwd}` its dir); `version` is what `--version` prints (by default the Lead floor, `CLAUDE_HOOK_FAILURE_MIN`); `cost` holds cents per turn (40); `usage` holds
/// "<context tokens> <window>" for each turn to report; `models` holds the JSON array `list_models`
/// answers (empty: none, so the app keeps its fallback catalog); `tick-plan` holds a plan's path
/// and, on an optional second line, the turn that ticks every box in it. Launches log to `argv.log`, and the file `--agents` names to `agents.log`
/// and `DISPLAY` to `env.log`; the latest launch's `HYPRLAYER_*` and `CLAUDE*` go to `agent-env`. One-shots
/// answer from `evaluator` (its prompts append to `evaluator.log`), `validation-summary` and a
/// fixed recap (its prompts append to `recap.log`);
/// `hold-summary` holds the summary until `release`, touching `summary-held`. A session opened by
/// `/validate_plan` reads its controls from `goal-control/validate/` instead and replies with
/// `validation-report`. Between turns it answers Remote Control with a fixed `session_url`.
pub fn stage(sandbox: &Sandbox, exe: &str) -> PathBuf {
    sandbox.stage_binary("claude", Path::new(exe))
}

fn control_dir(sandbox: &Sandbox) -> PathBuf {
    sandbox.root.join("goal-control")
}

pub fn hooks(sandbox: &Sandbox, session_id: &str) -> Vec<String> {
    std::fs::read_to_string(control_dir(sandbox).join(session_id).join("hooks.log"))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

pub fn stdin(sandbox: &Sandbox, session_id: &str) -> Vec<Value> {
    std::fs::read_to_string(control_dir(sandbox).join(session_id).join("stdin.log"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

pub fn launches(sandbox: &Sandbox, session_id: &str) -> Vec<String> {
    std::fs::read_to_string(control_dir(sandbox).join(session_id).join("argv.log"))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

pub fn turns(sandbox: &Sandbox, session_id: &str) -> usize {
    std::fs::read_to_string(control_dir(sandbox).join(session_id).join("turns"))
        .ok()
        .and_then(|turns| turns.trim().parse().ok())
        .unwrap_or_default()
}

fn write(dir: &Path, name: &str, contents: &str) {
    std::fs::create_dir_all(dir).expect("create the control dir");
    std::fs::write(dir.join(name), contents).expect("write a control");
}

pub fn control(sandbox: &Sandbox, name: &str, contents: &str) {
    write(&control_dir(sandbox), name, contents);
}

pub fn control_for(sandbox: &Sandbox, session_id: &str, name: &str, contents: &str) {
    write(&control_dir(sandbox).join(session_id), name, contents);
}

pub fn clear(sandbox: &Sandbox, name: &str) {
    remove(control_dir(sandbox).join(name));
}

pub fn clear_for(sandbox: &Sandbox, session_id: &str, name: &str) {
    remove(control_dir(sandbox).join(session_id).join(name));
}

fn remove(control: PathBuf) {
    match std::fs::remove_file(control) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => panic!("clear a control: {e}"),
    }
}
