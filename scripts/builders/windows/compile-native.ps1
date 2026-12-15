# Runs on the Windows build host, driven over ssh by `cargo xtask build windows` (xtask/src/windows.rs): compiles
# the GPUI desktop and hyprlayer-server in release from the source tarball beside it, as scripts/desktop/compile.sh
# does in the Linux builder, and leaves both exes in out\. A native build lets gpui's build script compile the HLSL with fxc.exe, as upstream does.
param([string]$Features = 'packaged', [switch]$NoFeatures, [string]$Jobs = '')
$ProgressPreference = 'SilentlyContinue'

$work = $PSScriptRoot
$src = Join-Path $work 'src'
$out = Join-Path $work 'out'
$triple = 'x86_64-pc-windows-msvc'
# $work is this run's own dir; the target dir is shared, so it stays warm across releases.
$env:CARGO_TARGET_DIR = Join-Path $env:USERPROFILE '.cache\hl-run\release-target'
if ($NoFeatures) { $Features = '' }
if ($Jobs) { $env:CARGO_BUILD_JOBS = $Jobs }

function Step($msg) { Write-Host "==> $msg" }
$pidFile = Join-Path $work 'build.pid'
function Die($msg) { Write-Host "error: $msg"; Remove-Item $pidFile -ErrorAction SilentlyContinue; exit 1 }
function Check($what) { if ($LASTEXITCODE) { Die "$what failed (exit $LASTEXITCODE)" } }
# A terminating error (a cmdlet's -ErrorAction Stop) ends the run through Die too, so no pid file outlives it.
trap { Die "$_" }

# An ssh client that goes away leaves this process running, waiting for the lock or building:
# xtask kills the tree by this pid.
Set-Content $pidFile $PID

# One build at a time in the target dir; the handle closes when this process exits.
New-Item -ItemType Directory -Force $env:CARGO_TARGET_DIR | Out-Null
$lockPath = Join-Path $env:CARGO_TARGET_DIR '.hyprlayer-build.lock'
$lock = $null
while (-not $lock) {
  try { $lock = [IO.File]::Open($lockPath, 'OpenOrCreate', 'ReadWrite', 'None') }
  catch { Step "Waiting for another build in the target dir (this run is pid $PID)"; Start-Sleep 15 }
}

Step 'Extracting the source tarball'
if (Test-Path $src) { Remove-Item -Recurse -Force $src }
if (Test-Path $out) { Remove-Item -Recurse -Force $out }
New-Item -ItemType Directory $src, $out -ErrorAction Stop | Out-Null
# -m stamps every file now: cargo judges workspace crates by mtime, and the tarball's commit times could
# pass a build of another tree off as current.
tar -xmzf (Join-Path $work 'hyprlayer-src.tgz') -C $src; Check 'tar'
Set-Location $src

# rustup installs the toolchain rust-toolchain.toml pins, when there is one.
if (Test-Path 'rust-toolchain.toml') { rustup toolchain install --no-self-update; Check 'rustup toolchain install' }
if (-not ((rustup target list --installed) -contains $triple)) { rustup target add $triple; Check 'rustup target add' }
Step "rustc: $(rustc -V)"

# mise.toml's Zig first on PATH, and vendor\zig-pkg in its package cache, as scripts/zig.sh does on Unix.
$pin = (Select-String -Path mise.toml -Pattern '^zig = "(.*)"').Matches[0].Groups[1].Value
$mise = (Get-Command mise -ErrorAction SilentlyContinue).Source
if (-not $mise) { $mise = "$env:LOCALAPPDATA\Microsoft\WinGet\Links\mise.exe" }
$zigDir = if ($env:ZIG) { Split-Path $env:ZIG } else { (& $mise where "zig@$pin" 2>$null) }
if (-not $zigDir -or -not (Test-Path (Join-Path $zigDir 'zig.exe'))) {
  Die "Zig $pin (mise.toml's pin) is not installed: run ``mise install zig@$pin`` on this host, or set ZIG"
}
# Zig fails to spawn from an ssh session when PATH holds a dir it cannot open (WinGet's links, Codex's bin).
$env:PATH = (@($zigDir) + ($env:PATH.Split(';') | Where-Object {
  $_ -and (Test-Path $_) -and $(try { [IO.Directory]::GetFiles($_) | Out-Null; $true } catch { $false })
})) -join ';'
$zigVersion = zig version
if ($zigVersion -ne $pin) { Die "zig on PATH is $zigVersion, not $pin" }
$cache = ((zig env | Select-String '\.global_cache_dir = "(.*)"').Matches[0].Groups[1].Value) -replace '\\\\', '\'
New-Item -ItemType Directory -Force "$cache\p" | Out-Null
Get-ChildItem vendor\zig-pkg\*.tar.gz | Where-Object { -not (Test-Path "$cache\p\$($_.Name)") } |
  Copy-Item -Destination "$cache\p"
Step "zig: $zigVersion"

Step "Compiling the desktop (features: $(if ($Features) { $Features } else { 'none' })) and hyprlayer-server for $triple"
$started = Get-Date
# compile.sh's two builds, kept in step with it. PowerShell 5.1 drops an empty argument to a native command,
# so no features means no --features flag.
$env:RUSTFLAGS = "$env:RUSTFLAGS -C target-feature=+crt-static".Trim()
# Set, it would make gpui-pre-d3d11 copy shader objects from that dir instead of running fxc.
Remove-Item Env:GPUI_SHADERS_DIR -ErrorAction SilentlyContinue
$desktop = @('build', '--release', '--locked', '--target', $triple, '-p', 'hyprlayer-desktop')
if ($Features) { $desktop += '--features', $Features }
# Cargo's JSON names the OUT_DIR each build script ran with for this build, so the shader check below reads
# the dir linked into this exe: the target dir holds one per gpui-pre-d3d11 build it has seen.
$messages = cargo @desktop --message-format=json-render-diagnostics; Check 'cargo build -p hyprlayer-desktop'
cargo build --release --locked --target $triple -p hyprlayer-server; Check 'cargo build -p hyprlayer-server'
Step ("Compiled in {0:N0}s" -f ((Get-Date) - $started).TotalSeconds)

# The shipped shaders must be fxc's. gpui-pre-d3d11 writes its .cso files into OUT_DIR, and fxc's are DXBC
# containers, where a debug build's placeholders are empty.
$shaders = @($messages | Where-Object { $_ -match '"reason":"build-script-executed"' } | ConvertFrom-Json |
  Where-Object { $_.package_id -match '[#/]gpui-pre-d3d11[@#]' } | ForEach-Object out_dir | Select-Object -Unique)
if ($shaders.Count -ne 1) { Die "cargo reported $($shaders.Count) gpui-pre-d3d11 build script runs, not 1: $($shaders -join ', ')" }
$shaders = $shaders[0]
$cso = @(Get-ChildItem "$shaders\*.cso")
$notDxbc = $cso | Where-Object { [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($_.FullName), 0, [Math]::Min(4, $_.Length)) -ne 'DXBC' }
if ($cso.Count -lt 16 -or $notDxbc) { Die "gpui-pre-d3d11's shaders in $shaders are not 16 fxc objects: $($notDxbc.Name -join ', ')" }
$fxc = (Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\fxc.exe" | Sort-Object { [version]$_.Directory.Parent.Name } | Select-Object -Last 1)
Step "fxc: $($cso.Count) DXBC shader objects in $shaders, from $($fxc.FullName) $($fxc.VersionInfo.FileVersion)"

$bin = "$env:CARGO_TARGET_DIR\$triple\release"
Copy-Item "$bin\hyprlayer-native.exe", "$bin\hyprlayer-server.exe" $out -ErrorAction Stop
Get-ChildItem $out | ForEach-Object { "SHA256 $((Get-FileHash $_.FullName).Hash.ToLower()) $($_.Name)" }
Remove-Item $pidFile
