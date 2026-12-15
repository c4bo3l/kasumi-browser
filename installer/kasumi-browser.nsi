; Kasumi Browser Windows installer (NSIS)
; Build with: makensis -DAPPVERSION=<version> -DSTAGING_DIR=<dir> installer/kasumi-browser.nsi
; (staging dir is produced by `make windows-staging` / `make build-windows-installer`)

Unicode True
!include "MUI2.nsh"
!include "StrFunc.nsh"
${StrStr}
${UnStrStr}

!ifndef APPVERSION
  !define APPVERSION "0.18.1"
!endif
!ifndef STAGING_DIR
  !define STAGING_DIR "target/windows-staging"
!endif

!define APPNAME "Kasumi Browser"
!define APPEXE "kasumi-browser.exe"
!define APPREGKEY "Software\KasumiBrowser"
!define UNINSTALLKEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\KasumiBrowser"

Name "${APPNAME} ${APPVERSION}"
OutFile "../target/kasumi-browser-${APPVERSION}-setup.exe"
InstallDir "$PROGRAMFILES64\Kasumi Browser"
InstallDirRegKey HKLM "${APPREGKEY}" "Install_Dir"
RequestExecutionLevel admin

!define MUI_ABORTWARNING
!define MUI_ICON "../assets/icons/windows/kasumi-browser.ico"
!define MUI_UNICON "../assets/icons/windows/kasumi-browser.ico"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "English"

Var UserDataDir

Function .onInit
  SetRegView 64
  SetShellVarContext all
  Call CheckKasumiNotRunning
FunctionEnd

Function un.onInit
  ; Capture the current user's data directory before switching to the
  ; all-users shell folder context.
  StrCpy $UserDataDir "$LOCALAPPDATA\KasumiBrowser"
  SetRegView 64
  SetShellVarContext all
  Call un.CheckKasumiNotRunning
FunctionEnd

Function CheckKasumiNotRunning
  nsExec::ExecToStack '"$SYSDIR\tasklist.exe" /FI "IMAGENAME eq ${APPEXE}" /NH'
  Pop $0 ; return code
  Pop $1 ; output
  ${StrStr} $2 $1 "${APPEXE}"
  StrCmp $2 "" check_done
    MessageBox MB_OK|MB_ICONSTOP "${APPNAME} is running. Please close all ${APPNAME} windows and try again." /SD IDOK
    Abort
  check_done:
FunctionEnd

Function un.CheckKasumiNotRunning
  nsExec::ExecToStack '"$SYSDIR\tasklist.exe" /FI "IMAGENAME eq ${APPEXE}" /NH'
  Pop $0 ; return code
  Pop $1 ; output
  ${UnStrStr} $2 $1 "${APPEXE}"
  StrCmp $2 "" un_check_done
    MessageBox MB_OK|MB_ICONSTOP "${APPNAME} is running. Please close all ${APPNAME} windows and try again." /SD IDOK
    Abort
  un_check_done:
FunctionEnd

Section "Kasumi Browser" SecApp
  Call CheckKasumiNotRunning
  SetRegView 64
  SetShellVarContext all
  SetOutPath "$INSTDIR"
  File /r "${STAGING_DIR}/*.*"

  CreateDirectory "$SMPROGRAMS\Kasumi Browser"
  CreateShortcut "$SMPROGRAMS\Kasumi Browser\Kasumi Browser.lnk" "$INSTDIR\${APPEXE}" "" "$INSTDIR\${APPEXE}" 0
  CreateShortcut "$DESKTOP\Kasumi Browser.lnk" "$INSTDIR\${APPEXE}"

  WriteRegStr HKLM "${APPREGKEY}" "Install_Dir" "$INSTDIR"
  WriteUninstaller "$INSTDIR\Uninstall.exe"

  ; Add/Remove Programs entry (per-machine, 64-bit registry view)
  WriteRegStr HKLM "${UNINSTALLKEY}" "DisplayName" "${APPNAME}"
  WriteRegStr HKLM "${UNINSTALLKEY}" "DisplayVersion" "${APPVERSION}"
  WriteRegStr HKLM "${UNINSTALLKEY}" "Publisher" "Kasumi"
  WriteRegStr HKLM "${UNINSTALLKEY}" "InstallLocation" '"$INSTDIR"'
  WriteRegStr HKLM "${UNINSTALLKEY}" "DisplayIcon" '"$INSTDIR\${APPEXE}",0'
  WriteRegStr HKLM "${UNINSTALLKEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegStr HKLM "${UNINSTALLKEY}" "QuietUninstallString" '"$INSTDIR\Uninstall.exe" /S'
  WriteRegDWORD HKLM "${UNINSTALLKEY}" "NoModify" 1
  WriteRegDWORD HKLM "${UNINSTALLKEY}" "NoRepair" 1
SectionEnd

Section "Uninstall"
  Call un.CheckKasumiNotRunning
  SetRegView 64
  SetShellVarContext all

  ; Remove the program files first. If that fails (for example because a
  ; helper process still holds a DLL), keep shortcuts and Add/Remove Programs
  ; intact so the user can retry instead of leaving an orphaned entry.
  ClearErrors
  Delete "$INSTDIR\Uninstall.exe"
  RMDir /r "$INSTDIR"
  IfErrors 0 un_files_removed
    MessageBox MB_OK|MB_ICONSTOP "Could not remove $INSTDIR. No shortcuts or registry entries were removed. Close any running Kasumi Browser processes and try again." /SD IDOK
    Abort
  un_files_removed:

  MessageBox MB_YESNO|MB_ICONQUESTION "Also remove Kasumi Browser user data and cache for the current user?$\r$\n$UserDataDir" /SD IDNO IDNO un_skip_data
  ClearErrors
  RMDir /r "$UserDataDir"
  IfErrors 0 un_skip_data
    MessageBox MB_OK|MB_ICONEXCLAMATION "Kasumi Browser was uninstalled, but some user data in $UserDataDir could not be removed." /SD IDOK
  un_skip_data:

  Delete "$SMPROGRAMS\Kasumi Browser\*.*"
  RMDir "$SMPROGRAMS\Kasumi Browser"
  Delete "$DESKTOP\Kasumi Browser.lnk"
  DeleteRegKey HKLM "${APPREGKEY}"
  DeleteRegKey HKLM "${UNINSTALLKEY}"
SectionEnd
