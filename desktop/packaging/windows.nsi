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
  SetAutoClose true
  ClearErrors
  Exec '"$INSTDIR\request-help.exe" --uninstall'
  IfErrors 0 done
  MessageBox MB_OK|MB_ICONSTOP "Could not open Request Help to uninstall it. Reinstall Request Help and try again."
  Abort
  done:
SectionEnd
