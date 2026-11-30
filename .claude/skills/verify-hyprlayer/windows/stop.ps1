# Stops a process `wrun start` printed, and its descendants. Refuses a pid whose exe or command line isn't under this dir,
# and skips a child older than its parent, whose pid the parent's was reused for.
param([int]$Id, [string]$Dir = $PSScriptRoot)
$all = @(Get-CimInstance Win32_Process)
$root = $all | ? { $_.ProcessId -eq $Id }
if (-not $root) { "gone $Id"; exit 0 }
if ("$($root.ExecutablePath) $($root.CommandLine)".IndexOf("$Dir\", [StringComparison]::OrdinalIgnoreCase) -lt 0) { "REFUSED $Id $($root.Name): not under $Dir"; exit 1 }
function Tree($p) { $all | ? { $_.ParentProcessId -eq $p.ProcessId -and $_.CreationDate -ge $p.CreationDate } | % { Tree $_ }; $p }
foreach ($p in @(Tree $root)) {
  Stop-Process -Id $p.ProcessId -Force -ErrorAction SilentlyContinue
  "{0} {1} {2} parent {3}" -f $(if (Get-Process -Id $p.ProcessId -ErrorAction SilentlyContinue) { "LEFT" } else { "stopped" }), $p.ProcessId, $p.Name, $p.ParentProcessId }
