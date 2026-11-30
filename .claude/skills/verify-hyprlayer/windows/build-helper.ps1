# Compiles hlwin.exe as a winexe, with csc's temp files in the run dir, makes every dir hlwin's start guards, and registers the /IT task that runs it.
param([string]$Name = "hl-verify")
$B = "$env:USERPROFILE\$Name"; $R = "$B\run"
"home\AppData\Roaming", "home\AppData\Local", "home\.codex", "home\.config", "home\.local\share", "home\.local\state", "home\.cache",
  "appdata", "localappdata", "tmp", "claude", "srv\config", "srv\data", "srv\logs" | % { New-Item -ItemType Directory -Force "$R\$_" | Out-Null }
New-Item -ItemType Directory -Force "$B\cap" | Out-Null
$env:TEMP = "$R\tmp"; $env:TMP = "$R\tmp"
& "$env:SystemRoot\Microsoft.NET\Framework64\v4.0.30319\csc.exe" /nologo /target:winexe /out:"$B\hlwin.exe" "$B\hlwin.cs"
"csc rc=$LASTEXITCODE"
schtasks /Create /TN $Name /TR "$B\hlwin.exe" /SC ONCE /ST 23:59 /IT /F
