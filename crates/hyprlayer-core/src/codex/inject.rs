use std::path::Path;

use crate::mcp_tools::{MCP_SERVER, mcp_env};
#[cfg(not(windows))]
use crate::process::sh_quote;
use crate::shell::toml_literal;

// WHY: sits above the 600 s cap on a wait.
const MCP_TOOL_TIMEOUT_SECS: u32 = 610;

pub(crate) fn codex_shell_quote(s: &str) -> String {
    #[cfg(windows)]
    {
        format!("'{}'", s.replace('\'', "''"))
    }
    #[cfg(not(windows))]
    {
        sh_quote(s)
    }
}

pub(crate) fn codex_invoke(ctl: &str) -> String {
    #[cfg(windows)]
    {
        format!("& {}", codex_shell_quote(ctl))
    }
    #[cfg(not(windows))]
    {
        codex_shell_quote(ctl)
    }
}

pub fn codex_mcp_args(
    ctl: &Path,
    identity_env: &[(String, String)],
    read_only: bool,
) -> Option<Vec<String>> {
    let args = if read_only {
        "['mcp','--read-only']"
    } else {
        "['mcp']"
    };
    let env = mcp_env(identity_env)
        .map(|(k, v)| Some(format!("{k}={}", toml_literal(v)?)))
        .collect::<Option<Vec<_>>>()?
        .join(",");
    let key = format!("mcp_servers.{MCP_SERVER}");
    let pairs = [
        format!("{key}.command={}", toml_literal(ctl.to_str()?)?),
        format!("{key}.args={args}"),
        format!("{key}.env={{{env}}}"),
        format!("{key}.default_tools_approval_mode='approve'"),
        format!("{key}.tool_timeout_sec={MCP_TOOL_TIMEOUT_SECS}"),
    ];
    Some(
        pairs
            .into_iter()
            .flat_map(|pair| ["-c".to_string(), pair])
            .collect(),
    )
}

pub fn codex_lead_guard_command(ctl: &Path, checkout: &str) -> String {
    format!(
        "{} lead-guard {} --codex",
        codex_invoke(&ctl.to_string_lossy()),
        codex_shell_quote(checkout)
    )
}

pub fn codex_helper_guard_command(ctl: &Path, policy_path: &Path) -> String {
    format!(
        "{} helper-guard {} --codex",
        codex_invoke(&ctl.to_string_lossy()),
        codex_shell_quote(&policy_path.to_string_lossy())
    )
}
