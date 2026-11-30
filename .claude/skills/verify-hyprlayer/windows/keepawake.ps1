# Keeps the display on for captures: holds SetThreadExecutionState and sends a zero-distance mouse move every 20 s.
# Exits after $Minutes or once the run dir is gone. Its moves reset input idle, so start it after the idle gate.
param([int]$Minutes = 90)
$Run = "$PSScriptRoot\run"; $end = (Get-Date).AddMinutes($Minutes)
# INPUT is 40 bytes on x64: a padded struct makes SendInput fail with 0.
Add-Type 'using System; using System.Runtime.InteropServices; public static class Ka { [DllImport("kernel32.dll")] public static extern uint SetThreadExecutionState(uint f); [StructLayout(LayoutKind.Sequential)] public struct MI { public int dx, dy; public uint data, flags, time; public IntPtr extra; } [StructLayout(LayoutKind.Sequential)] public struct IN { public uint type; public MI mi; } [DllImport("user32.dll")] public static extern uint SendInput(uint n, IN[] i, int size); }'
[Ka]::SetThreadExecutionState([uint32]"0x80000002") | Out-Null
$i = New-Object Ka+IN; $i.type = 0; $i.mi.flags = 1; $size = [Runtime.InteropServices.Marshal]::SizeOf($i)
"$(Get-Date -Format o) size $size sent $([Ka]::SendInput(1, @($i), $size)) until $($end.ToString('o'))" | Set-Content "$Run\keepawake.txt"
while ((Get-Date) -lt $end -and (Test-Path -LiteralPath $Run)) { Start-Sleep -Seconds 20; [Ka]::SendInput(1, @($i), $size) | Out-Null }
