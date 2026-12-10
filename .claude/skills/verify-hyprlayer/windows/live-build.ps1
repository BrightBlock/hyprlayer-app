# The live check's release exes with the drive bridge, built here from $Root\src.bundle into $Root: a build for
# Windows made off Windows has no fxc, so gpui's shaders compile only on this box.
param([string]$Branch, [string]$Root = $PSScriptRoot)
# zig can't open WinGet's link dir or Codex's bin from an SSH session (NTSTATUS 0xc00004bc).
$all = ([Environment]::GetEnvironmentVariable('Path','Machine') + ';' + [Environment]::GetEnvironmentVariable('Path','User')).Split(';')
$env:Path = (($all | ? { $_ -and (Test-Path $_) } | ? { try { [IO.Directory]::GetFiles($_) | Out-Null; $true } catch { $false } }) -join ';')
$env:ZIG = "$env:LOCALAPPDATA\mise\installs\zig\0.16.0\zig.exe"
$env:CARGO_TARGET_DIR = "$Root\target"
if (-not (Test-Path "$Root\src")) { git clone -q "$Root\src.bundle" "$Root\src" }
Set-Location "$Root\src"; git checkout -q $Branch; git pull -q --ff-only "$Root\src.bundle" $Branch; "commit $(git rev-parse --short HEAD)"
rustup toolchain install --no-self-update | Out-Null
cargo build --locked --release -p hyprlayer-desktop --features hyprlayer-desktop/drive-bridge -p hyprlayer-server `
  -p hyprlayer-e2e --bin hyprlayer-native --bin hyprlayer-server --bin goal_claude 2>&1 | Select-Object -Last 3 | % { "$_" }
"build rc=$LASTEXITCODE"
if ($LASTEXITCODE) { exit 1 }
'hyprlayer-native', 'hyprlayer-server', 'goal_claude' | % { Copy-Item "$Root\target\release\$_.exe" $Root }
