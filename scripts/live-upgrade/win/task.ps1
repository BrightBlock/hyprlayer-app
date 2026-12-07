# Runs a program in the signed-in desktop session, where an ssh session's own processes would be invisible.
# $Kind, $Exe and $Arguments; $Wait='1' waits for it to exit.
# One task per kind, so a screenshot never replaces the installer's.
$name = "hl-live-$Kind"
Unregister-ScheduledTask -TaskName $name -Confirm:$false -ErrorAction SilentlyContinue
$action = if ($Arguments) { New-ScheduledTaskAction -Execute $Exe -Argument $Arguments } else { New-ScheduledTaskAction -Execute $Exe }
$principal = New-ScheduledTaskPrincipal -UserId $env:USERNAME -LogonType Interactive
$settings = New-ScheduledTaskSettingsSet -ExecutionTimeLimit ([TimeSpan]::Zero) -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
Register-ScheduledTask -TaskName $name -Action $action -Principal $principal -Settings $settings -Force | Out-Null
Start-ScheduledTask -TaskName $name
Start-Sleep 2
if ($Wait -eq '1') {
  foreach ($i in 1..600) {
    if ((Get-ScheduledTask -TaskName $name).State -ne 'Running') { break }
    Start-Sleep 1
  }
  "exit $((Get-ScheduledTaskInfo -TaskName $name).LastTaskResult)"
}
