#requires -Version 5
# Keep this BOM-less script ASCII for PowerShell 5.1.

[CmdletBinding()]
param(
  [string] $Ref = 'origin/main',
  [switch] $Force,
  [switch] $NoFetch,
  [switch] $NoVersionSuffix,
  [switch] $Uninstall,
  # Accepted as a no-op; the GPUI desktop is the only client.
  [switch] $Gpui
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

if ($env:OS -ne 'Windows_NT') {
  throw 'this is the Windows installer; use scripts/dev-install-macos.sh or scripts/dev-install-linux.sh'
}

$OriginSlug = 'BrightBlock/hyprlayer-app'
$OriginUrl  = if ($env:HYPRLAYER_DEV_ORIGIN) { $env:HYPRLAYER_DEV_ORIGIN } else { "https://github.com/$OriginSlug.git" }
$Bootstrap  = "& ([scriptblock]::Create((gh api repos/$OriginSlug/contents/scripts/dev-install-windows.ps1 -H 'Accept: application/vnd.github.raw' | Out-String)))"

$Repo = ''
if ($PSScriptRoot) {
  $candidate = (Resolve-Path (Join-Path $PSScriptRoot '..')).ProviderPath
  if ((Test-Path (Join-Path $candidate '.git')) -and (Test-Path (Join-Path $candidate 'crates\hyprlayer-desktop'))) {
    $Repo = $candidate
  }
}

$CacheDir  = if ($env:HYPRLAYER_DEV_CACHE) { $env:HYPRLAYER_DEV_CACHE } else { Join-Path $env:USERPROFILE '.hyprlayer-dev' }
$SrcDir    = Join-Path $CacheDir 'src'
$TargetDir = Join-Path $CacheDir 'target'

$Prefix    = if ($env:HYPRLAYER_DEV_PREFIX) { $env:HYPRLAYER_DEV_PREFIX } else { Join-Path $env:LOCALAPPDATA 'Programs' }
$AppId     = 'ai.brightblock.hyprlayer.main'
$StartMenu = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs'
$DataDir   = Join-Path $env:APPDATA $AppId

# Names come from packaging/desktop/names.dev.env at the built commit. The manifest
# records what it installed, so -Uninstall needs no checkout.
$Stamp    = Join-Path $CacheDir 'installed-gpui'
$Manifest = Join-Path $CacheDir 'installed-gpui.json'
$Triple   = 'x86_64-pc-windows-msvc'

function Step($m) { Write-Host ('==> ' + $m) -ForegroundColor Cyan }
function Info($m) { Write-Host ('    ' + $m) }
function Warn($m) { Write-Warning $m }

function Run($cmdline) {
  cmd /c $cmdline
  if ($LASTEXITCODE -ne 0) { throw ('command failed (' + $LASTEXITCODE + '): ' + $cmdline) }
}

function RunGit([string[]] $GitArgs, [switch] $Quiet) {
  $ErrorActionPreference = 'Continue'
  $out = & git @GitArgs 2>&1
  if ($LASTEXITCODE -ne 0) {
    if ($Quiet) { return $null }
    throw ('git ' + ($GitArgs -join ' ') + ' failed: ' + (($out | Out-String).Trim()))
  }
  return @($out | Where-Object { $_ -isnot [System.Management.Automation.ErrorRecord] })
}

function GitLine([string[]] $GitArgs) {
  $out = RunGit $GitArgs -Quiet
  if ($null -eq $out) { return $null }
  $lines = @($out)
  if ($lines.Count -eq 0) { return $null }
  return ([string]$lines[0]).Trim()
}

function ReadManifest {
  if (-not (Test-Path $Manifest)) { return $null }
  return (Get-Content $Manifest -Raw | ConvertFrom-Json)
}

# Every process running from the install dir: the app, its server, a parked server.
function StopProcessesUnder($dir) {
  $prefix = $dir.TrimEnd('\') + '\'
  $ids = @(Get-CimInstance Win32_Process | Where-Object {
    $_.ExecutablePath -and $_.ExecutablePath.StartsWith($prefix, [System.StringComparison]::OrdinalIgnoreCase)
  } | ForEach-Object { $_.ProcessId })
  if ($ids.Count -gt 0) {
    Stop-Process -Id $ids -Force -ErrorAction SilentlyContinue
    Wait-Process -Id $ids -Timeout 10 -ErrorAction SilentlyContinue
    Info ('stopped ' + $ids.Count + ' process(es) running from ' + $dir)
  }
}

# Windows releases a killed process's exe a moment after the process is gone.
function RemoveWithRetry($path) {
  for ($i = 1; Test-Path $path; $i++) {
    try { Remove-Item -Recurse -Force $path -ErrorAction Stop }
    catch {
      if ($i -ge 20) { throw }
      Start-Sleep -Milliseconds 500
    }
  }
  Info "removed $path"
}

if ($Uninstall) {
  Step 'Removing the dev install'
  $m = ReadManifest
  if ($m) {
    StopProcessesUnder $m.InstallDir
    foreach ($p in @($m.InstallDir, $m.Shortcut, $m.AumidKey)) {
      if (Test-Path $p) { RemoveWithRetry $p }
    }
  }
  $oldDir = Join-Path $Prefix 'Hyprlayer-Dev-GPUI'
  $oldShortcut = Join-Path $StartMenu 'Hyprlayer Dev GPUI.lnk'
  if (Test-Path $oldDir) {
    StopProcessesUnder $oldDir
    RemoveWithRetry $oldDir
  }
  if (Test-Path $oldShortcut) { RemoveWithRetry $oldShortcut }
  foreach ($p in @($Manifest, $Stamp, (Join-Path $CacheDir 'installed'))) {
    if (Test-Path $p) { Remove-Item -Force $p }
  }
  Info 'Kept (delete by hand if you want a clean slate):'
  Info "  build cache  $CacheDir"
  Info "  app data     $DataDir"
  exit 0
}

foreach ($tool in @('git', 'cargo')) {
  if (-not (Get-Command $tool -ErrorAction SilentlyContinue)) {
    throw "missing required tool: $tool"
  }
}

if (-not (Test-Path (Join-Path $SrcDir '.git'))) {
  Step "Creating build clone at $SrcDir"
  New-Item -ItemType Directory -Force -Path $CacheDir | Out-Null
  if (Test-Path $SrcDir) { Remove-Item -Recurse -Force $SrcDir }
  if ($Repo) {
    RunGit @('clone', '--quiet', $Repo, $SrcDir) | Out-Null
    $originUrl = GitLine @('-C', $Repo, 'remote', 'get-url', 'origin')
    if ($originUrl) { RunGit @('-C', $SrcDir, 'remote', 'set-url', 'origin', $originUrl) | Out-Null }
  } elseif ((-not $env:HYPRLAYER_DEV_ORIGIN) -and (Get-Command gh -ErrorAction SilentlyContinue)) {
    Info "source: $OriginSlug via gh"
    try { Run ('gh repo clone ' + $OriginSlug + ' "' + $SrcDir + '" -- --quiet') }
    catch { throw ("clone failed; is gh authenticated for $OriginSlug? (gh auth status): " + $_.Exception.Message) }
  } else {
    Info "source: $OriginUrl"
    RunGit @('clone', '--quiet', $OriginUrl, $SrcDir) | Out-Null
  }
}

if (-not $NoFetch) {
  Step "Fetching $Ref"
  # --force: origin's tags win, as in dev-install-linux.sh.
  try { RunGit @('-C', $SrcDir, 'fetch', '--quiet', '--force', '--prune', '--tags', 'origin') | Out-Null }
  catch { throw ('fetch failed (try -NoFetch to build what is already here): ' + $_.Exception.Message) }
}

$Sha = GitLine @('-C', $SrcDir, 'rev-parse', '--verify', "$Ref^{commit}")
if (-not $Sha) { throw "no such ref in the build clone: $Ref" }
# Fixed width, as in dev-install-linux.sh: the app compares this stamp with a remote host's.
$Short   = $Sha.Substring(0, 8)
$Commits = GitLine @('-C', $SrcDir, 'rev-list', '--count', $Sha)
$Subject = GitLine @('-C', $SrcDir, 'log', '-1', '--format=%s', $Sha)

$m = ReadManifest
$InstalledExe = if ($m) { $m.Exe } else { Join-Path $CacheDir 'no-install' }

$StampSha = if (Test-Path $Stamp) { ([string](Get-Content $Stamp -Raw)).Trim() } else { '' }
if ((-not $Force) -and (Test-Path $InstalledExe) -and $StampSha -eq $Sha) {
  Step "Already on $Ref ($Short - $Subject)"
  Info 'Nothing to build. Use -Force to rebuild anyway.'
  exit 0
}

Step "Checking out $Short - $Subject"
# --force: a prior build leaves its +dev version stamp in Cargo.toml/Cargo.lock.
RunGit @('-C', $SrcDir, 'checkout', '--quiet', '--force', '--detach', $Sha) | Out-Null
RunGit @('-C', $SrcDir, 'reset', '--hard', '--quiet', $Sha) | Out-Null
RunGit @('-C', $SrcDir, 'clean', '-qfd') | Out-Null

Set-Location $SrcDir

# ghostty-vt's build script runs the Zig that mise.toml pins.
function PinZig {
  if ($env:ZIG) { return }
  $mise = (Get-Command mise -ErrorAction SilentlyContinue).Source
  $wingetMise = Join-Path $env:LOCALAPPDATA 'Microsoft\WinGet\Links\mise.exe'
  if (-not $mise -and (Test-Path $wingetMise)) { $mise = $wingetMise }
  if ($mise) {
    Run ('"' + $mise + '" trust "' + $SrcDir + '"')
    Run ('"' + $mise + '" install zig')
    $env:ZIG = ([string](& $mise which zig)).Trim()
    Step ('Pinned ZIG=' + $env:ZIG)
  } elseif (-not (Get-Command zig -ErrorAction SilentlyContinue)) {
    throw 'ghostty-vt needs Zig 0.16.0: install mise (winget install jdx.mise) or set ZIG to a zig.exe'
  }
}

# KEY=VALUE lines, as bash sources them; a later file overrides an earlier one.
function ReadNames([string[]] $Files) {
  $names = @{}
  foreach ($file in $Files) {
    foreach ($line in Get-Content $file) {
      if ($line -match '^([A-Z][A-Z0-9_]*)=(.*)$') {
        $names[$Matches[1]] = $Matches[2].Trim().Trim('"')
      }
    }
  }
  return $names
}

$Utf8 = New-Object System.Text.UTF8Encoding $false

# dev-version.sh's stamp, for a machine without bash: the package's first version line, and its
# Cargo.lock entry, since the build runs --locked.
function StampVersion($Package, $Toml, $Suffix) {
  # Absolute: .NET resolves a relative path against the process's directory, not Set-Location's.
  $Toml = Join-Path $SrcDir $Toml
  $lockPath = Join-Path $SrcDir 'Cargo.lock'
  $text = [IO.File]::ReadAllText($Toml)
  $m = [regex]::Match($text, '(?m)^version = "([^"+]*)[^"]*"')
  if (-not $m.Success) { throw "$Toml has no version line" }
  $new = $m.Groups[1].Value + $Suffix
  [IO.File]::WriteAllText($Toml, $text.Remove($m.Index, $m.Length).Insert($m.Index, 'version = "' + $new + '"'), $Utf8)
  $lock = [IO.File]::ReadAllText($lockPath)
  $pattern = '(?m)^(name = "' + [regex]::Escape($Package) + '"\r?\n)version = "[^"]*"'
  if (-not [regex]::IsMatch($lock, $pattern)) { throw "Cargo.lock has no $Package entry" }
  [IO.File]::WriteAllText($lockPath, [regex]::Replace($lock, $pattern, '${1}version = "' + $new + '"'), $Utf8)
  return $new
}

# Windows groups the taskbar and routes toasts by the shortcut's AUMID, as the NSIS installer sets it.
function SetShortcutAumid($Lnk, $Id) {
  if (-not ('HlDev.Aumid' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Runtime.InteropServices.ComTypes;
namespace HlDev {
  // PreserveSig: without it .NET reads each int return as an implicit HRESULT plus a retval
  // argument, and every call passes the wrong arguments.
  [ComImport, Guid("886D8EEB-8CF2-4446-8D02-CDBA1DBDCF99"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
  interface IPropertyStore {
    [PreserveSig] int GetCount(out uint count);
    [PreserveSig] int GetAt(uint index, out PropertyKey key);
    [PreserveSig] int GetValue(ref PropertyKey key, IntPtr value);
    [PreserveSig] int SetValue(ref PropertyKey key, ref PropVariant value);
    [PreserveSig] int Commit();
  }
  [StructLayout(LayoutKind.Sequential, Pack = 4)]
  struct PropertyKey { public Guid Fmtid; public uint Pid; }
  [StructLayout(LayoutKind.Explicit)]
  struct PropVariant { [FieldOffset(0)] public ushort Vt; [FieldOffset(8)] public IntPtr Ptr; }
  [ComImport, Guid("00021401-0000-0000-C000-000000000046")]
  class ShellLink { }
  public static class Aumid {
    // System.AppUserModel.ID, set through the link's own property store and saved, as NSIS does.
    public static void Set(string lnk, string id) {
      object link = new ShellLink();
      IntPtr text = Marshal.StringToCoTaskMemUni(id);
      try {
        ((IPersistFile)link).Load(lnk, 2);
        PropertyKey key = new PropertyKey { Fmtid = new Guid("9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3"), Pid = 5 };
        PropVariant value = new PropVariant { Vt = 31, Ptr = text };
        IPropertyStore store = (IPropertyStore)link;
        Marshal.ThrowExceptionForHR(store.SetValue(ref key, ref value));
        Marshal.ThrowExceptionForHR(store.Commit());
        ((IPersistFile)link).Save(lnk, true);
      } finally {
        Marshal.FreeCoTaskMem(text);
        Marshal.ReleaseComObject(link);
      }
    }
  }
}
'@
  }
  [HlDev.Aumid]::Set($Lnk, $Id)
  $item = (New-Object -ComObject Shell.Application).NameSpace((Split-Path $Lnk)).ParseName((Split-Path $Lnk -Leaf))
  $got = [string]$item.ExtendedProperty('System.AppUserModel.ID')
  if ($got -ne $Id) { throw "the shortcut's AUMID reads back as '$got', not '$Id'" }
}

$namesDev = 'packaging\desktop\names.dev.env'
if (-not (Test-Path $namesDev)) { throw "$Short predates the GPUI dev install (no $namesDev)" }
$n = ReadNames @('packaging\desktop\names.env', $namesDev)
if ($n.IDENTIFIER -ne $AppId) { throw "names.dev.env's profile is $($n.IDENTIFIER), not $AppId" }
$version = if ($NoVersionSuffix) {
  [regex]::Match((Get-Content 'crates\hyprlayer-desktop\Cargo.toml' -Raw), '(?m)^version = "([^"]*)"').Groups[1].Value
} else {
  $suffix = "+dev.$Commits.$Short"
  StampVersion 'hyprlayer-server' 'crates\hyprlayer-server\Cargo.toml' $suffix | Out-Null
  StampVersion 'hyprlayer-desktop' 'crates\hyprlayer-desktop\Cargo.toml' $suffix
}

PinZig
Step "Building $($n.PRODUCT_NAME) $version (release profile, no packaged feature)"
Info "target dir: $TargetDir - first run is a cold build, later runs are incremental"
$env:CARGO_TARGET_DIR = $TargetDir
$env:HYPRLAYER_DESKTOP_IDENTIFIER = $n.IDENTIFIER
# A static CRT, as scripts/desktop/compile.sh builds it, so neither exe needs the VC++ redistributable.
$env:RUSTFLAGS = (([string]$env:RUSTFLAGS) + ' -C target-feature=+crt-static').Trim()
Run ('cargo build --release --locked --target ' + $Triple + ' -p hyprlayer-desktop')
Run ('cargo build --release --locked --target ' + $Triple + ' -p hyprlayer-server')
$bin = Join-Path $TargetDir "$Triple\release"

$installDir = Join-Path $Prefix ([IO.Path]::GetFileNameWithoutExtension($n.WINDOWS_EXE))
$exe = Join-Path $installDir $n.WINDOWS_EXE
$icon = Join-Path $installDir ($n.PRODUCT_NAME + '.ico')
$lnkPath = Join-Path $StartMenu ($n.PRODUCT_NAME + '.lnk')
$aumidKey = 'HKCU:\Software\Classes\AppUserModelId\' + $n.IDENTIFIER

Step "Installing to $installDir"
New-Item -ItemType Directory -Force -Path $installDir | Out-Null
# Windows renames a running exe but will not overwrite it, and the server outlives the app.
foreach ($pair in @(@('hyprlayer-native.exe', $exe), @('hyprlayer-server.exe', (Join-Path $installDir 'hyprlayer-server.exe')))) {
  $target = $pair[1]
  Remove-Item "$target.old" -Force -ErrorAction SilentlyContinue
  Copy-Item -Force (Join-Path $bin $pair[0]) "$target.new"
  if (Test-Path $target) { Move-Item -Force $target "$target.old" }
  Move-Item -Force "$target.new" $target
  Remove-Item "$target.old" -Force -ErrorAction SilentlyContinue
  if (Test-Path "$target.old") { Warn "$target is running; the old exe is parked at $target.old and clears on the next run" }
}
$iconSrc = 'packaging\desktop\icons\icon.ico'
Copy-Item -Force $iconSrc $icon

New-Item -Force -Path $aumidKey | Out-Null
New-ItemProperty -Force -Path $aumidKey -Name DisplayName -Value $n.PRODUCT_NAME | Out-Null
New-ItemProperty -Force -Path $aumidKey -Name IconUri -Value $icon | Out-Null

New-Item -ItemType Directory -Force -Path $StartMenu | Out-Null
$ws = New-Object -ComObject WScript.Shell
$lnk = $ws.CreateShortcut($lnkPath)
$lnk.TargetPath = $exe
$lnk.WorkingDirectory = $installDir
$lnk.IconLocation = "$icon,0"
$lnk.Description = $n.DESCRIPTION
$lnk.Save()
SetShortcutAumid $lnkPath $n.IDENTIFIER

[ordered]@{ InstallDir = $installDir; Exe = $exe; Shortcut = $lnkPath; AumidKey = $aumidKey } |
  ConvertTo-Json | Set-Content -Path $Manifest -Encoding ASCII
Set-Content -Path $Stamp -Value $Sha -Encoding ASCII

Step "Installed $($n.PRODUCT_NAME) $version"
Info "commit    $Short - $Subject"
Info "path      $exe"
Info "launch    `"$($n.PRODUCT_NAME)`" in the Start menu (AUMID $($n.IDENTIFIER))"
Info "data      $DataDir  (separate from the released app)"
if ($Repo) { Info "refresh   $Repo\scripts\dev-install-windows.ps1" }
else { Info ('refresh   ' + $Bootstrap) }
