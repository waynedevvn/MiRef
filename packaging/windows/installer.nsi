; MiRef Windows installer (NSIS). Builds a per-user or per-machine install from a staged folder
; holding MiRef.exe, MiRefUpdater.exe and miref_thumbs_win.dll (the layout of the portable zip).
;
;   makensis -DVERSION=0.2.0 -DSTAGE=C:\path\to\stage -DOUTFILE=MiRef-0.2.0-setup.exe installer.nsi
;
; Silent install (NSIS built-ins, no extra flags needed):
;   MiRef-setup.exe /S                      install with the defaults, no UI
;   MiRef-setup.exe /S /D=C:\Tools\MiRef    install to a folder (/D= must be the LAST argument, no quotes)
;   MiRef-setup.exe /S /ALLUSERS            install for every user (needs an elevated prompt)
; Uninstall silently: "<install dir>\Uninstall.exe" /S
;
; Registers the .mir file type and the Explorer thumbnail handler. .pur is never associated; the
; handler only draws .pur thumbnails (it does not open them).

!ifndef VERSION
  !define VERSION "0.0.0"
!endif
!ifndef STAGE
  !define STAGE "stage"
!endif
!ifndef OUTFILE
  !define OUTFILE "MiRef-${VERSION}-setup.exe"
!endif
; makensis runs from this folder, so relative paths (icon, STAGE, OUTFILE) start here.
!ifndef ICON
  !define ICON "icon.ico"
!endif

!include "MUI2.nsh"
!include "FileFunc.nsh"
!include "LogicLib.nsh"

Name "MiRef"
Caption "MiRef ${VERSION} Setup"
OutFile "${OUTFILE}"
Unicode true
SetCompressor /SOLID lzma
RequestExecutionLevel user
InstallDir "$LOCALAPPDATA\Programs\MiRef"
InstallDirRegKey HKCU "Software\MiRef" "InstallDir"

!define CLSID "{B7D9E3A4-4C81-4E2F-9A63-5D1F82C4E710}"
!define THUMB_IFACE "{e357fccd-a995-4576-b01f-234630154e96}"
!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\MiRef"

!define MUI_ICON "${ICON}"
!define MUI_UNICON "${ICON}"
!define MUI_ABORTWARNING

!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
; Finish page: open MiRef now, and (the "readme" checkbox, reused) add a Desktop shortcut.
!define MUI_FINISHPAGE_RUN "$INSTDIR\MiRef.exe"
!define MUI_FINISHPAGE_RUN_TEXT "Open MiRef"
!define MUI_FINISHPAGE_SHOWREADME ""
!define MUI_FINISHPAGE_SHOWREADME_TEXT "Add a shortcut to the Desktop"
!define MUI_FINISHPAGE_SHOWREADME_FUNCTION DesktopShortcut
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

Function .onInit
  ${GetParameters} $0
  ${GetOptions} $0 "/ALLUSERS" $1
  ${IfNot} ${Errors}
    SetShellVarContext all
    ; Only switch the default folder when /D= was not given.
    ${If} $INSTDIR == "$LOCALAPPDATA\Programs\MiRef"
      StrCpy $INSTDIR "$PROGRAMFILES64\MiRef"
    ${EndIf}
  ${EndIf}
FunctionEnd

Function DesktopShortcut
  CreateShortcut "$DESKTOP\MiRef.lnk" "$INSTDIR\MiRef.exe"
FunctionEnd

; Windows locks a running exe: ask the person to close MiRef instead of failing half way.
Function WaitForClosedApp
  ${If} ${FileExists} "$INSTDIR\MiRef.exe"
    retry:
    ClearErrors
    FileOpen $0 "$INSTDIR\MiRef.exe" a
    ${If} ${Errors}
      MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "MiRef is open. Close it, then click Retry." /SD IDCANCEL IDRETRY retry
      Abort
    ${EndIf}
    FileClose $0
  ${EndIf}
FunctionEnd

Section "MiRef"
  SetOutPath "$INSTDIR"
  Call WaitForClosedApp
  File "${STAGE}\MiRef.exe"
  File "${STAGE}\MiRefUpdater.exe"
  File "${STAGE}\miref_thumbs_win.dll"
  WriteUninstaller "$INSTDIR\Uninstall.exe"

  ; Registry root: SHCTX is HKCU for a per-user install and HKLM after /ALLUSERS.
  WriteRegStr SHCTX "Software\MiRef" "InstallDir" "$INSTDIR"
  WriteRegStr SHCTX "Software\Classes\.mir" "" "MiRef.Board"
  WriteRegStr SHCTX "Software\Classes\MiRef.Board" "" "MiRef board"
  WriteRegStr SHCTX "Software\Classes\MiRef.Board\DefaultIcon" "" "$INSTDIR\MiRef.exe,0"
  WriteRegStr SHCTX "Software\Classes\MiRef.Board\shell\open\command" "" '"$INSTDIR\MiRef.exe" "%1"'

  ; Thumbnail handler (COM, in-proc) for .mir and .pur.
  WriteRegStr SHCTX "Software\Classes\CLSID\${CLSID}" "" "MiRef thumbnail provider"
  WriteRegStr SHCTX "Software\Classes\CLSID\${CLSID}\InprocServer32" "" "$INSTDIR\miref_thumbs_win.dll"
  WriteRegStr SHCTX "Software\Classes\CLSID\${CLSID}\InprocServer32" "ThreadingModel" "Apartment"
  WriteRegStr SHCTX "Software\Classes\.mir\ShellEx\${THUMB_IFACE}" "" "${CLSID}"
  WriteRegStr SHCTX "Software\Classes\.pur\ShellEx\${THUMB_IFACE}" "" "${CLSID}"

  WriteRegStr SHCTX "${UNINST_KEY}" "DisplayName" "MiRef"
  WriteRegStr SHCTX "${UNINST_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr SHCTX "${UNINST_KEY}" "DisplayIcon" "$INSTDIR\MiRef.exe,0"
  WriteRegStr SHCTX "${UNINST_KEY}" "Publisher" "MiRef"
  WriteRegStr SHCTX "${UNINST_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr SHCTX "${UNINST_KEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegStr SHCTX "${UNINST_KEY}" "QuietUninstallString" '"$INSTDIR\Uninstall.exe" /S'
  WriteRegDWORD SHCTX "${UNINST_KEY}" "NoModify" 1
  WriteRegDWORD SHCTX "${UNINST_KEY}" "NoRepair" 1

  CreateDirectory "$SMPROGRAMS\MiRef"
  CreateShortcut "$SMPROGRAMS\MiRef\MiRef.lnk" "$INSTDIR\MiRef.exe"
  ; Tell Explorer the associations and thumbnails changed.
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
SectionEnd

Function un.WaitForClosedApp
  retry:
  ClearErrors
  FileOpen $0 "$INSTDIR\MiRef.exe" a
  ${If} ${Errors}
    ${If} ${FileExists} "$INSTDIR\MiRef.exe"
      MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "MiRef is open. Close it, then click Retry." /SD IDCANCEL IDRETRY retry
      Abort
    ${EndIf}
  ${Else}
    FileClose $0
  ${EndIf}
FunctionEnd

; A machine-wide install registered itself under HKLM: remove from there, not from the HKCU of
; whoever runs the uninstaller.
Function un.onInit
  ReadRegStr $0 HKLM "${UNINST_KEY}" "InstallLocation"
  ${If} $0 != ""
  ${AndIf} $0 == $INSTDIR
    SetShellVarContext all
  ${EndIf}
FunctionEnd

Section "Uninstall"
  Call un.WaitForClosedApp
  Delete "$INSTDIR\MiRef.exe"
  Delete "$INSTDIR\MiRefUpdater.exe"
  Delete "$INSTDIR\miref_thumbs_win.dll"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\MiRef\MiRef.lnk"
  Delete "$DESKTOP\MiRef.lnk"
  RMDir "$SMPROGRAMS\MiRef"
  DeleteRegKey SHCTX "Software\Classes\CLSID\${CLSID}"
  DeleteRegKey SHCTX "Software\Classes\.mir"
  DeleteRegKey SHCTX "Software\Classes\.pur\ShellEx\${THUMB_IFACE}"
  DeleteRegKey SHCTX "Software\Classes\MiRef.Board"
  DeleteRegKey SHCTX "${UNINST_KEY}"
  DeleteRegKey SHCTX "Software\MiRef"
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
SectionEnd
