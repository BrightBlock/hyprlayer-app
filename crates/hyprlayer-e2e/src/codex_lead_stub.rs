//! The codex app-server stand-in for Lead scenarios (`src/bin/codex_lead.rs`), which holds codex's
//! side of a guarded launch: it reports the injected hook, trusts it only by the hash it gave, and
//! reports the sandbox its argv asked for.

use std::path::{Path, PathBuf};

use crate::Sandbox;

/// Stages the `codex_lead` bin (`env!("CARGO_BIN_EXE_codex_lead")`) as the sandbox's codex.
///
/// Logs under `agent-control/<session id>/`: `launches.jsonl` (each launch's `argv`, `CODEX_HOME`,
/// `TMPDIR` and the entries of that home), `env` (`HYPRLAYER_*`) and `requests.log`. Every turn
/// replies "codex lead heard turn <n>". While `codex-control/distrust` exists it never trusts a hook.
pub fn stage(sandbox: &Sandbox, exe: &str) -> PathBuf {
    sandbox.stage_binary("codex", Path::new(exe))
}

pub fn distrust_hooks(sandbox: &Sandbox) {
    let dir = sandbox.root.join("codex-control");
    std::fs::create_dir_all(&dir).expect("create the control dir");
    std::fs::write(dir.join("distrust"), "").expect("write a control");
}
