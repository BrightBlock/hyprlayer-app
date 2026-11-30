# Compiles hlwin.exe as a winexe, with csc's temp files in the run dir, and registers the /IT task that runs it.
param([string]$Name = "hl-verify")
$B = "$env:USERPROFILE\$Name"
New-Item -ItemType Directory -Force "$B\run\home", "$B\run\appdata", "$B\run\localappdata", "$B\run\tmp", "$B\run\claude", "$B\run\srv\config", "$B\cap" | Out-Null
$env:TEMP = "$B\run\tmp"; $env:TMP = "$B\run\tmp"
& "$env:SystemRoot\Microsoft.NET\Framework64\v4.0.30319\csc.exe" /nologo /target:winexe /out:"$B\hlwin.exe" "$B\hlwin.cs"
"csc rc=$LASTEXITCODE"
schtasks /Create /TN $Name /TR "$B\hlwin.exe" /SC ONCE /ST 23:59 /IT /F
