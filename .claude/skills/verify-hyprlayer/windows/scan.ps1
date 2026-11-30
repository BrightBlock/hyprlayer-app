# Lists the user's real config, thoughts and %TEMP% entries written since the UTC time in $Since. Run with the real USERPROFILE.
param([string]$Since, [string]$Out)
$t = [datetime]::Parse($Since).ToUniversalTime(); $h = $env:USERPROFILE
$roots = ".claude",".claude.json",".codex",".agents",".config","thoughts","AppData\Roaming\hyprlayer","AppData\Local\claude-cli-nodejs","hyprlayer" | % { Join-Path $h $_ } | ? { Test-Path $_ }
$hits = @(foreach ($r in $roots) { Get-ChildItem -LiteralPath $r -Recurse -Force -ErrorAction SilentlyContinue | ? { $_.LastWriteTimeUtc -gt $t -or $_.CreationTimeUtc -gt $t } | % { "{0:o}`t{1}" -f $_.LastWriteTimeUtc, $_.FullName } })
# Old %TEMP% entries get mtime bumps from elsewhere; only new ones count.
$hits += @(Get-ChildItem (Join-Path $h "AppData\Local\Temp") -Force -ErrorAction SilentlyContinue | ? { $_.CreationTimeUtc -gt $t } | % { "{0:o}`t{1}" -f $_.CreationTimeUtc, $_.FullName })
$hits | Set-Content -Encoding utf8 $Out; "$($hits.Count) hits since $Since"
