#requires -Version 5
# Keep this BOM-less script ASCII for PowerShell 5.1.

[CmdletBinding()]
param(
  [string] $Ref = 'origin/main',
  [switch] $Force,
  [switch] $NoFetch,
  [switch] $NoVersionSuffix,
  [switch] $Uninstall,
  # The GPUI desktop ("Hyprlayer Dev GPUI") instead of the Tauri app, on the same profile.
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
  if ((Test-Path (Join-Path $candidate '.git')) -and (Test-Path (Join-Path $candidate 'src-tauri'))) {
    $Repo = $candidate
  }
}

$CacheDir  = if ($env:HYPRLAYER_DEV_CACHE) { $env:HYPRLAYER_DEV_CACHE } else { Join-Path $env:USERPROFILE '.hyprlayer-dev' }
$SrcDir    = Join-Path $CacheDir 'src'
$TargetDir = Join-Path $CacheDir 'target'
$Stamp     = Join-Path $CacheDir 'installed'

$Prefix   = if ($env:HYPRLAYER_DEV_PREFIX) { $env:HYPRLAYER_DEV_PREFIX } else { Join-Path $env:LOCALAPPDATA 'Programs' }
$AppId    = 'ai.brightblock.hyprlayer.main'
$AppName  = 'Hyprlayer Dev'
$BinName  = 'Hyprlayer-Dev'

$InstallDir   = Join-Path $Prefix $BinName
$InstalledExe = Join-Path $InstallDir "$BinName.exe"
# supervisor.rs spawns the server from beside the app binary.
$InstalledServer = Join-Path $InstallDir 'hyprlayer-server.exe'
$StartMenu    = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs'
$Shortcut     = Join-Path $StartMenu "$AppName.lnk"
$DataDir      = Join-Path $env:APPDATA $AppId
$WebviewDir   = Join-Path $env:LOCALAPPDATA $AppId

# -Gpui takes its names from packaging/desktop/names.dev.env at the built commit. The manifest
# records what it installed, so -Uninstall needs no checkout.
$GpuiStamp    = Join-Path $CacheDir 'installed-gpui'
$GpuiManifest = Join-Path $CacheDir 'installed-gpui.json'
$GpuiTriple   = 'x86_64-pc-windows-msvc'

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

function GetUserPath {
  $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $false)
  try {
    if (-not $key) { return @{ Value = ''; Kind = [Microsoft.Win32.RegistryValueKind]::ExpandString } }
    $raw = $key.GetValue('Path', $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
    if ($null -eq $raw) { return @{ Value = ''; Kind = [Microsoft.Win32.RegistryValueKind]::ExpandString } }
    return @{ Value = [string]$raw; Kind = $key.GetValueKind('Path') }
  } finally { if ($key) { $key.Close() } }
}

function SetUserPath($value, $kind) {
  $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
  try { $key.SetValue('Path', $value, $kind) } finally { if ($key) { $key.Close() } }
  try {
    if (-not ('Win32.EnvBroadcast' -as [type])) {
      Add-Type -Namespace Win32 -Name EnvBroadcast -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("user32.dll", SetLastError = true, CharSet = System.Runtime.InteropServices.CharSet.Auto)]
public static extern System.IntPtr SendMessageTimeout(System.IntPtr hWnd, uint Msg, System.UIntPtr wParam, string lParam, uint fuFlags, uint uTimeout, out System.UIntPtr lpdwResult);
'@
    }
    $result = [System.UIntPtr]::Zero
    [Win32.EnvBroadcast]::SendMessageTimeout([System.IntPtr]0xffff, 0x1A, [System.UIntPtr]::Zero, 'Environment', 2, 5000, [ref]$result) | Out-Null
  } catch {
    Warn 'could not broadcast the PATH change; open a new terminal or sign out and back in'
  }
}

function PathEntries($value) {
  return @($value -split ';' | Where-Object { $_ -ne '' })
}

function AddToUserPath($dir) {
  $current = GetUserPath
  $entries = PathEntries $current.Value
  $already = $entries | Where-Object {
    [System.Environment]::ExpandEnvironmentVariables($_).TrimEnd('\') -ieq $dir.TrimEnd('\')
  }
  if ($already) { return $false }
  $joined = (@($entries) + $dir) -join ';'
  SetUserPath $joined $current.Kind
  return $true
}

function RemoveFromUserPath($dir) {
  $current = GetUserPath
  $entries = PathEntries $current.Value
  $kept = @($entries | Where-Object {
    [System.Environment]::ExpandEnvironmentVariables($_).TrimEnd('\') -ine $dir.TrimEnd('\')
  })
  if ($kept.Count -eq $entries.Count) { return $false }
  SetUserPath ($kept -join ';') $current.Kind
  return $true
}

function ReadGpuiManifest {
  if (-not (Test-Path $GpuiManifest)) { return $null }
  return (Get-Content $GpuiManifest -Raw | ConvertFrom-Json)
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

if ($Uninstall -and $Gpui) {
  Step 'Removing the GPUI dev install'
  $m = ReadGpuiManifest
  if ($m) {
    StopProcessesUnder $m.InstallDir
    foreach ($p in @($m.InstallDir, $m.Shortcut, $m.AumidKey)) {
      if (Test-Path $p) { RemoveWithRetry $p }
    }
  }
  foreach ($p in @($GpuiManifest, $GpuiStamp)) {
    if (Test-Path $p) { Remove-Item -Force $p }
  }
  Info 'Kept (delete by hand if you want a clean slate; the Tauri dev install shares them):'
  Info "  build cache  $CacheDir"
  Info "  app data     $DataDir"
  exit 0
}

if ($Uninstall) {
  Step "Removing $AppName"
  foreach ($p in @($InstallDir, $Shortcut, $Stamp)) {
    if (Test-Path $p) { Remove-Item -Recurse -Force $p; Info "removed $p" }
  }
  if (RemoveFromUserPath $InstallDir) { Info "removed $InstallDir from the user PATH" }
  Info 'Kept (delete by hand if you want a clean slate):'
  Info "  build cache  $CacheDir"
  Info "  app data     $DataDir"
  Info "  webview      $WebviewDir"
  exit 0
}

$Tools = if ($Gpui) { @('git', 'cargo') } else { @('git', 'cargo', 'pnpm', 'node') }
foreach ($tool in $Tools) {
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

if ($Gpui) {
  $Stamp = $GpuiStamp
  $m = ReadGpuiManifest
  $InstalledExe = if ($m) { $m.Exe } else { Join-Path $CacheDir 'no-gpui-install' }
}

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

# ghostty-vt's build script runs the Zig that mise.toml pins. The sidecar build finds it
# through mise for its own compile only, and tauri's compile of the app reruns that build
# script under other RUSTFLAGS, so it must reach this process too.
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

function InstallGpui {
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
  Run ('cargo build --release --locked --target ' + $GpuiTriple + ' -p hyprlayer-desktop')
  Run ('cargo build --release --locked --target ' + $GpuiTriple + ' -p hyprlayer-server')
  $bin = Join-Path $TargetDir "$GpuiTriple\release"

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
  Copy-Item -Force 'src-tauri\icons\icon.ico' $icon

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
    ConvertTo-Json | Set-Content -Path $GpuiManifest -Encoding ASCII
  Set-Content -Path $Stamp -Value $Sha -Encoding ASCII

  Step "Installed $($n.PRODUCT_NAME) $version"
  Info "commit    $Short - $Subject"
  Info "path      $exe"
  Info "launch    `"$($n.PRODUCT_NAME)`" in the Start menu (AUMID $($n.IDENTIFIER))"
  Info "data      $DataDir  (the Tauri dev install's profile, separate from the released app)"
  if ($Repo) { Info "refresh   $Repo\scripts\dev-install-windows.ps1 -Gpui" }
  else { Info ('refresh   ' + $Bootstrap + ' -Gpui') }
}

if ($Gpui) {
  InstallGpui
  exit 0
}

# package.json only bumps in the release commit, so a build off untagged main would
# report the *previous* release and the updater would offer an upgrade to the one it
# already contains. Take the newest tag instead, and keep the sha as build metadata
# ('+', not '-') so semver reads it as equal to that release rather than older. The
# commit count before the sha is what lets the app order two dev builds.
$Version = (Get-Content (Join-Path $SrcDir 'package.json') -Raw | ConvertFrom-Json).version
$LatestTag = GitLine @('-C', $SrcDir, 'tag', '--list', 'v[0-9]*', '--sort=-v:refname')
if ($LatestTag) {
  $tagVersion = $LatestTag.TrimStart('v')
  if ([version]$tagVersion -gt [version]$Version) { $Version = $tagVersion }
}
$BuildVersion = if ($NoVersionSuffix) { $Version } else { "$Version+dev.$Commits.$Short" }

$Overlay = 'src-tauri/tauri.devinstall.conf.json'
$OverlayJs = Join-Path $CacheDir 'overlay.js'
Set-Content -Path $OverlayJs -Encoding ASCII -Value @'
const fs = require("fs");
const conf = JSON.parse(fs.readFileSync("src-tauri/tauri.windows.conf.json", "utf8"));
const windows = conf.app && conf.app.windows;
if (!Array.isArray(windows) || !windows.length) {
  throw new Error("tauri.windows.conf.json has no app.windows to carry over");
}
const w = windows[0];
if (w.decorations !== false) {
  throw new Error("expected decorations:false - did the window config move?");
}
fs.writeFileSync("src-tauri/tauri.devinstall.conf.json", JSON.stringify({
  $schema: "https://schema.tauri.app/config/2",
  productName: process.env.APP_NAME,
  identifier: process.env.APP_ID,
  version: process.env.BUILD_VERSION,
  app: { windows: [{ ...w, title: process.env.APP_NAME }, ...windows.slice(1)] },
  bundle: { createUpdaterArtifacts: false },
}, null, 2) + "\n");

// The app reports the workspace version; without this a dev build claims to be
// the release it descends from.
const manifest = fs.readFileSync("Cargo.toml", "utf8");
// Exactly one, not at least one: `replace` without /g rewrites the *first*
// match, so a second `version = "..."` at column 0 would silently send this
// to the wrong line.
const hits = manifest.match(/^version = ".*"$/gm) || [];
if (hits.length !== 1) {
  throw new Error("expected exactly one workspace version line in Cargo.toml, found " + hits.length);
}
fs.writeFileSync(
  "Cargo.toml",
  manifest.replace(/^version = ".*"$/m, 'version = "' + process.env.BUILD_VERSION + '"'),
);

// The server is versioned apart from the app, and its version keys the remote
// install directory: without the same +dev suffix it collides with the release.
const serverToml = "crates/hyprlayer-server/Cargo.toml";
const server = fs.readFileSync(serverToml, "utf8");
const serverHits = server.match(/^version = ".*"$/gm) || [];
if (serverHits.length !== 1) {
  throw new Error("expected exactly one version line in " + serverToml + ", found " + serverHits.length);
}
const plus = process.env.BUILD_VERSION.indexOf("+");
const suffix = plus === -1 ? "" : process.env.BUILD_VERSION.slice(plus);
fs.writeFileSync(
  serverToml,
  server.replace(/^version = "([^"+]*)[^"]*"$/m, (_, base) => 'version = "' + base + suffix + '"'),
);
'@

$env:APP_NAME = $AppName
$env:APP_ID = $AppId
$env:BUILD_VERSION = $BuildVersion
Run ('node "' + $OverlayJs + '"')

Step 'pnpm install (frozen lockfile)'
Run 'pnpm install --frozen-lockfile'

if (-not $env:RC) {
  $rc = Get-ChildItem 'C:\Program Files (x86)\Windows Kits\10\bin' -Recurse -Filter rc.exe -ErrorAction SilentlyContinue |
    Where-Object { $_.FullName -like '*\x64\*' } |
    Sort-Object FullName -Descending | Select-Object -First 1
  if ($rc) { $env:RC = $rc.FullName; Step ('Pinned RC=' + $env:RC) }
  else { Warn 'rc.exe not found under Windows Kits; winres may fail' }
}

PinZig

Step "Building $AppName $BuildVersion (release profile, no bundler)"
Remove-Item Env:TAURI_SIGNING_PRIVATE_KEY -ErrorAction SilentlyContinue
Remove-Item Env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD -ErrorAction SilentlyContinue
Info "target dir: $TargetDir - first run is a cold build, later runs are incremental"
$env:CARGO_TARGET_DIR = $TargetDir
Run ('pnpm tauri build --no-bundle --config "' + $Overlay + '"')

$BuiltExe = Join-Path $TargetDir 'release\Hyprlayer.exe'
if (-not (Test-Path $BuiltExe)) { throw "expected binary not found: $BuiltExe" }
# --no-bundle does no bundling, so nothing installs the sidecar; without this the
# app starts, finds no server beside it, and dies in the ENOENT dialog.
$BuiltServer = Join-Path $TargetDir 'release\hyprlayer-server.exe'
if (-not (Test-Path $BuiltServer)) {
  throw "expected server not found: $BuiltServer - did beforeBuildCommand run?"
}

Step "Installing to $InstallDir"
New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null

$Staged = "$InstalledExe.new"
$Parked = "$InstalledExe.old"
Remove-Item $Parked -Force -ErrorAction SilentlyContinue
Copy-Item -Force $BuiltExe $Staged
if (Test-Path $InstalledExe) { Move-Item -Force $InstalledExe $Parked }
Move-Item -Force $Staged $InstalledExe
Remove-Item $Parked -Force -ErrorAction SilentlyContinue
if (Test-Path $Parked) { Warn "$AppName is running; the old exe is parked at $Parked and clears on the next run" }

# The server is a deliberate orphan and outlives the app, so it is more likely
# than the app to be running here. Same park-and-swap.
$ServerStaged = "$InstalledServer.new"
$ServerParked = "$InstalledServer.old"
Remove-Item $ServerParked -Force -ErrorAction SilentlyContinue
Copy-Item -Force $BuiltServer $ServerStaged
if (Test-Path $InstalledServer) { Move-Item -Force $InstalledServer $ServerParked }
Move-Item -Force $ServerStaged $InstalledServer
Remove-Item $ServerParked -Force -ErrorAction SilentlyContinue
if (Test-Path $ServerParked) {
  Warn "a hyprlayer-server is still running; the old exe is parked at $ServerParked - run ``hyprlayer-server stop`` and rerun"
}

if (AddToUserPath $InstallDir) {
  Info "added $InstallDir to the user PATH"
}
if (($env:Path -split ';') -notcontains $InstallDir) { $env:Path = "$env:Path;$InstallDir" }

New-Item -ItemType Directory -Force -Path $StartMenu | Out-Null
$ws = New-Object -ComObject WScript.Shell
$lnk = $ws.CreateShortcut($Shortcut)
$lnk.TargetPath = $InstalledExe
$lnk.WorkingDirectory = $InstallDir
$lnk.IconLocation = "$InstalledExe,0"
$lnk.Description = 'Hyprlayer built from origin/main - testing build, not the release'
$lnk.Save()

Set-Content -Path $Stamp -Value $Sha -Encoding ASCII

Step "Installed $AppName $BuildVersion"
Info "commit    $Short - $Subject"
Info "path      $InstalledExe"
Info "launch    $BinName   (or `"$AppName`" in the Start menu)"
Info "data      $DataDir  (separate from the released app)"
if ($Repo) { Info "refresh   $Repo\scripts\dev-install-windows.ps1" }
else { Info ('refresh   ' + $Bootstrap) }
