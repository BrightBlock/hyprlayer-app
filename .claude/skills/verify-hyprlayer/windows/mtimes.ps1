# The user's real config and auth files: mtime, size and sha256, never contents. Diff a before and an after.
$H = [Environment]::GetFolderPath('UserProfile'); $A = [Environment]::GetFolderPath('ApplicationData')
"# mtimes $((Get-Date).ToUniversalTime().ToString('o'))"
"$A\hyprlayer\config.json", "$H\.claude.json", "$H\.claude\.credentials.json", "$H\.claude\settings.json", "$H\.codex\config.toml", "$H\.codex\auth.json",
  "$H\.config\opencode\opencode.json", "$H\.local\share\opencode\auth.json", "$A\Microsoft\Windows\PowerShell\PSReadLine\ConsoleHost_history.txt" | % {
  if (-not (Test-Path -LiteralPath $_)) { "missing $_"; return }
  $i = Get-Item -LiteralPath $_ -Force; $h = try { (Get-FileHash -LiteralPath $_ -ErrorAction Stop).Hash } catch { "locked" }
  "{0} {1} {2} {3}" -f $i.LastWriteTimeUtc.ToString('o'), $i.Length, $h, $_ }
"## ~\.claude top level"
Get-ChildItem -LiteralPath "$H\.claude" -Force -ErrorAction SilentlyContinue | Sort-Object Name | % { "{0} {1}" -f $_.LastWriteTimeUtc.ToString('o'), $_.Name }
