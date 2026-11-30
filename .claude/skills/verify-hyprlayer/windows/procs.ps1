Get-CimInstance Win32_Process | ? { $_.Name -match '^(hyprlayer|claude|codex|live_fixture|hlwin|node)' } | Sort-Object Name, ProcessId | % { "{0} {1} session {2} parent {3}" -f $_.Name, $_.ProcessId, $_.SessionId, $_.ParentProcessId }
"pipes: " + ((Get-ChildItem \\.\pipe\ | ? Name -match '^(hl-native|hyprlayer-)' | % Name) -join ', ')
