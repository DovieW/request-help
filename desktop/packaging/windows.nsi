Unicode true
RequestExecutionLevel user
Name "Request help from Dovie"
OutFile "Request-Help-Windows-x64.exe"
InstallDir "$LOCALAPPDATA\Request Help"
!include "MUI2.nsh"
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"
Section
  SetShellVarContext current
  SetOutPath "$INSTDIR"
  File /oname=request-help.exe "${APP_BINARY}"
  File /oname=request-watch.exe "${APP_BINARY}"
  CreateShortcut "$DESKTOP\Request help from Dovie.lnk" "$INSTDIR\request-help.exe"
  CreateShortcut "$SMPROGRAMS\Request help from Dovie.lnk" "$INSTDIR\request-help.exe"
  CreateShortcut "$SMSTARTUP\Request help notifications.lnk" "$INSTDIR\request-watch.exe" '--watch "$INSTDIR\request-help.exe"'
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\RequestHelp" "DisplayName" "Request help from Dovie"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\RequestHelp" "UninstallString" '"$INSTDIR\Uninstall.exe"'
SectionEnd
Section "Uninstall"
  SetShellVarContext current
  Delete "$DESKTOP\Request help from Dovie.lnk"
  Delete "$SMPROGRAMS\Request help from Dovie.lnk"
  Delete "$SMSTARTUP\Request help notifications.lnk"
  Delete /REBOOTOK "$INSTDIR\request-help.exe"
  Delete /REBOOTOK "$INSTDIR\request-watch.exe"
  Delete "$INSTDIR\Uninstall.exe"
  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\RequestHelp"
  RMDir "$INSTDIR"
SectionEnd
