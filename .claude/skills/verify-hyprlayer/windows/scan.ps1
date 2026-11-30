# Lists the user's real config, thoughts, AppData top levels and new %TEMP% entries written since the UTC time in $Since,
# and anything under AppData named for the run. Known folders, not $env:, so a redirected env can't aim it at the sandbox.
param([string]$Since, [string]$Out, [string]$Name = (Split-Path -Leaf $PSScriptRoot))
$t = [datetime]::Parse($Since).ToUniversalTime()
$H = [Environment]::GetFolderPath('UserProfile'); $A = [Environment]::GetFolderPath('ApplicationData'); $L = [Environment]::GetFolderPath('LocalApplicationData')
function Hit($i, $when) { "{0:o}`t{1}" -f $when, $i.FullName }
$roots = @(".claude", ".claude.json", ".codex", ".agents", ".config", ".local", "thoughts", "hyprlayer" | % { Join-Path $H $_ }) + "$A\hyprlayer", "$L\claude-cli-nodejs" | ? { Test-Path -LiteralPath $_ }
$hits = @(foreach ($r in $roots) { Get-ChildItem -LiteralPath $r -Recurse -Force -ErrorAction SilentlyContinue | ? { $_.LastWriteTimeUtc -gt $t -or $_.CreationTimeUtc -gt $t } | % { Hit $_ $_.LastWriteTimeUtc } })
$hits += @(Get-ChildItem -LiteralPath $A, $L -Force -ErrorAction SilentlyContinue | ? { $_.LastWriteTimeUtc -gt $t -or $_.CreationTimeUtc -gt $t } | % { Hit $_ $_.LastWriteTimeUtc })
# Old %TEMP% entries get mtime bumps from elsewhere; only new ones count.
$hits += @(Get-ChildItem -LiteralPath "$L\Temp" -Force -ErrorAction SilentlyContinue | ? { $_.CreationTimeUtc -gt $t } | % { Hit $_ $_.CreationTimeUtc })
# claude keys caches by the cwd's path, so a leak carries the run's name.
$hits += @(Get-ChildItem -LiteralPath $A, $L -Recurse -Depth 4 -Force -ErrorAction SilentlyContinue | ? { $_.Name -like "*$Name*" } | % { "named`t$($_.FullName)" })
$hits | Set-Content -Encoding utf8 $Out; "$($hits.Count) hits since $Since"
