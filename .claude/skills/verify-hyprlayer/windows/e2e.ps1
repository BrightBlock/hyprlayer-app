# The gpui E2E tier from $Root\src.bundle, with every home and temp variable inside $Root; audits the user's dirs before and after.
param([string]$Branch, [string]$Root = $PSScriptRoot,
  [string[]]$Tests = @("gpui_archive", "gpui_docs", "gpui_project_surfaces", "gpui_review", "gpui_skeleton", "gpui_workstreams", "gpui_worktree"))
$audit = "$env:USERPROFILE\thoughts", "$env:USERPROFILE\.claude", "$env:USERPROFILE\.claude.json", "$env:USERPROFILE\.codex", "$env:APPDATA\hyprlayer", "$env:USERPROFILE\hyprlayer", "$env:APPDATA\ai.brightblock.hyprlayer", "$env:LOCALAPPDATA\ai.brightblock.hyprlayer", "$env:USERPROFILE\.config\opencode"
function Snapshot($name) { $audit | % { if (Test-Path $_) { "$_ $((Get-Item -Force $_).LastWriteTimeUtc.ToString('o'))" } else { "$_ missing" } } | Set-Content "$Root\audit-$name.txt" }
Snapshot "before"
$real = $env:USERPROFILE; $since = (Get-Date).ToUniversalTime().ToString('o'); "since $since"
# zig can't open WinGet's link dir or Codex's bin from an SSH session (NTSTATUS 0xc00004bc).
$all = ([Environment]::GetEnvironmentVariable('Path','Machine') + ';' + [Environment]::GetEnvironmentVariable('Path','User')).Split(';')
$env:Path = (($all | ? { $_ -and (Test-Path $_) } | ? { try { [IO.Directory]::GetFiles($_) | Out-Null; $true } catch { $false } }) -join ';')
$env:ZIG = "$env:LOCALAPPDATA\mise\installs\zig\0.16.0\zig.exe"
$env:CARGO_HOME = "$env:USERPROFILE\.cargo"; $env:RUSTUP_HOME = "$env:USERPROFILE\.rustup"
$home_ = "$Root\home"
New-Item -ItemType Directory -Force "$home_\AppData\Roaming", "$home_\AppData\Local", "$Root\tmp", "$Root\zig-cache" | Out-Null
$env:USERPROFILE = $home_; $env:HOME = $home_
$env:APPDATA = "$home_\AppData\Roaming"; $env:LOCALAPPDATA = "$home_\AppData\Local"
$env:TEMP = "$Root\tmp"; $env:TMP = "$Root\tmp"
$env:ZIG_GLOBAL_CACHE_DIR = "$Root\zig-cache"; $env:CARGO_TARGET_DIR = "$Root\target"
"env USERPROFILE=$env:USERPROFILE HOME=$env:HOME APPDATA=$env:APPDATA LOCALAPPDATA=$env:LOCALAPPDATA TEMP=$env:TEMP TMP=$env:TMP"
if (-not (Test-Path "$Root\src")) { git clone -q "$Root\src.bundle" "$Root\src" }
Set-Location "$Root\src"; git checkout -q $Branch; git pull -q --ff-only "$Root\src.bundle" $Branch; "commit $(git rev-parse --short HEAD)"
cargo build -p hyprlayer-server --bin hyprlayer-server -p hyprlayer-desktop --bin hyprlayer-native -p hyprlayer-e2e --bin live_fixture 2>&1 | Select-Object -Last 3 | % { "$_" }
"build rc=$LASTEXITCODE"
$env:HYPRLAYER_E2E_SERVER_BIN = "$Root\target\debug\hyprlayer-server.exe"
cargo test -p hyprlayer-e2e --features gpui --no-fail-fast ($Tests | % { "--test", $_ }) 2>&1 | % { "$_" }
"gpui rc=$LASTEXITCODE"
# The checkout has CRLF goldens (core.autocrlf), the reports LF. .NET resolves relative paths against the process cwd, so stay absolute.
foreach ($t in $Tests) {
  $a = "$Root\target\e2e\$t\report.json"; $b = "$Root\src\crates\hyprlayer-e2e\golden\$t.json"
  if ((Test-Path $a) -and [IO.File]::ReadAllText($a).Replace("`r`n", "`n") -ceq [IO.File]::ReadAllText($b).Replace("`r`n", "`n")) { "$t matches golden" } else { "$t DIFFERS" }
}
Snapshot "after"
$env:USERPROFILE = $real
& "$PSScriptRoot\scan.ps1" -Since $since -Out "$Root\scan-after.txt"
Compare-Object (Get-Content "$Root\audit-before.txt") (Get-Content "$Root\audit-after.txt") | % { "AUDIT CHANGED: $($_.InputObject) $($_.SideIndicator)" }
"AUDIT DONE"
