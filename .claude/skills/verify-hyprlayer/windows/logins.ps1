# A run on Windows is logged out, so any login file or link named like one under run\ is the user's, or a copy. Names and types only.
param([string]$Dir = "$PSScriptRoot\run")
if (-not (Test-Path -LiteralPath $Dir)) { "STOP: no $Dir"; exit 1 }
$names = '^(\.credentials\.json|auth\.json|antigravity-oauth-token.*)$'
$errs = $null
$found = @(Get-ChildItem -LiteralPath $Dir -Recurse -Force -ErrorAction SilentlyContinue -ErrorVariable errs | ? { $_.Name -match $names })
$found | % { "{0} {1}" -f $(if ($_.Attributes -band [IO.FileAttributes]::ReparsePoint) { "LINK" } else { "FILE" }), $_.FullName }
$errs | % { "UNREAD $($_.TargetObject)" }
if ($found.Count -or $errs.Count) { "STOP: $($found.Count) login file(s) under $Dir, $($errs.Count) unread"; exit 1 }
"no login file under $Dir"
