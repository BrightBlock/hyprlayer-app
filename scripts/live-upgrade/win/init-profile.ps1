# The installed server creates the database and default settings, then stops.
$server = "$env:LOCALAPPDATA\Hyprlayer\hyprlayer-server.exe"
$config = "$env:APPDATA\ai.brightblock.hyprlayer"
$env:HYPRLAYER_APP_CONFIG_DIR = $config
$env:HYPRLAYER_APP_DATA_DIR = $config
$env:HYPRLAYER_APP_LOG_DIR = "$env:LOCALAPPDATA\ai.brightblock.hyprlayer\logs"
$ErrorActionPreference = 'Continue'
$process = Start-Process $server -ArgumentList serve -PassThru -WindowStyle Hidden
foreach ($i in 1..60) {
  Start-Sleep 1
  & $server status *> $null
  if ($LASTEXITCODE -eq 0 -and (Test-Path "$config\settings.json")) { break }
}
& $server status
& $server stop
Wait-Process -Id $process.Id -Timeout 30 -ErrorAction SilentlyContinue
if (-not $process.HasExited) { throw 'the server did not stop' }
