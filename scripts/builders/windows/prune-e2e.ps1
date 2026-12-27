# Runs on the Windows test host: removes the per-checkout E2E dirs under $Root (xtask/src/windows.rs e2e_dir) whose
# checkout is gone (its key is not in $KeepFile) or that no run has written to for $MaxAgeDays days (0: never), and the
# build output of the others once no run has written to it for $BuildIdleHours hours (their target\e2e stays). It lists
# (never removes) what else sits beside $Root that xtask does not use.
# e2e.ps1 runs it while it holds the gate lock; `cargo xtask e2e prune-windows` runs it with -TakeLock, or -List.
# Exits 0, 75 when another heavy job holds the host, 1 when a dir could not be removed in full.
param([Parameter(Mandatory)][string]$Root, [Parameter(Mandatory)][string]$KeepFile,
  [Parameter(Mandatory)][int]$MaxAgeDays, [string]$Current = '', [int]$BuildIdleHours = 12, [switch]$List, [switch]$TakeLock)
$ProgressPreference = 'SilentlyContinue'
$ErrorActionPreference = 'Stop'

$drive = (Split-Path -Qualifier $Root).TrimEnd(':')
function FreeBytes { (Get-PSDrive $drive).Free }
function Gb($bytes) { '{0:N1} GB' -f ($bytes / 1GB) }

$lockPath = Join-Path $env:USERPROFILE '.cache\hyprlayer-release-gate.lock'
if ($TakeLock) {
  try { $lock = [IO.File]::Open($lockPath, 'OpenOrCreate', 'ReadWrite', 'Read') }
  catch {
    Write-Host "error: another release gate or full E2E run holds $lockPath on this host ($(Get-Content $lockPath -ErrorAction SilentlyContinue)): wait for it, then re-run"
    exit 75
  }
  $lock.SetLength(0)
  $holder = [Text.Encoding]::UTF8.GetBytes("pid $PID, since $((Get-Date).ToUniversalTime().ToString('o')), pruning $Root`n")
  $lock.Write($holder, 0, $holder.Length); $lock.Flush()
}

if (-not (Test-Path -LiteralPath $Root)) { Write-Host "prune: $Root does not exist, nothing to remove"; exit 0 }
$keep = @(Get-Content -LiteralPath $KeepFile | ForEach-Object { $_.Trim() } | Where-Object { $_ -match '^[0-9a-f]{8}$' })
if (-not $keep) { Write-Host 'error: no live checkout key was given, so every dir would look orphaned'; exit 1 }

# A listing outside the lock leaves the running job's dir alone; under the lock the holder is this job.
$held = if ($List -and (Test-Path -LiteralPath $lockPath)) {
  try { [IO.File]::Open($lockPath, 'Open', 'Read', 'Read').Dispose() }
  catch [IO.IOException] {
    $text = Get-Content -LiteralPath $lockPath -ErrorAction SilentlyContinue
    if ($text -match ', in (.+?)\s*$') { Split-Path -Leaf $Matches[1] }
  }
}
function UsedByProcess($path) {
  $lower = $path.ToLowerInvariant()
  [bool](Get-CimInstance Win32_Process |
    Where-Object { "$($_.ExecutablePath) $($_.CommandLine)".ToLowerInvariant().Contains($lower) })
}
$now = Get-Date

function Size($dir) {
  $out = robocopy $dir (Join-Path $env:TEMP 'hl-prune-none') /L /E /BYTES /NFL /NDL /NJH /NP /XJ /R:0 /W:0
  $line = $out | Where-Object { $_ -match '^\s*Bytes\s*:\s*(\d+)' } | Select-Object -First 1
  if ($line -and $line -match '^\s*Bytes\s*:\s*(\d+)') { [int64]$Matches[1] }
}

# Everything a run can make again: all of target but the evidence in e2e, and the homes and copies of a killed run.
function BuildOutput($dir) {
  @(Get-ChildItem -LiteralPath (Join-Path $dir 'target') -Directory -Force -ErrorAction SilentlyContinue |
    Where-Object { $_.Name -ne 'e2e' }) +
  @(Get-ChildItem -LiteralPath $dir -Directory -Force | Where-Object { $_.Name -match '^(home|tmp|server)(\.gone)?$' }) |
    ForEach-Object { $_.FullName }
}

# WHY: Windows refuses to rename a folder while a file in it is open or a process works in it, so one in use is left
# whole, not half removed. A running exe does not stop the rename, so the processes are read again after it.
# WHY: rmdir takes the \\?\ form, so it removes paths past 260 characters that Remove-Item gives up on.
function RemoveUnused($path) {
  $gone = if ($path -like '*.gone') { $path } else { "$path.gone" }
  if ($gone -ne $path) {
    if (Test-Path -LiteralPath $gone) { cmd /c rmdir /s /q "\\?\$gone" 2>&1 | Out-Null }
    try { [IO.Directory]::Move($path, $gone) } catch { return $false }
  }
  if (UsedByProcess $path) {
    if ($gone -ne $path) { [IO.Directory]::Move($gone, $path) }
    return $false
  }
  cmd /c rmdir /s /q "\\?\$gone" 2>&1 | Out-Null
  -not (Test-Path -LiteralPath $gone)
}

$dirs = @(Get-ChildItem -LiteralPath $Root -Directory -Force | Where-Object { $_.Name -match '^[0-9a-f]{8}(\.gone)?$' })
$plan = $dirs | ForEach-Object {
  $path = $_.FullName
  $written = @($_) + @($path, "$path\target", "$path\target\debug" |
      ForEach-Object { Get-ChildItem -LiteralPath $_ -Force -ErrorAction SilentlyContinue }) |
    ForEach-Object { $_.LastWriteTime } | Sort-Object -Descending | Select-Object -First 1
  $days = ($now - $written).TotalDays
  $busy = UsedByProcess $path
  $why = if ($_.Name -eq $Current) { $null }
    elseif ($_.Name -eq $held) { $null }
    elseif ($busy) { $null }
    elseif ($keep -notcontains $_.Name) { 'its checkout is gone' }
    elseif ($MaxAgeDays -gt 0 -and $days -ge $MaxAgeDays) { "no run wrote to it for $([int]$days) days" }
  $kept = if ($_.Name -eq $Current) { 'this run' }
    elseif ($_.Name -eq $held) { 'the lock holder' }
    elseif ($busy) { 'in use by a process' }
    elseif (-not $why) { 'live checkout' }
  $output = if ($kept -eq 'live checkout' -and $days * 24 -ge $BuildIdleHours) { @(BuildOutput $path) }
  $parts = if ($why) { @($path) } else { @($output | Where-Object { $_ }) }
  if ($parts -and -not $why) { $why = "its build output, which no run wrote to for $([int]($days * 24)) hours" }
  [pscustomobject]@{ Name = $_.Name; Parts = $parts; Why = $why; Kept = $kept; Days = $days }
}

$plan | Where-Object { -not $_.Why } | ForEach-Object {
  Write-Host ("prune: keeps {0} ({1}, written {2:N1} days ago)" -f $_.Name, $_.Kept, $_.Days)
}
$known = @((Split-Path -Leaf $Root), 'release', 'release-target')
Get-ChildItem -LiteralPath (Split-Path $Root) -Force | Where-Object { $known -notcontains $_.Name -and $_.Name -notlike 'prune-*' } |
  ForEach-Object {
    $size = if ($_.PSIsContainer) { Size $_.FullName } else { $_.Length }
    Write-Host ("prune: unknown, left alone: {0}{1}, {2}, written {3:N1} days ago" -f $_.FullName, $(if ($_.PSIsContainer) { '\' } else { '' }),
      $(if ($null -ne $size) { Gb $size } else { 'size unknown' }), ($now - $_.LastWriteTime).TotalDays)
  }
$stale = @($plan | Where-Object { $_.Why })
if (-not $stale) { Write-Host "prune: nothing to remove, $(Gb (FreeBytes)) free on ${drive}:"; exit 0 }

if ($List) {
  $stale | ForEach-Object {
    $size = ($_.Parts | ForEach-Object { Size $_ } | Measure-Object -Sum).Sum
    Write-Host ("prune: would remove {0}, {1}: {2}" -f $_.Name, $(if ($null -ne $size) { Gb $size } else { 'size unknown' }), $_.Why)
  }
  Write-Host "prune: $(Gb (FreeBytes)) free on ${drive}:"
  exit 0
}

$start = FreeBytes
$failed = 0
foreach ($dir in $stale) {
  $before = FreeBytes
  $left = @($dir.Parts | Where-Object { -not (RemoveUnused $_) })
  $freed = (FreeBytes) - $before
  if ($left) {
    $failed = 1
    Write-Host ("prune: left {0} ({1}), freed {2}: a file there is in use" -f ($left -join ', '), $dir.Why, (Gb $freed))
  } else {
    Write-Host ("prune: removed {0}, freed {1}: {2}" -f $dir.Name, (Gb $freed), $dir.Why)
  }
}
Write-Host "prune: freed $(Gb ((FreeBytes) - $start)) in all, $(Gb (FreeBytes)) free on ${drive}:"
exit $failed
