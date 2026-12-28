//! The codex app-server stand-in for Lead scenarios (`src/bin/codex_lead.rs`), which holds codex's
//! side of a guarded launch: it reports the injected hook, trusts it only by the hash it gave, and
//! reports the sandbox its argv asked for.

use std::path::{Path, PathBuf};

use crate::agent_stub::lines;
use crate::{Sandbox, Value};

/// Stages the `codex_lead` bin (`env!("CARGO_BIN_EXE_codex_lead")`) as the sandbox's codex.
///
/// Logs under `agent-control/<session id>/`: `launches.jsonl` (each launch's `argv`, `CODEX_HOME`,
/// `TMPDIR` and the entries of that home), `env` (`HYPRLAYER_*`) and `requests.log`. Every turn
/// replies "codex lead heard turn <n>". While `codex-control/distrust` exists it never trusts a hook.
/// `codex-control/rewind` holds what follows a rewind: `a turn starts after`, `a silent turn goes on`,
/// `refused in a silent turn`, or `the turn goes on`.
pub fn stage(sandbox: &Sandbox, exe: &str) -> PathBuf {
    sandbox.stage_binary("codex", Path::new(exe))
}

pub fn distrust_hooks(sandbox: &Sandbox) {
    set_control(sandbox, "distrust");
}

pub fn expire_sign_in(sandbox: &Sandbox) {
    set_control(sandbox, "expired");
}

pub fn logins(sandbox: &Sandbox) -> Vec<Value> {
    lines(&sandbox.root.join("codex-control").join("logins.jsonl"))
        .iter()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

pub fn clear_control(sandbox: &Sandbox, name: &str) {
    std::fs::remove_file(sandbox.root.join("codex-control").join(name)).expect("clear a control");
}

pub fn set_control(sandbox: &Sandbox, name: &str) {
    write_control(sandbox, name, "");
}

pub fn write_control(sandbox: &Sandbox, name: &str, contents: &str) {
    let dir = sandbox.root.join("codex-control");
    std::fs::create_dir_all(&dir).expect("create the control dir");
    std::fs::write(dir.join(name), contents).expect("write a control");
}
