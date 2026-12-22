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

// WHY: Windows PowerShell 5.1's ErrorActionPreference ignores a native command's exit, so a top-level
// statement that leaves `$?` false with a non-zero `$LASTEXITCODE` ends the script, as `set -e` does.
// Blocks and callees run as written; a statement whose successor reads `$LASTEXITCODE` or `$?` handles
// its own exit; the last one keeps PowerShell's own exit code; 5.1 sets -1 when a pipeline stops early.
const POWERSHELL_BLOCK: &str = r#"$ErrorActionPreference = 'Stop'
. (& {
  $s = '{source}'
  $e = $null
  $a = [Management.Automation.Language.Parser]::ParseInput($s, [ref]$null, [ref]$e)
  if ($e) { foreach ($x in $e) { [Console]::Error.WriteLine('line ' + $x.Extent.StartLineNumber + ': ' + $x.Message) }; exit 1 }
  $l = @($a.EndBlock.Statements)
  if (-not $l.Count -or $a.ParamBlock -or $a.BeginBlock -or $a.ProcessBlock -or $a.DynamicParamBlock) { return [scriptblock]::Create($s) }
  $reads = { param($t, $deep) $null -ne $t.Find({ param($n)
    if ($n -isnot [Management.Automation.Language.VariableExpressionAst] -or $n.VariablePath.UserPath -notmatch '^(\w+:)?(\?|lastexitcode)$') { return $false }
    for ($p = $n.Parent; $p -ne $t -and -not $deep; $p = $p.Parent) { if ($p -is [Management.Automation.Language.StatementBlockAst] -or $p -is [Management.Automation.Language.ScriptBlockAst]) { return $false } }
    $true }, $true) }
  $failed = if ($PSVersionTable.PSVersion.Major -lt 6) { ' -and $global:LASTEXITCODE -ne -1' } else { '' }
  $s = $s.Insert($l[-1].Extent.EndOffset, [char]10 + 'if (-not $?) { exit 1 }')
  for ($i = $l.Count - 2; $i -ge 0; $i--) {
    $n = $l[$i + 1]
    $at = ''
    if (-not (& $reads $l[$i] $true) -and -not (& $reads $n $false)) { $at = 'if (-not $? -and $global:LASTEXITCODE' + $failed + ') { exit $global:LASTEXITCODE }; ' }
    if (-not (& $reads $n $true)) { $at += '$global:LASTEXITCODE = 0; ' }
    $s = $s.Insert($n.Extent.StartOffset, $at)
  }
  if (-not (& $reads $l[0] $true)) { $s = $s.Insert($l[0].Extent.StartOffset, '$global:LASTEXITCODE = 0; ') }
  [scriptblock]::Create($s)
})"#;

fn powershell_block(commands: &str) -> String {
    let quoted: String = commands
        .chars()
        .flat_map(|c| {
            let quote = matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}');
            std::iter::repeat_n(c, if quote { 2 } else { 1 })
        })
        .collect();
    POWERSHELL_BLOCK.replace("{source}", &quoted)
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
