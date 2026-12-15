#requires -Version 5
# Keep this BOM-less script ASCII for PowerShell 5.1.
# The steps of `cargo xtask dev-install` (xtask/src/dev_install.rs) that need COM or CIM, run on Windows:
#   -Phase shortcut -Exe <exe> -Icon <ico> -Shortcut <lnk> -Id <aumid> -Name <product> -Description <text>
#       registers the AUMID and makes the Start-menu shortcut that carries it, as the NSIS installer does
#   -Phase stop -Dir <dir>
#       stops every process running from <dir>: the app, its server, a parked server
param(
  [Parameter(Mandatory = $true)][ValidateSet('shortcut', 'stop')][string] $Phase,
  [string] $Exe = '',
  [string] $Icon = '',
  [string] $Shortcut = '',
  [string] $Id = '',
  [string] $Name = '',
  [string] $Description = '',
  [string] $Dir = ''
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

function Info($m) { Write-Host ('    ' + $m) }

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

# Windows groups the taskbar and routes toasts by the shortcut's AUMID.
function SetShortcutAumid($Lnk, $AppId) {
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
  [HlDev.Aumid]::Set($Lnk, $AppId)
  $item = (New-Object -ComObject Shell.Application).NameSpace((Split-Path $Lnk)).ParseName((Split-Path $Lnk -Leaf))
  $got = [string]$item.ExtendedProperty('System.AppUserModel.ID')
  if ($got -ne $AppId) { throw "the shortcut's AUMID reads back as '$got', not '$AppId'" }
}

if ($Phase -eq 'stop') {
  if (-not $Dir) { throw '-Phase stop needs -Dir' }
  StopProcessesUnder $Dir
  exit 0
}

foreach ($p in @('Exe', 'Icon', 'Shortcut', 'Id', 'Name')) {
  if (-not (Get-Variable $p -ValueOnly)) { throw "-Phase shortcut needs -$p" }
}
$aumidKey = 'HKCU:\Software\Classes\AppUserModelId\' + $Id
New-Item -Force -Path $aumidKey | Out-Null
New-ItemProperty -Force -Path $aumidKey -Name DisplayName -Value $Name | Out-Null
New-ItemProperty -Force -Path $aumidKey -Name IconUri -Value $Icon | Out-Null

New-Item -ItemType Directory -Force -Path (Split-Path $Shortcut) | Out-Null
$ws = New-Object -ComObject WScript.Shell
$lnk = $ws.CreateShortcut($Shortcut)
$lnk.TargetPath = $Exe
$lnk.WorkingDirectory = (Split-Path $Exe)
$lnk.IconLocation = "$Icon,0"
$lnk.Description = $Description
$lnk.Save()
SetShortcutAumid $Shortcut $Id
