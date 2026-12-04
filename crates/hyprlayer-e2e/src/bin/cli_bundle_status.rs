//! Supplies a sandboxed bundle status when the released Windows CLI uses Known Folders.

use std::path::PathBuf;
use std::process::{Command, ExitCode};

use serde_json::json;

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args == ["ai", "status", "--json"] {
        let version = std::env::var("HYPRLAYER_E2E_CLI_VERSION").expect("sandbox CLI version");
        let roaming = std::env::var_os("APPDATA").expect("sandbox AppData");
        let store = PathBuf::from(roaming).join("hyprlayer").join("agents");
        let bundle = store.join(&version);
        println!(
            "{}",
            json!({
                "agentTool": "Claude + Codex",
                "installed": true,
                "location": store,
                "assetsVersion": version,
                "binaryVersion": version,
                "platforms": [
                    { "id": "claude", "name": "Claude Code", "installed": true, "location": bundle.join("claude") },
                    { "id": "codex", "name": "Codex", "installed": true, "location": bundle.join("codex") },
                ]
            })
        );
        return ExitCode::SUCCESS;
    }
    let cli = std::env::var_os("HYPRLAYER_E2E_REAL_CLI").expect("sandbox CLI path");
    let status = Command::new(cli).args(args).status().expect("run the CLI");
    ExitCode::from(status.code().unwrap_or(1) as u8)
}
