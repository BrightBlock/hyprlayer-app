# The user's real config files: mtime, size and sha256, never contents. Diff a before and an after.
$H = [Environment]::GetFolderPath('UserProfile'); $A = [Environment]::GetFolderPath('ApplicationData')
"# mtimes $((Get-Date).ToUniversalTime().ToString('o'))"
$hashed = "$A\hyprlayer\config.json", "$H\.claude.json", "$H\.claude\settings.json", "$H\.codex\config.toml",
  "$H\.config\opencode\opencode.json", "$A\Microsoft\Windows\PowerShell\PSReadLine\ConsoleHost_history.txt"
# Credential files: metadata only, never opened (SKILL.md rule 6).
$metaOnly = "$H\.codex\auth.json", "$H\.local\share\opencode\auth.json"
foreach ($p in $hashed + $metaOnly) {
  if (-not (Test-Path -LiteralPath $p)) { "missing $p"; continue }
  $i = Get-Item -LiteralPath $p -Force
  $h = if ($metaOnly -contains $p) { "metadata-only" } else { try { (Get-FileHash -LiteralPath $p -ErrorAction Stop).Hash } catch { "locked" } }
  "{0} {1} {2} {3}" -f $i.LastWriteTimeUtc.ToString('o'), $i.Length, $h, $p }
"## ~\.claude top level"
Get-ChildItem -LiteralPath "$H\.claude" -Force -ErrorAction SilentlyContinue | Sort-Object Name | % { "{0} {1}" -f $_.LastWriteTimeUtc.ToString('o'), $_.Name }
