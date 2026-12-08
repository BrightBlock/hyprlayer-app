Get-CimInstance Win32_Process | Where-Object { $_.ExecutablePath -like "$env:LOCALAPPDATA\Hyprlayer\*" -or $_.ExecutablePath -eq 'C:\hl-live\fake-claude.exe' } |
  ForEach-Object { "$($_.Name) pid=$($_.ProcessId) started=$($_.CreationDate.ToUniversalTime().ToString('o'))" }
if (Test-Path C:\hl-live\fake-claude.log) {
  Get-Content C:\hl-live\fake-claude.log | Group-Object { ($_ -split ' ')[0..1] -join ' ' } | ForEach-Object {
    $beats = @($_.Group | Where-Object { $_ -match ' beat ' })
    "$($_.Name): beats=$($beats.Count) done=$([bool]($_.Group -match 'turn-done')) last=$($_.Group[-1])"
    $_.Group | Where-Object { $_ -match ' (hook|start|resume|input|transcript) ' }
  }
}
"now=$([DateTime]::UtcNow.ToString('o'))"
