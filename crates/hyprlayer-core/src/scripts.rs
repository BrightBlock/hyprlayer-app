use std::path::Path;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;

pub use hyprlayer_models::script::ScriptKind;

use crate::error::{CoreError, Result};
use crate::process::Exec;
use crate::process::login_shell::LoginCommand;
use crate::runtime::terminals::login_command;

pub const ENV_PORT: &str = "HL_PORT";
pub const ENV_WORKTREE: &str = "HL_WORKTREE_PATH";
pub const ENV_BRANCH: &str = "HL_BRANCH";
pub const ENV_PROJECT: &str = "HL_PROJECT_PATH";
pub const ENV_SLUG: &str = "HL_SLUG";

pub fn build_block(commands: &str) -> String {
    if cfg!(windows) {
        format!("$ErrorActionPreference = 'Stop'\n{commands}")
    } else {
        format!("set -e\n{commands}")
    }
}

pub async fn script_block(commands: &str, cwd: &Path, env: &[(String, String)]) -> String {
    let block = build_block(commands);
    if !cfg!(windows) {
        return block;
    }
    checked_block(&block, cwd, env)
        .await
        .inspect_err(|e| tracing::warn!("running the script without native-failure checks: {e}"))
        .unwrap_or(block)
}

// WHY: ErrorActionPreference ignores a native's exit, so a failed top-level native pipeline exits with its
// code unless the next statement reads `$?` or `$LASTEXITCODE`. A separate parse places the checks so the
// script runs unwrapped and its last statement exits as before; 5.1 sets -1 when a pipeline stops a native.
const POWERSHELL_CHECKS: &str = r#"$ErrorActionPreference = 'Stop'
$ProgressPreference = $WarningPreference = 'SilentlyContinue'
$s = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String([Console]::In.ReadToEnd()))
$e = $null
$a = [Management.Automation.Language.Parser]::ParseInput($s, [ref]$null, [ref]$e)
if (-not $e) {
  $l = @($a.EndBlock.Statements)
  $defined = @($a.FindAll({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] }, $true) | ForEach-Object Name)
  $native = { param($c) $c -is [Management.Automation.Language.CommandAst] -and ($n = $c.GetCommandName()) -and $n -notin $defined -and (Get-Command $n -ErrorAction Ignore | Select-Object -First 1).CommandType -eq 'Application' }
  $mentions = { param($t) $null -ne $t.Find({ param($n) $n -is [Management.Automation.Language.VariableExpressionAst] -and $n.VariablePath.UserPath -match '^(\w+:)?(\?|lastexitcode)$' }, $true) }
  for ($i = $l.Count - 2; $i -ge 0; $i--) {
    $p = $l[$i]
    if ($p -is [Management.Automation.Language.AssignmentStatementAst]) { $p = $p.Right }
    if ($p -isnot [Management.Automation.Language.PipelineAst] -or $p.Background -or (& $mentions $l[$i + 1])) { continue }
    $els = @($p.PipelineElements)
    if (-not @($els | Where-Object { & $native $_ }).Count) { continue }
    $stoppable = $PSVersionTable.PSVersion.Major -lt 6 -and @($els | Select-Object -SkipLast 1 | Where-Object { & $native $_ }).Count
    $s = $s.Insert($l[$i + 1].Extent.StartOffset, 'if (-not $? -and $LASTEXITCODE' + $(if ($stoppable) { ' -and $LASTEXITCODE -ne -1' }) + ') { exit $LASTEXITCODE }; ')
  }
}
[Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($s))"#;

const CHECKS_TIMEOUT: Duration = Duration::from_secs(30);

async fn checked_block(block: &str, cwd: &Path, env: &[(String, String)]) -> Result<String> {
    let LoginCommand { program, args } = login_command(POWERSHELL_CHECKS);
    let out = Exec::new(&program)
        .args(args)
        .cwd(cwd)
        .envs(env.iter().cloned())
        .stdin(B64.encode(block))
        .timeout(CHECKS_TIMEOUT)
        .run()
        .await?;
    let line = out
        .stdout
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or_default();
    B64.decode(line.trim())
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .filter(|checked| fits(&program, checked))
        .ok_or_else(|| {
            CoreError::Io(std::io::Error::other(
                "no checked script fits a command line",
            ))
        })
}

// WHY: CreateProcess caps a command line at 32,767 UTF-16 units, and a `"` or `\` may gain an escape.
fn fits(program: &Path, block: &str) -> bool {
    let escapes = block.chars().filter(|c| matches!(c, '"' | '\\')).count();
    program.as_os_str().len() + block.encode_utf16().count() + escapes + 64 < 32_767
}

pub fn free_port() -> std::io::Result<u16> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    Ok(listener.local_addr()?.port())
}

pub fn detect_port(line: &str) -> Option<u16> {
    const HOSTS: [&str; 5] = ["localhost", "127.0.0.1", "0.0.0.0", "[::1]", "[::]"];
    for host in HOSTS {
        let needle = format!("{host}:");
        let mut from = 0;
        while let Some(rel) = line[from..].find(&needle) {
            let start = from + rel + needle.len();
            let digits: String = line[start..]
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if let Ok(port) = digits.parse::<u16>()
                && port != 0
            {
                return Some(port);
            }
            from = start.max(from + 1);
            if from >= line.len() {
                break;
            }
        }
    }
    None
}
