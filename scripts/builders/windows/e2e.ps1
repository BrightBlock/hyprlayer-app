# Runs on the Windows test host, driven over ssh by `cargo xtask e2e full` and `cargo xtask gate` (xtask/src/windows.rs):
# the E2E legs from the working-tree tarball in $Run, in a source tree, target dir and home kept per checkout in $Work.
# Exits 0 when every leg passed, 4 when a user -E filter matched no test anywhere, 75 when another heavy job holds the host,
# 76 when the disk has less than $MinFreeGB free after pruning.
param([Parameter(Mandatory)][string]$Work, [Parameter(Mandatory)][string]$Run,
  [Parameter(Mandatory)][string]$LegsB64, [switch]$Filtered,
  [Parameter(Mandatory)][int]$MaxAgeDays, [Parameter(Mandatory)][int]$MinFreeGB,
  [ValidateSet('on', 'list', 'off')][string]$Sweep = 'on')
$ProgressPreference = 'SilentlyContinue'

function Step($msg) { Write-Host "==> $msg" }
function Die($msg, $code = 1) { Write-Host "error: $msg"; exit $code }
function Check($what) { if ($LASTEXITCODE) { Die "$what failed (exit $LASTEXITCODE)" } }
trap { Die "$_" }

# An ssh client that goes away leaves this process running, so xtask kills it by the run dir in its command line. The
# kill-on-close job takes everything it started along, processes whose own parent has already exited included.
Add-Type -Namespace Hl -Name Job -MemberDefinition @'
[DllImport("kernel32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr CreateJobObjectW(IntPtr security, string name);
[DllImport("kernel32.dll")] public static extern bool SetInformationJobObject(IntPtr job, int kind, byte[] info, int size);
[DllImport("kernel32.dll")] public static extern bool AssignProcessToJobObject(IntPtr job, IntPtr process);
[DllImport("kernel32.dll")] public static extern IntPtr GetCurrentProcess();
'@
# JOBOBJECT_EXTENDED_LIMIT_INFORMATION (class 9, 144 bytes on x64): LimitFlags at 16, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE.
$limits = New-Object byte[] 144
[BitConverter]::GetBytes([uint32]0x2000).CopyTo($limits, 16)
$job = [Hl.Job]::CreateJobObjectW([IntPtr]::Zero, $null)
if (-not ([Hl.Job]::SetInformationJobObject($job, 9, $limits, $limits.Length) -and
    [Hl.Job]::AssignProcessToJobObject($job, [Hl.Job]::GetCurrentProcess()))) { Die 'could not put the run in a job object' }

# The lock file the gate takes on the Unix hosts (xtask/src/gate.rs lock_path): one heavy job per host.
$cacheDir = Join-Path $env:USERPROFILE '.cache'
New-Item -ItemType Directory -Force $cacheDir | Out-Null
$lockPath = Join-Path $cacheDir 'hyprlayer-release-gate.lock'
try { $lock = [IO.File]::Open($lockPath, 'OpenOrCreate', 'ReadWrite', 'Read') }
catch { Die "another release gate or full E2E run holds $lockPath on this host ($(Get-Content $lockPath -ErrorAction SilentlyContinue)): wait for it, then re-run" 75 }
$lock.SetLength(0)
$holder = [Text.Encoding]::UTF8.GetBytes("pid $PID, since $((Get-Date).ToUniversalTime().ToString('o')), in $Work`n")
$lock.Write($holder, 0, $holder.Length); $lock.Flush()

if ($Sweep -eq 'off') { Step 'HYPRLAYER_SWEEP is off, so nothing is pruned' } else {
  Step 'Pruning the E2E dirs of archived worktrees and idle ones'
  try {
    & (Join-Path $Run 'prune-e2e.ps1') -Root (Split-Path $Work) -ArchivedFile (Join-Path $Run 'archived.txt') `
      -MaxAgeDays $MaxAgeDays -Current (Split-Path -Leaf $Work) -List:($Sweep -eq 'list')
    if ($LASTEXITCODE) { Step "prune exited $($LASTEXITCODE), going on" }
  } catch { Step "prune failed: $_ (going on)" }
}
$drive = (Split-Path -Qualifier $Work).TrimEnd(':')
$free = (Get-PSDrive $drive).Free
if ($free -lt [int64]$MinFreeGB * 1GB) {
  Die ("{0}: has {1:N1} GB free, under the {2} GB a run needs: remove what else fills it, list the E2E dirs with ``cargo xtask e2e prune-windows --list``, or lower HYPRLAYER_E2E_WINDOWS_MIN_FREE_GB" -f $drive, ($free / 1GB), $MinFreeGB) 76
}
Step ("{0}: has {1:N1} GB free" -f $drive, ($free / 1GB))

$src = Join-Path $Work 'src'
$incoming = Join-Path $Run 'src'
New-Item -ItemType Directory -Force $src, $incoming | Out-Null
Step 'Extracting the working tree'
# Without -m: the files keep their mtimes from the Mac, so cargo rebuilds only what changed since the last run.
tar -xzf (Join-Path $Run 'tree.tgz') -C $incoming; Check 'tar'
# Copies only files whose size or time differ, and drops what the tree no longer has.
robocopy $incoming $src /MIR /NFL /NDL /NJH /NJS /NP | Out-Null
if ($LASTEXITCODE -ge 8) { Die "robocopy failed (exit $LASTEXITCODE)" }
Remove-Item -Recurse -Force $incoming
Set-Location $src

if (Test-Path 'rust-toolchain.toml') { rustup toolchain install --no-self-update; Check 'rustup toolchain install' }
Step "rustc: $(rustc -V)"
$nextest = cargo nextest --version 2>$null | Select-Object -First 1
if (-not $nextest) { Die 'cargo-nextest is not installed on this host: run `cargo install --locked cargo-nextest` there' }
Step $nextest

# mise.toml's Zig, found before the home moves: mise keeps it in the real LOCALAPPDATA.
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

# Every home and temp variable inside $Work, so nothing a run leaves lands in the user's profile.
if (-not $env:CARGO_HOME) { $env:CARGO_HOME = Join-Path $env:USERPROFILE '.cargo' }
if (-not $env:RUSTUP_HOME) { $env:RUSTUP_HOME = Join-Path $env:USERPROFILE '.rustup' }
if (-not $env:XDG_CACHE_HOME) { $env:XDG_CACHE_HOME = Join-Path $env:USERPROFILE '.cache' }
$home_ = Join-Path $Work 'home'
$env:CARGO_TARGET_DIR = Join-Path $Work 'target'
$env:ZIG_GLOBAL_CACHE_DIR = Join-Path $Work 'zig-cache'
New-Item -ItemType Directory -Force "$home_\AppData\Roaming", "$home_\AppData\Local", "$Work\tmp", "$env:ZIG_GLOBAL_CACHE_DIR\p", "$Work\server" | Out-Null
$env:USERPROFILE = $home_; $env:HOME = $home_
$env:APPDATA = "$home_\AppData\Roaming"; $env:LOCALAPPDATA = "$home_\AppData\Local"
$env:TEMP = "$Work\tmp"; $env:TMP = "$Work\tmp"
Get-ChildItem vendor\zig-pkg\*.tar.gz | Where-Object { -not (Test-Path "$env:ZIG_GLOBAL_CACHE_DIR\p\$($_.Name)") } |
  Copy-Item -Destination "$env:ZIG_GLOBAL_CACHE_DIR\p"
Step "zig: $(zig version)"

Step 'Building hyprlayer-server'
cargo build --profile test -p hyprlayer-server; Check 'cargo build -p hyprlayer-server'
# A copy, as the gate makes: the test build relinks target\debug's with the workspace's features.
$server = Join-Path $Work 'server\hyprlayer-server.exe'
Copy-Item (Join-Path $env:CARGO_TARGET_DIR 'debug\hyprlayer-server.exe') $server -Force -ErrorAction Stop
$env:HYPRLAYER_E2E_SERVER_BIN = $server

$e2e = Join-Path $env:CARGO_TARGET_DIR 'e2e'
Get-ChildItem $e2e -Directory -ErrorAction SilentlyContinue |
  ForEach-Object { Remove-Item (Join-Path $_.FullName 'report.json') -ErrorAction SilentlyContinue }

$spec = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($LegsB64)) | ConvertFrom-Json
$failed = 0; $matched = $false
foreach ($leg in $spec.legs) {
  $words = @($leg)
  Step "cargo $($words -join ' ')"
  & cargo @words
  $rc = $LASTEXITCODE
  if ($rc -eq 0) { $matched = $true }
  elseif ($rc -eq 4 -and $Filtered) { Step 'the -E filter matches no test in this leg' }
  else { $failed = 1; $matched = $true }
}

Step "Removing the run's homes, temp files and server copy"
foreach ($made in $home_, "$Work\tmp", "$Work\server") {
  if ($Sweep -ne 'on') { Step "HYPRLAYER_SWEEP is $Sweep, so $made stays"; continue }
  # WHY: rmdir takes the \\?\ form, so it removes paths past 260 characters that Remove-Item gives up on.
  $before = (Get-PSDrive $drive).Free
  cmd /c rmdir /s /q "\\?\$made" 2>&1 | Out-Null
  $freed = '{0:N0} MB' -f (((Get-PSDrive $drive).Free - $before) / 1MB)
  if (Test-Path -LiteralPath $made) { Step "$made is still in use, the next run removes it" } else { Step "removed $made, freed $freed" }
}

$reports = @(Get-ChildItem $e2e -Directory -ErrorAction SilentlyContinue |
  Where-Object { Test-Path (Join-Path $_.FullName 'report.json') } | ForEach-Object { "$($_.Name)/report.json" })
# Written even when empty: xtask takes a missing archive for lost reports.
$list = Join-Path $Run 'reports.txt'
[IO.File]::WriteAllLines($list, [string[]]$reports)
New-Item -ItemType Directory -Force $e2e | Out-Null
tar -czf (Join-Path $Run 'reports.tgz') -C $e2e -T $list; Check 'packing the reports with tar'
Step "$($reports.Count) reports"

if (-not $matched) { Write-Host 'e2e: the -E filter matches no test on the Windows host'; exit 4 }
exit $failed
