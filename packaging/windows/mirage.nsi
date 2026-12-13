; Mirage installer script (NSIS)
; Produces Mirage-Setup-x64.exe
;
; The payload must be staged first:
;   packaging\windows\stage\mirage.exe
; build-windows.ps1 does this automatically after a successful cargo build.
; If the payload is missing, makensis fails — this script never ships an
; installer that contains no browser.

!include "MUI2.nsh"

!define APP_NAME "Mirage"
!define APP_VERSION "0.1.0"
!define PAYLOAD "stage\mirage.exe"

!if /FileExists "${PAYLOAD}"
!else
  !error "Missing payload: ${PAYLOAD}. Run build-windows.ps1, or copy target\release\mirage.exe to packaging\windows\stage\mirage.exe first."
!endif

Name "${APP_NAME} ${APP_VERSION}"
OutFile "Mirage-Setup-x64.exe"
InstallDir "$PROGRAMFILES64\Mirage"
InstallDirRegKey HKLM "Software\Mirage" "Install_Dir"

RequestExecutionLevel admin

!define MUI_ABORTWARNING
!define MUI_ICON "${NSISDIR}\Contrib\Graphics\Icons\orange-install.ico"
!define MUI_UNICON "${NSISDIR}\Contrib\Graphics\Icons\orange-uninstall.ico"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "English"

Section "Install"
  SetOutPath "$INSTDIR"

  File "${PAYLOAD}"

  WriteRegStr HKLM "Software\Mirage" "Install_Dir" "$INSTDIR"
  WriteRegStr HKLM "Software\Mirage" "Version" "${APP_VERSION}"

  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\Mirage" "DisplayName" "${APP_NAME}"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\Mirage" "DisplayVersion" "${APP_VERSION}"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\Mirage" "Publisher" "mqverk"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\Mirage" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegDWORD HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\Mirage" "NoModify" 1
  WriteRegDWORD HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\Mirage" "NoRepair" 1
  WriteUninstaller "uninstall.exe"

  CreateShortcut "$SMPROGRAMS\Mirage.lnk" "$INSTDIR\mirage.exe"
  CreateShortcut "$DESKTOP\Mirage.lnk" "$INSTDIR\mirage.exe"

  ; mirage:// protocol handler only. Mirage does not hijack http/https.
  WriteRegStr HKCR "mirage" "" "URL:Mirage Protocol"
  WriteRegStr HKCR "mirage" "URL Protocol" ""
  WriteRegStr HKCR "mirage\shell\open\command" "" '"$INSTDIR\mirage.exe" "%1"'
SectionEnd

Section "Uninstall"
  DeleteRegKey HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\Mirage"
  DeleteRegKey HKLM "Software\Mirage"

  Delete "$INSTDIR\mirage.exe"
  Delete "$INSTDIR\uninstall.exe"
  Delete "$SMPROGRAMS\Mirage.lnk"
  Delete "$DESKTOP\Mirage.lnk"

  RMDir "$INSTDIR"
SectionEnd
