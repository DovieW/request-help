Unicode true
RequestExecutionLevel user
Name "Request help from Dovie"
OutFile "Request-Help-Windows-x64.exe"
InstallDir "$LOCALAPPDATA\Request Help"
!include "MUI2.nsh"
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_RUN "$INSTDIR\request-help.exe"
!define MUI_FINISHPAGE_RUN_TEXT "Open Request Help"
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"
Section
  SetShellVarContext current
  InitPluginsDir
  SetOutPath "$PLUGINSDIR"
  File /oname=request-help-setup.exe "${APP_BINARY}"
  StrCpy $0 0
  IfFileExists "$INSTDIR\request-help.exe" prepareUpgrade
  IfFileExists "$INSTDIR\request-watch.exe" prepareUpgrade readyToInstall
  prepareUpgrade:
    ClearErrors
    ExecWait '"$PLUGINSDIR\request-help-setup.exe" --prepare-install "$INSTDIR"' $0
    IfErrors helperFailed
    StrCmp $0 0 readyToInstall
    StrCmp $0 2 readyToInstall
    StrCmp $0 3 appStillOpen
    StrCmp $0 4 watcherStillRunning
    helperFailed:
    MessageBox MB_RETRYCANCEL|MB_ICONSTOP "Setup could not run the Request Help upgrade helper. Click Retry to try again." /SD IDCANCEL IDRETRY prepareUpgrade
    Goto upgradeCancelled
    appStillOpen:
    MessageBox MB_RETRYCANCEL|MB_ICONSTOP "Request Help is still running. Close its open windows, including Diagnostics, then click Retry." /SD IDCANCEL IDRETRY prepareUpgrade
    Goto upgradeCancelled
    watcherStillRunning:
    MessageBox MB_RETRYCANCEL|MB_ICONSTOP "Setup could not stop the Request Help notification helper. Click Retry to try again." /SD IDCANCEL IDRETRY prepareUpgrade
    upgradeCancelled:
    SetErrorLevel 1
    Abort
  readyToInstall:
  SetOutPath "$INSTDIR"
  ClearErrors
  File /oname=request-help.exe "${APP_BINARY}"
  IfErrors installError
  File /oname=request-watch.exe "${APP_BINARY}"
  IfErrors installError
  CreateShortcut "$DESKTOP\Request help from Dovie.lnk" "$INSTDIR\request-help.exe"
  CreateShortcut "$SMPROGRAMS\Request help from Dovie.lnk" "$INSTDIR\request-help.exe"
  CreateShortcut "$SMSTARTUP\Request help notifications.lnk" "$INSTDIR\request-watch.exe" '--watch "$INSTDIR\request-help.exe"'
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\RequestHelp" "DisplayName" "Request help from Dovie"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\RequestHelp" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  StrCmp $0 2 0 installDone
  Exec '"$INSTDIR\request-watch.exe" --watch "$INSTDIR\request-help.exe"'
  Goto installDone
  installError:
    MessageBox MB_OK|MB_ICONSTOP "Could not replace the Request Help files. Close the app and try the installer again." /SD IDOK
    SetErrorLevel 1
    Abort
  installDone:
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
