# Lists the reparse points under this dir with their targets, and unlinks them only if every target is inside it.
param([string]$Dir = $PSScriptRoot)
$l = @(Get-ChildItem -LiteralPath $Dir -Recurse -Force -Attributes ReparsePoint -ErrorAction SilentlyContinue)
$l | % { "$($_.FullName) -> $($_.Target)" }
$out = @($l | ? { -not [IO.Path]::GetFullPath("$($_.Target)").StartsWith("$Dir\", [StringComparison]::OrdinalIgnoreCase) })
if ($out.Count) { "STOP: $($out.Count) target(s) outside $Dir"; exit 1 }
$l | % { if ($_.PSIsContainer) { cmd /c rmdir "$($_.FullName)" } else { cmd /c del /q "$($_.FullName)" } }
"unlinked $($l.Count)"
