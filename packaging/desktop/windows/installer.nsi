; The GPUI desktop's per-user installer. It takes over the Tauri app's install: the same dir, uninstall key and
; updater arguments, so Tauri's updater and the GPUI updater both run it as `setup.exe /P /R /UPDATE [/ARGS ...]`.
;   /P passive (progress only), /R relaunch when done (with /P or /S), /UPDATE an update; /ARGS is ignored.
; scripts/builders/windows/package-desktop.sh fills the placeholders through scripts/desktop/render.sh.
Unicode true
ManifestDPIAware true
SetCompressor /SOLID lzma
RequestExecutionLevel user
; makensis writes the uninstaller itself, so only it can hand it to the signer before packing it.
!ifdef SIGN_SCRIPT
  !uninstfinalize 'bash "${SIGN_SCRIPT}" "%1"' = 0
!endif

!include MUI2.nsh
!include FileFunc.nsh
!include LogicLib.nsh
!include Win\COM.nsh
!include Win\Propkey.nsh

!define PRODUCT "@PRODUCT_NAME@"
!define EXE "@WINDOWS_EXE@"
!define ICON "@PRODUCT_NAME@.ico"
!define IDENTIFIER "@IDENTIFIER@"
!define VERSION "@VERSION@"
!define UNINSTKEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\@WINDOWS_UNINSTALL_KEY@"
; Tauri keeps the install dir here, as the default value.
!define PRODUCTKEY "Software\@PUBLISHER@\@PRODUCT_NAME@"
!define AUMIDKEY "Software\Classes\AppUserModelId\@IDENTIFIER@"
!define MARKERDIR "$LOCALAPPDATA\@WINDOWS_MARKER_DIR@"

Name "${PRODUCT}"
OutFile "@OUTFILE@"
InstallDir "$LOCALAPPDATA\${PRODUCT}"
VIProductVersion "@VIVERSION@"
VIAddVersionKey "ProductName" "${PRODUCT}"
VIAddVersionKey "FileDescription" "@DISPLAY_NAME@"
VIAddVersionKey "CompanyName" "BrightBlock"
VIAddVersionKey "LegalCopyright" "BrightBlock"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"

Var Passive
Var Update
Var Step

!define MUI_ICON "@SRCDIR@\${ICON}"
!define MUI_UNICON "@SRCDIR@\${ICON}"
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_RUN
!define MUI_FINISHPAGE_RUN_FUNCTION Relaunch
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
!insertmacro MUI_PAGE_FINISH
!define MUI_PAGE_CUSTOMFUNCTION_PRE un.SkipIfPassive
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

; Runs a PowerShell one-liner. Win32_Process, not Get-Process: this 32-bit installer cannot read a
; 64-bit process's module path, and WMI reports it either way.
!macro PowerShell command
  nsExec::Exec `powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command "${command}"`
  Pop $0
!macroend

!define /ifndef SLGP_RAWPATH 0x4

; Leaves $0 an IShellLink loaded from lnk and $1 its IPersistFile, or $0 zero; $2 is the link's target.
!macro LoadShortcut lnk
  StrCpy $2 ""
  !insertmacro ComHlpr_CreateInProcInstance ${CLSID_ShellLink} ${IID_IShellLink} r0 ""
  ${If} $0 P<> 0
    ${IUnknown::QueryInterface} $0 '("${IID_IPersistFile}",.r1)'
    ${If} $1 P<> 0
      ${IPersistFile::Load} $1 '("${lnk}",${STGM_READWRITE})'
      ${IShellLink::GetPath} $0 '(.r2,${NSIS_MAX_STRLEN},0,${SLGP_RAWPATH})'
    ${Else}
      ${IUnknown::Release} $0 ""
      StrCpy $0 0
    ${EndIf}
  ${EndIf}
!macroend

!macro ReleaseShortcut
  ${If} $0 P<> 0
    ${IUnknown::Release} $1 ""
    ${IUnknown::Release} $0 ""
  ${EndIf}
!macroend

; Points an existing shortcut at this install's icon and AUMID, if it targets this install's exe.
!macro RefreshShortcut lnk
  ${If} ${FileExists} "${lnk}"
    !insertmacro LoadShortcut "${lnk}"
    ${If} $0 P<> 0
        ${If} $2 == "$INSTDIR\${EXE}"
          ${IShellLink::SetIconLocation} $0 '("$INSTDIR\${ICON}",0)'
          ${IUnknown::QueryInterface} $0 '("${IID_IPropertyStore}",.r3)'
          ${If} $3 P<> 0
            System::Call 'Oleaut32::SysAllocString(w "${IDENTIFIER}") i.r4'
            System::Call '*${SYSSTRUCT_PROPERTYKEY}(${PKEY_AppUserModel_ID})p.r5'
            System::Call '*${SYSSTRUCT_PROPVARIANT}(${VT_BSTR},,&i4 $4)p.r6'
            ${IPropertyStore::SetValue} $3 '($5,$6)'
            ${IPropertyStore::Commit} $3 ""
            System::Call 'Oleaut32::SysFreeString($4)'
            System::Free $5
            System::Free $6
            ${IUnknown::Release} $3 ""
          ${EndIf}
          ${IPersistFile::Save} $1 '("${lnk}",1)'
        ${EndIf}
    ${EndIf}
    !insertmacro ReleaseShortcut
  ${EndIf}
!macroend

; Deletes a shortcut only if it targets this install's exe.
!macro DeleteShortcut lnk
  ${If} ${FileExists} "${lnk}"
    !insertmacro LoadShortcut "${lnk}"
    !insertmacro ReleaseShortcut
    ${If} $2 == "$INSTDIR\${EXE}"
      Delete "${lnk}"
    ${EndIf}
  ${EndIf}
!macroend

!macro WriteMarker text
  CreateDirectory "${MARKERDIR}"
  FileOpen $9 "${MARKERDIR}\update-result.txt" w
  FileWrite $9 "${text}$\r$\n"
  FileClose $9
!macroend

Function .onInit
  SetShellVarContext current
  SetRegView 64
  ${GetOptions} $CMDLINE "/P" $0
  ${IfNot} ${Errors}
    StrCpy $Passive 1
  ${EndIf}
  ${GetOptions} $CMDLINE "/UPDATE" $0
  ${IfNot} ${Errors}
    StrCpy $Update 1
  ${EndIf}
  ; Tauri's install dir, unless /D= named another.
  ${If} $INSTDIR == "$LOCALAPPDATA\${PRODUCT}"
    ReadRegStr $0 HKCU "${PRODUCTKEY}" ""
    ${IfThen} $0 != "" ${|} StrCpy $INSTDIR $0 ${|}
  ${EndIf}
FunctionEnd

Function SkipIfPassive
  ${IfThen} $Passive = 1 ${|} Abort ${|}
FunctionEnd

Function Relaunch
  ; The relaunched app waits for the old instance's lock instead of failing on it.
  System::Call 'Kernel32::SetEnvironmentVariable(t "HYPRLAYER_NATIVE_RELAUNCH", t "1")'
  Exec '"$INSTDIR\${EXE}"'
FunctionEnd

; /R relaunches only an unattended install; an interactive one offers Run on the finish page.
Function RelaunchIfAsked
  ${If} $Passive = 1
  ${OrIf} ${Silent}
    ${GetOptions} $CMDLINE "/R" $0
    ${IfNot} ${Errors}
    ${AndIf} ${FileExists} "$INSTDIR\${EXE}"
      Call Relaunch
    ${EndIf}
  ${EndIf}
FunctionEnd

Section Install
  SetOutPath $INSTDIR
  ${If} $Update = 1
    Delete "${MARKERDIR}\update-result.txt"
  ${EndIf}

  ; The updater quits right after starting this installer: wait for it, then stop what is left by path.
  StrCpy $Step "stop-app"
  System::Call 'Kernel32::SetEnvironmentVariable(t "HL_EXE", t "$INSTDIR\${EXE}")'
  !insertmacro PowerShell "$$ids = @(Get-CimInstance Win32_Process | Where-Object { $$_.ExecutablePath -eq $$env:HL_EXE } | ForEach-Object { $$_.ProcessId }); if ($$ids) { Wait-Process -Id $$ids -Timeout 30 -ErrorAction SilentlyContinue; Stop-Process -Id $$ids -Force -ErrorAction SilentlyContinue; Wait-Process -Id $$ids -Timeout 10 -ErrorAction SilentlyContinue }"
  Delete "$INSTDIR\${EXE}"
  ${If} ${FileExists} "$INSTDIR\${EXE}"
    Goto fail
  ${EndIf}

  ; The server outlives the app, so its exe is usually running, and Windows lets a running exe be renamed but
  ; not overwritten. Park it; the new app swaps servers when the parked one is idle.
  StrCpy $Step "park-server"
  Delete "$INSTDIR\hyprlayer-server.exe.old*"
  ${If} ${FileExists} "$INSTDIR\hyprlayer-server.exe"
    StrCpy $1 "$INSTDIR\hyprlayer-server.exe.old"
    ${If} ${FileExists} $1
      System::Call 'Kernel32::GetTickCount() i.r2'
      StrCpy $1 "$1-$2"
    ${EndIf}
    Rename "$INSTDIR\hyprlayer-server.exe" $1
    ${If} ${FileExists} "$INSTDIR\hyprlayer-server.exe"
      Goto fail
    ${EndIf}
  ${EndIf}

  StrCpy $Step "files"
  ClearErrors
  File "/oname=${EXE}" "@SRCDIR@\${EXE}"
  File "@SRCDIR@\hyprlayer-server.exe"
  File "@SRCDIR@\${ICON}"
  FileOpen $0 "$INSTDIR\install-source" w
  FileWrite $0 "nsis$\r$\n"
  FileClose $0
  WriteUninstaller "$INSTDIR\uninstall.exe"
  ${If} ${Errors}
    Goto fail
  ${EndIf}

  StrCpy $Step "registry"
  WriteRegStr HKCU "${PRODUCTKEY}" "" $INSTDIR
  WriteRegStr HKCU "${UNINSTKEY}" "MainBinaryName" "${EXE}"
  WriteRegStr HKCU "${UNINSTKEY}" "DisplayName" "@DISPLAY_NAME@"
  WriteRegStr HKCU "${UNINSTKEY}" "DisplayIcon" "$\"$INSTDIR\${ICON}$\""
  WriteRegStr HKCU "${UNINSTKEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTKEY}" "Publisher" "@PUBLISHER@"
  WriteRegStr HKCU "${UNINSTKEY}" "URLInfoAbout" "@HOMEPAGE@"
  WriteRegStr HKCU "${UNINSTKEY}" "InstallLocation" "$\"$INSTDIR$\""
  WriteRegStr HKCU "${UNINSTKEY}" "UninstallString" "$\"$INSTDIR\uninstall.exe$\""
  WriteRegStr HKCU "${UNINSTKEY}" "QuietUninstallString" "$\"$INSTDIR\uninstall.exe$\" /S"
  WriteRegDWORD HKCU "${UNINSTKEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTKEY}" "NoRepair" 1
  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  IntFmt $0 "0x%08X" $0
  WriteRegDWORD HKCU "${UNINSTKEY}" "EstimatedSize" $0
  ; Windows shows no toast for an AUMID nothing registered (ADR-0013's Notifications).
  WriteRegStr HKCU "${AUMIDKEY}" "DisplayName" "${PRODUCT}"
  WriteRegStr HKCU "${AUMIDKEY}" "IconUri" "$INSTDIR\${ICON}"

  ; An update keeps the user's shortcuts, as Tauri's does, but points them at the new icon.
  StrCpy $Step "shortcuts"
  ${If} $Update <> 1
  ${AndIfNot} ${FileExists} "$SMPROGRAMS\${PRODUCT}.lnk"
    CreateShortcut "$SMPROGRAMS\${PRODUCT}.lnk" "$INSTDIR\${EXE}"
  ${EndIf}
  !insertmacro RefreshShortcut "$SMPROGRAMS\${PRODUCT}.lnk"
  !insertmacro RefreshShortcut "$DESKTOP\${PRODUCT}.lnk"

  ${If} $Update = 1
    !insertmacro WriteMarker "ok ${VERSION}"
  ${EndIf}
  ${If} $Passive = 1
    SetAutoClose true
  ${EndIf}
  Call RelaunchIfAsked
  Return

  fail:
    ${If} $Update = 1
      !insertmacro WriteMarker "failed $Step"
    ${EndIf}
    ; The previous app, if it is still there, starts and shows the failed marker.
    Call RelaunchIfAsked
    SetErrorLevel 2
    Abort "${PRODUCT} could not be installed (step: $Step)."
SectionEnd

Function un.onInit
  SetShellVarContext current
  SetRegView 64
  ${GetOptions} $CMDLINE "/P" $0
  ${IfNot} ${Errors}
    StrCpy $Passive 1
  ${EndIf}
  ${GetOptions} $CMDLINE "/UPDATE" $0
  ${IfNot} ${Errors}
    StrCpy $Update 1
  ${EndIf}
FunctionEnd

Function un.SkipIfPassive
  ${IfThen} $Passive = 1 ${|} Abort ${|}
FunctionEnd

Section Uninstall
  ; Only processes running from this install (the app, its server, a parked server): another install's
  ; server keeps running.
  System::Call 'Kernel32::SetEnvironmentVariable(t "HL_DIR", t "$INSTDIR\")'
  !insertmacro PowerShell "$$ids = @(Get-CimInstance Win32_Process | Where-Object { $$_.ExecutablePath -and $$_.ExecutablePath.StartsWith($$env:HL_DIR, 'OrdinalIgnoreCase') } | ForEach-Object { $$_.ProcessId }); if ($$ids) { Stop-Process -Id $$ids -Force -ErrorAction SilentlyContinue; Wait-Process -Id $$ids -Timeout 10 -ErrorAction SilentlyContinue }"

  Delete "$INSTDIR\${EXE}"
  Delete "$INSTDIR\hyprlayer-server.exe"
  Delete "$INSTDIR\hyprlayer-server.exe.old*"
  Delete "$INSTDIR\${ICON}"
  Delete "$INSTDIR\install-source"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"

  ${If} $Update <> 1
    !insertmacro DeleteShortcut "$SMPROGRAMS\${PRODUCT}.lnk"
    !insertmacro DeleteShortcut "$DESKTOP\${PRODUCT}.lnk"
    DeleteRegKey HKCU "${AUMIDKEY}"
    Delete "${MARKERDIR}\update-result.txt"
    RMDir "${MARKERDIR}"
  ${EndIf}
  DeleteRegKey HKCU "${UNINSTKEY}"
  ${If} $Passive = 1
    SetAutoClose true
  ${EndIf}
SectionEnd
