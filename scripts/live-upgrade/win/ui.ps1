# Runs inside the desktop session (through task.ps1): ui.ps1 <verb> <out file> [args]
#   shot <png>                 the whole screen
#   list <txt>                 the app window's accessible elements: type, name, centre
#   click <txt> <name regex>   a real mouse click on the first matching element
#   clickat <txt> <x> <y>      a real mouse click at screen pixels
#   close <txt>                closes the app window, as its X does
#   type <txt> <text>          types text and Enter into the focused element
param([string]$Verb, [string]$Out, [string]$A, [string]$B)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms, System.Drawing, UIAutomationClient, UIAutomationTypes
Add-Type -Name Native -Namespace HL -MemberDefinition @'
[DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
[DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
[DllImport("user32.dll")] public static extern void mouse_event(uint flags, uint dx, uint dy, uint data, UIntPtr extra);
[DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hWnd);
[DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr hWnd, int cmd);
'@
[HL.Native]::SetProcessDPIAware() | Out-Null

function Get-AppWindow {
  $p = Get-Process Hyprlayer -ErrorAction SilentlyContinue |
    Where-Object { $_.Path -like "$env:LOCALAPPDATA\Hyprlayer\*" -and $_.MainWindowHandle -ne 0 } | Select-Object -First 1
  if (-not $p) { throw 'no Hyprlayer window' }
  [HL.Native]::ShowWindow($p.MainWindowHandle, 9) | Out-Null
  [HL.Native]::SetForegroundWindow($p.MainWindowHandle) | Out-Null
  [System.Windows.Automation.AutomationElement]::FromHandle($p.MainWindowHandle)
}
function Get-Elements {
  $all = (Get-AppWindow).FindAll([System.Windows.Automation.TreeScope]::Descendants, [System.Windows.Automation.Condition]::TrueCondition)
  foreach ($e in $all) {
    $r = $e.Current.BoundingRectangle
    if ($e.Current.Name -and -not $r.IsEmpty -and $r.Width -gt 0) {
      [pscustomobject]@{
        Type = $e.Current.ControlType.ProgrammaticName -replace '^ControlType\.'
        Name = $e.Current.Name
        X    = [int]($r.X + $r.Width / 2)
        Y    = [int]($r.Y + $r.Height / 2)
      }
    }
  }
}
function Invoke-Click([int]$x, [int]$y) {
  [HL.Native]::SetCursorPos($x, $y) | Out-Null
  Start-Sleep -Milliseconds 150
  [HL.Native]::mouse_event(2, 0, 0, 0, [UIntPtr]::Zero)
  [HL.Native]::mouse_event(4, 0, 0, 0, [UIntPtr]::Zero)
}

try {
  switch ($Verb) {
    'shot' {
      # PowerShell names are case-insensitive: $b would be the [string]$B parameter.
      $screen = [System.Windows.Forms.SystemInformation]::VirtualScreen
      $img = New-Object System.Drawing.Bitmap $screen.Width, $screen.Height
      $g = [System.Drawing.Graphics]::FromImage($img)
      $g.CopyFromScreen($screen.Location, [System.Drawing.Point]::Empty, $screen.Size)
      $img.Save($Out, [System.Drawing.Imaging.ImageFormat]::Png)
    }
    'list' {
      # WebView2 builds its accessibility tree only once a client asks.
      Get-Elements | Out-Null
      Start-Sleep 2
      Get-Elements | ForEach-Object { "$($_.Type)`t$($_.X),$($_.Y)`t$($_.Name)" } | Set-Content $Out -Encoding utf8
    }
    'click' {
      Get-Elements | Out-Null
      Start-Sleep 1
      $hit = Get-Elements | Where-Object { $_.Name -match $A } | Sort-Object { $_.Type -ne 'Button' } | Select-Object -First 1
      if (-not $hit) { throw "nothing named $A" }
      Invoke-Click $hit.X $hit.Y
      "clicked $($hit.Type) '$($hit.Name)' at $($hit.X),$($hit.Y)" | Set-Content $Out -Encoding utf8
    }
    'type' {
      Get-AppWindow | Out-Null
      Start-Sleep -Milliseconds 500
      # SendKeys reads these as operators unless braced.
      [System.Windows.Forms.SendKeys]::SendWait(($A -replace '([+^%~(){}\[\]])', '{$1}') + '{ENTER}')
      "typed $A" | Set-Content $Out -Encoding utf8
    }
    'close' {
      Get-Process Hyprlayer | Where-Object Path -like "$env:LOCALAPPDATA\Hyprlayer\*" | ForEach-Object { [void]$_.CloseMainWindow() }
      'closed' | Set-Content $Out -Encoding utf8
    }
    'clickat' {
      Get-AppWindow | Out-Null
      Invoke-Click ([int]$A) ([int]$B)
      "clicked at $A,$B" | Set-Content $Out -Encoding utf8
    }
    default { throw "unknown verb $Verb" }
  }
}
catch {
  "ERROR: $_" | Set-Content "$Out.error" -Encoding utf8
  exit 1
}
