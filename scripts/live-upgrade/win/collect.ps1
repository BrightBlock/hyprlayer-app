# Writes C:\hl-live\snapshot (facts.json, profile\, logs\) and zips it. Changes nothing of the app's.
$dir = "$env:LOCALAPPDATA\Hyprlayer"
$config = "$env:APPDATA\ai.brightblock.hyprlayer"
$logs = "$env:LOCALAPPDATA\ai.brightblock.hyprlayer\logs"
$out = 'C:\hl-live\snapshot'
if (Test-Path $out) { Remove-Item $out -Recurse -Force }
New-Item -ItemType Directory -Force "$out\profile", "$out\logs" | Out-Null

$procs = @(Get-CimInstance Win32_Process | Where-Object {
    $_.ExecutablePath -match '\\(Hyprlayer|hyprlayer-server)[^\\]*$' -or $_.CommandLine -like '*ai.brightblock.hyprlayer\EBWebView*'
  } | ForEach-Object {
    [pscustomobject]@{ pid = $_.ProcessId; ppid = $_.ParentProcessId; name = $_.Name; path = $_.ExecutablePath
      started = $_.CreationDate.ToUniversalTime().ToString('o'); webview = $_.Name -eq 'msedgewebview2.exe' }
  })

function Get-Key($path) {
  if (-not (Test-Path $path)) { return $null }
  $p = Get-ItemProperty $path
  $h = @{}
  $p.PSObject.Properties | Where-Object { $_.Name -notlike 'PS*' } | ForEach-Object { $h[$_.Name] = $_.Value }
  $h
}
function Get-Link($path) {
  if (-not (Test-Path $path)) { return $null }
  (New-Object -ComObject WScript.Shell).CreateShortcut($path).TargetPath
}

$files = @(Get-ChildItem $dir -File -ErrorAction SilentlyContinue | ForEach-Object {
    [pscustomobject]@{ name = $_.Name; size = $_.Length; modified = $_.LastWriteTimeUtc.ToString('o')
      signature = if ($_.Extension -eq '.exe') { (Get-AuthenticodeSignature $_.FullName).Status.ToString() } else { $null } }
  })

$env:HYPRLAYER_APP_CONFIG_DIR = $config
$env:HYPRLAYER_APP_DATA_DIR = $config
$env:HYPRLAYER_APP_LOG_DIR = $logs
$status = ''
if (Test-Path "$dir\hyprlayer-server.exe") {
  $ErrorActionPreference = 'Continue'
  $status = (& "$dir\hyprlayer-server.exe" status 2>&1 | Out-String)
  $ErrorActionPreference = 'Stop'
}

[pscustomobject]@{
  platform     = 'windows'
  takenAt      = (Get-Date).ToUniversalTime().ToString('o')
  installDir   = $dir
  installFiles = $files
  uninstall    = Get-Key 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Hyprlayer'
  productKey   = Get-Key 'HKCU:\Software\brightblock\Hyprlayer'
  aumid        = Get-Key 'HKCU:\Software\Classes\AppUserModelId\ai.brightblock.hyprlayer'
  startMenu    = Get-Link "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\Hyprlayer.lnk"
  desktopLink  = Get-Link "$([Environment]::GetFolderPath('Desktop'))\Hyprlayer.lnk"
  updateMarker = if (Test-Path "$env:LOCALAPPDATA\HyprlayerDesktop\update-result.txt") { (Get-Content "$env:LOCALAPPDATA\HyprlayerDesktop\update-result.txt" -Raw).Trim() } else { $null }
  processes    = $procs
  serverStatus = $status
} | ConvertTo-Json -Depth 5 | Set-Content "$out\facts.json" -Encoding utf8

# Shared read: the server holds the database open.
function Copy-Open($from, $to) {
  $in = [IO.File]::Open($from, 'Open', 'Read', 'ReadWrite,Delete')
  try { $w = [IO.File]::Create($to); try { $in.CopyTo($w) } finally { $w.Close() } } finally { $in.Close() }
}
foreach ($f in Get-ChildItem $config -File -ErrorAction SilentlyContinue) {
  if ($f.Name -match '\.lock$') { continue }
  Copy-Open $f.FullName "$out\profile\$($f.Name)"
}
foreach ($f in Get-ChildItem $logs -File -ErrorAction SilentlyContinue) { Copy-Open $f.FullName "$out\logs\$($f.Name)" }
Compress-Archive -Path "$out\*" -DestinationPath 'C:\hl-live\snapshot.zip' -Force
'collected'
