; Kasumi Browser Windows installer (NSIS)
; Build with: makensis -DAPPVERSION=<version> -DSTAGING_DIR=<dir> installer/kasumi-browser.nsi
; (staging dir is produced by `make windows-staging` / `make build-windows-installer`)

Unicode True
!include "MUI2.nsh"
!include "StrFunc.nsh"
${StrStr}
${UnStrStr}

!ifndef APPVERSION
  !define APPVERSION "0.26.10"
!endif
!ifndef STAGING_DIR
  !define STAGING_DIR "target/windows-staging"
!endif

!define APPNAME "Kasumi Browser"
!define APPEXE "kasumi-browser.exe"
!define APPREGKEY "Software\KasumiBrowser"
!define UNINSTALLKEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\KasumiBrowser"
!define REMOVE_TREE_SCRIPT "$PLUGINSDIR\kasumi-remove.ps1"

; The removal script is written to $PLUGINSDIR instead of being embedded in a
; nested PowerShell -Command string, avoiding command-line quote failures.
; It refuses drive roots, reparse points/junctions, and retries transient locks.
!macro WriteRemoveTreeScript
  FileOpen $R1 "${REMOVE_TREE_SCRIPT}" w
  FileWrite $R1 "$$ErrorActionPreference = 'Stop'$\r$\n"
  FileWrite $R1 "try {$\r$\n"
  FileWrite $R1 "  $$p = $$env:KASUMI_REMOVE_PATH$\r$\n"
  FileWrite $R1 "  if (-not $$p -or $$p -match '^[A-Za-z]:\\?$$') { exit 2 }$\r$\n"
  FileWrite $R1 "  if (Test-Path -LiteralPath $$p) {$\r$\n"
  FileWrite $R1 "    $$item = Get-Item -LiteralPath $$p -Force$\r$\n"
  FileWrite $R1 "    if ($$item.Attributes -band [IO.FileAttributes]::ReparsePoint) { exit 3 }$\r$\n"
  FileWrite $R1 "    $$entries = Get-ChildItem -LiteralPath $$p -Force -Recurse -ErrorAction Stop$\r$\n"
  FileWrite $R1 "    foreach ($$entry in $$entries) {$\r$\n"
  FileWrite $R1 "      if ($$entry.Attributes -band [IO.FileAttributes]::ReparsePoint) { exit 4 }$\r$\n"
  FileWrite $R1 "    }$\r$\n"
  FileWrite $R1 "    $$removed = $$false$\r$\n"
  FileWrite $R1 "    for ($$n = 0; $$n -lt 5 -and -not $$removed; $$n++) {$\r$\n"
  FileWrite $R1 "      try {$\r$\n"
  FileWrite $R1 "        Remove-Item -LiteralPath $$p -Recurse -Force -ErrorAction Stop$\r$\n"
  FileWrite $R1 "        $$removed = $$true$\r$\n"
  FileWrite $R1 "      } catch {$\r$\n"
  FileWrite $R1 "        if ($$n -eq 4) { throw }$\r$\n"
  FileWrite $R1 "        Start-Sleep -Milliseconds 400$\r$\n"
  FileWrite $R1 "      }$\r$\n"
  FileWrite $R1 "    }$\r$\n"
  FileWrite $R1 "  }$\r$\n"
  FileWrite $R1 "  exit 0$\r$\n"
  FileWrite $R1 "} catch {$\r$\n"
  FileWrite $R1 "  exit 5$\r$\n"
  FileWrite $R1 "}$\r$\n"
  FileClose $R1
!macroend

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
Var PreExistingInstall
Var InstallDirCreated

Function .onInit
  InitPluginsDir
  SetRegView 64
  SetShellVarContext all
  Call CheckKasumiNotRunning
FunctionEnd

Function un.onInit
  InitPluginsDir
  ; Capture the current user's data directory before switching to the
  ; all-users shell folder context.
  StrCpy $UserDataDir "$LOCALAPPDATA\KasumiBrowser"
  SetRegView 64
  SetShellVarContext all
  ; Never keep the installation directory as the working directory across
  ; removal: Windows refuses to delete a directory that is a process cwd.
  SetOutPath "$PLUGINSDIR"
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

; Remove a directory tree only after PowerShell verifies the root and every
; descendant are real filesystem objects, never NTFS reparse points/junctions.
; Push the path; the function leaves the PowerShell exit code on the stack.
Function RemoveTreeSafe
  Exch $R0
  Push $R1
  Push $R2
  Push $R3
  Push $R4
  SetOutPath "$PLUGINSDIR"
  !insertmacro WriteRemoveTreeScript
  System::Call 'kernel32::SetEnvironmentVariableW(w "KASUMI_REMOVE_PATH", w "$R0") i'
  nsExec::ExecToStack '"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "${REMOVE_TREE_SCRIPT}"'
  Pop $R3
  Pop $R4
  StrCpy $R0 $R3
  Delete "${REMOVE_TREE_SCRIPT}"
  Pop $R4
  Pop $R3
  Pop $R2
  Pop $R1
  Exch $R0
FunctionEnd

Function un.RemoveTreeSafe
  Exch $R0
  Push $R1
  Push $R2
  Push $R3
  Push $R4
  SetOutPath "$PLUGINSDIR"
  !insertmacro WriteRemoveTreeScript
  System::Call 'kernel32::SetEnvironmentVariableW(w "KASUMI_REMOVE_PATH", w "$R0") i'
  nsExec::ExecToStack '"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "${REMOVE_TREE_SCRIPT}"'
  Pop $R3
  Pop $R4
  StrCpy $R0 $R3
  Delete "${REMOVE_TREE_SCRIPT}"
  Pop $R4
  Pop $R3
  Pop $R2
  Pop $R1
  Exch $R0
FunctionEnd

Section "Kasumi Browser" SecApp
  Call CheckKasumiNotRunning
  SetRegView 64
  SetShellVarContext all

  ; Detect upgrades before touching files, shortcuts, or registry values so a
  ; later abort cleans up only state created by a fresh installation.
  StrCpy $PreExistingInstall "0"
  ReadRegStr $0 HKLM "${APPREGKEY}" "Install_Dir"
  StrCmp $0 "" install_check_exe
    StrCpy $PreExistingInstall "1"
    Goto install_detect_done
  install_check_exe:
  IfFileExists "$INSTDIR\${APPEXE}" 0 install_detect_done
    StrCpy $PreExistingInstall "1"
  install_detect_done:

  StrCpy $InstallDirCreated "0"
  IfFileExists "$INSTDIR\*.*" install_dir_exists
    StrCpy $InstallDirCreated "1"
  install_dir_exists:

  SetOutPath "$INSTDIR"
  ClearErrors
  File /r "${STAGING_DIR}\*.*"
  IfErrors 0 install_files_ok
    MessageBox MB_OK|MB_ICONSTOP "Could not copy Kasumi Browser files to $INSTDIR. Close any running instance or check disk permissions and try again." /SD IDOK
    Goto install_abort
  install_files_ok:

  ; Write the uninstaller before creating shortcuts or registry state so a
  ; failure here leaves no half-registered installation behind.
  ClearErrors
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  IfErrors 0 install_uninstaller_ok
    MessageBox MB_OK|MB_ICONSTOP "Could not write the uninstaller to $INSTDIR. Installation aborted." /SD IDOK
    Goto install_abort
  install_uninstaller_ok:

  ClearErrors
  CreateDirectory "$SMPROGRAMS\Kasumi Browser"
  CreateShortcut "$SMPROGRAMS\Kasumi Browser\Kasumi Browser.lnk" "$INSTDIR\${APPEXE}" "" "$INSTDIR\assets\icons\windows\kasumi-browser.ico" 0
  CreateShortcut "$DESKTOP\Kasumi Browser.lnk" "$INSTDIR\${APPEXE}" "" "$INSTDIR\assets\icons\windows\kasumi-browser.ico" 0
  IfErrors 0 install_shortcuts_ok
    MessageBox MB_OK|MB_ICONSTOP "Could not create Kasumi Browser shortcuts. Installation aborted." /SD IDOK
    Goto install_abort
  install_shortcuts_ok:

  ; Add/Remove Programs entry (per-machine, 64-bit registry view). Write
  ; registry state last so an abort before this point leaves any previous
  ; registration untouched.
  ClearErrors
  WriteRegStr HKLM "${APPREGKEY}" "Install_Dir" "$INSTDIR"
  WriteRegStr HKLM "${UNINSTALLKEY}" "DisplayName" "${APPNAME}"
  WriteRegStr HKLM "${UNINSTALLKEY}" "DisplayVersion" "${APPVERSION}"
  WriteRegStr HKLM "${UNINSTALLKEY}" "Publisher" "Kasumi"
  WriteRegStr HKLM "${UNINSTALLKEY}" "InstallLocation" '"$INSTDIR"'
  WriteRegStr HKLM "${UNINSTALLKEY}" "DisplayIcon" '"$INSTDIR\assets\icons\windows\kasumi-browser.ico",0'
  WriteRegStr HKLM "${UNINSTALLKEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegStr HKLM "${UNINSTALLKEY}" "QuietUninstallString" '"$INSTDIR\Uninstall.exe" /S'
  WriteRegDWORD HKLM "${UNINSTALLKEY}" "NoModify" 1
  WriteRegDWORD HKLM "${UNINSTALLKEY}" "NoRepair" 1
  IfErrors 0 install_registry_ok
    MessageBox MB_OK|MB_ICONSTOP "Could not write Kasumi Browser registry entries. Installation aborted." /SD IDOK
    Goto install_abort
  install_registry_ok:
  Goto install_finished

  install_abort:
  ; On a fresh install remove the files/directory and registration we created.
  ; On an upgrade leave previous shortcuts, uninstaller, and registration intact.
  StrCmp $PreExistingInstall "1" install_cleanup_done
  Delete "$SMPROGRAMS\Kasumi Browser\Kasumi Browser.lnk"
  RMDir "$SMPROGRAMS\Kasumi Browser"
  Delete "$DESKTOP\Kasumi Browser.lnk"
  DeleteRegKey HKLM "${APPREGKEY}"
  DeleteRegKey HKLM "${UNINSTALLKEY}"
  Delete "$INSTDIR\Uninstall.exe"
  StrCmp $InstallDirCreated "1" 0 install_cleanup_done
  Push "$INSTDIR"
  Call RemoveTreeSafe
  Pop $0
  install_cleanup_done:
  Abort
  install_finished:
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
  Push "$INSTDIR"
  Call un.RemoveTreeSafe
  Pop $0
  StrCmp $0 "0" un_files_removed
    MessageBox MB_OK|MB_ICONSTOP "Could not safely remove $INSTDIR (code $0). Close any remaining Kasumi Browser helper processes or remove reparse points and try again. No shortcuts or registry entries were removed." /SD IDOK
    Abort
  un_files_removed:

  MessageBox MB_YESNO|MB_ICONQUESTION "Also remove Kasumi Browser user data and cache for the current user?$\r$\n$UserDataDir" /SD IDNO IDNO un_skip_data
  ClearErrors
  Push "$UserDataDir"
  Call un.RemoveTreeSafe
  Pop $0
  StrCmp $0 "0" un_skip_data
    MessageBox MB_OK|MB_ICONEXCLAMATION "Kasumi Browser was uninstalled, but some user data in $UserDataDir could not be safely removed (reparse points are refused)." /SD IDOK
  un_skip_data:

  Delete "$SMPROGRAMS\Kasumi Browser\*.*"
  RMDir "$SMPROGRAMS\Kasumi Browser"
  Delete "$DESKTOP\Kasumi Browser.lnk"
  DeleteRegKey HKLM "${APPREGKEY}"
  DeleteRegKey HKLM "${UNINSTALLKEY}"
SectionEnd
