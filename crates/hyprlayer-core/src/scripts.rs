pub use hyprlayer_models::script::ScriptKind;

pub const ENV_PORT: &str = "HL_PORT";
pub const ENV_WORKTREE: &str = "HL_WORKTREE_PATH";
pub const ENV_BRANCH: &str = "HL_BRANCH";
pub const ENV_PROJECT: &str = "HL_PROJECT_PATH";
pub const ENV_SLUG: &str = "HL_SLUG";

pub fn build_block(commands: &str) -> String {
    if cfg!(windows) {
        powershell_block(commands)
    } else {
        format!("set -e\n{commands}")
    }
}

// WHY: Windows PowerShell 5.1's ErrorActionPreference ignores a native command's exit, so this parses
// the script and fails it after any statement whose native command exits non-zero, as `set -e` does.
// A statement the next one follows by reading `$LASTEXITCODE` or `$?` is left to handle its own exit.
const POWERSHELL_BLOCK: &str = r#"$ErrorActionPreference = 'Stop'
. (& {
  $source = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{source}'))
  $errors = $null
  $ast = [Management.Automation.Language.Parser]::ParseInput($source, [ref]$null, [ref]$errors)
  if ($errors) {
    foreach ($e in $errors) { [Console]::Error.WriteLine('line ' + $e.Extent.StartLineNumber + ': ' + $e.Message) }
    exit 1
  }
  $reads = { param($s) $null -ne $s.Find({ param($a) $a -is [Management.Automation.Language.VariableExpressionAst] -and $a.VariablePath.UserPath -match '^(\w+:)?(\?|lastexitcode)$' }, $true) }
  $blocks = $ast.FindAll({ param($a) $a -is [Management.Automation.Language.StatementBlockAst] -or $a -is [Management.Automation.Language.NamedBlockAst] }, $true)
  $edits = foreach ($block in $blocks) {
    $list = @($block.Statements)
    for ($i = 0; $i -lt $list.Count; $i++) {
      $s = $list[$i]
      if ($s -isnot [Management.Automation.Language.PipelineBaseAst] -or (& $reads $s)) { continue }
      [pscustomobject]@{ At = $s.Extent.StartOffset; Text = '$global:LASTEXITCODE = 0; ' }
      if ($i + 1 -lt $list.Count -and (& $reads $list[$i + 1])) { continue }
      $failed = if ($s.GetType().Name -eq 'PipelineChainAst') { '-not $? -and $global:LASTEXITCODE' } else { '$global:LASTEXITCODE' }
      [pscustomobject]@{ At = $s.Extent.EndOffset; Text = '; if (' + $failed + ') { exit $global:LASTEXITCODE }' }
    }
  }
  foreach ($edit in @($edits | Sort-Object At -Descending)) { $source = $source.Insert($edit.At, $edit.Text) }
  [scriptblock]::Create($source)
})"#;

fn powershell_block(commands: &str) -> String {
    use base64::Engine as _;
    POWERSHELL_BLOCK.replace(
        "{source}",
        &base64::engine::general_purpose::STANDARD.encode(commands),
    )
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
