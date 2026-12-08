# Removes the Hyprlayer desktop app and its data from this account, so a scenario starts from a clean
# machine. Only the app's own paths and keys; the Hyprlayer CLI (also a hyprlayer.exe) is left alone, so
# processes are matched by path, never by name.
$dir = "$env:LOCALAPPDATA\Hyprlayer"
function Stop-Ours {
  $ids = @(Get-CimInstance Win32_Process | Where-Object {
      ($_.ExecutablePath -and $_.ExecutablePath.StartsWith("$dir\", 'OrdinalIgnoreCase')) -or
      ($_.Name -eq 'msedgewebview2.exe' -and $_.CommandLine -like '*ai.brightblock.hyprlayer\EBWebView*')
    } | ForEach-Object { $_.ProcessId })
  if ($ids) { Stop-Process -Id $ids -Force -ErrorAction SilentlyContinue; Start-Sleep 2 }
}
Stop-Ours
if (Test-Path "$dir\uninstall.exe") {
  Start-Process "$dir\uninstall.exe" -ArgumentList '/S' -Wait
  # NSIS uninstallers re-launch themselves from %TEMP% and return early.
  foreach ($i in 1..60) { if (-not (Test-Path "$dir\Hyprlayer.exe")) { break }; Start-Sleep 1 }
}
Stop-Ours
$paths = @(
  $dir,
  "$env:APPDATA\ai.brightblock.hyprlayer",
  "$env:LOCALAPPDATA\ai.brightblock.hyprlayer",
  "$env:LOCALAPPDATA\HyprlayerDesktop",
  "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\Hyprlayer.lnk",
  "$([Environment]::GetFolderPath('Desktop'))\Hyprlayer.lnk",
  'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Hyprlayer',
  'HKCU:\Software\brightblock\Hyprlayer',
  'HKCU:\Software\Classes\AppUserModelId\ai.brightblock.hyprlayer'
)
foreach ($p in $paths) { if (Test-Path $p) { Remove-Item $p -Recurse -Force; "removed $p" } }
[Environment]::SetEnvironmentVariable('HYPRLAYER_UPDATE_BASE', $null, 'User')
# Only the harness's own scratch value, never one the account's owner set.
if ([Environment]::GetEnvironmentVariable('CLAUDE_CONFIG_DIR', 'User') -like 'C:\hl-live\*') {
  [Environment]::SetEnvironmentVariable('CLAUDE_CONFIG_DIR', $null, 'User')
}
# The stand-in's transcripts for the seeded repo, and nothing else under .claude.
$transcripts = "$env:USERPROFILE\.claude\projects\C--hl-live-seed-repo"
if (Test-Path $transcripts) { Remove-Item $transcripts -Recurse -Force; "removed $transcripts" }
$left = @($paths | Where-Object { Test-Path $_ })
if ($left) { throw "still there: $left" }
'clean'
