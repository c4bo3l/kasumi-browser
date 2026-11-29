; Kasumi Browser Windows installer (NSIS)
; Build with: makensis installer/kasumi-browser.nsi
; (staging dir is produced by `make build-windows-installer`)

!include "MUI2.nsh"

!define APPNAME "Kasumi Browser"
!define APPVERSION "0.18.1"
!define APPEXE "kasumi-browser.exe"
!define APPREGKEY "Software\KasumiBrowser"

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

Section "Kasumi Browser" SecApp
  SetOutPath "$INSTDIR"
  ; Staging directory is passed via /DSTAGING_DIR on the command line.
  !ifndef STAGING_DIR
    !define STAGING_DIR "target/windows-staging"
  !endif
  File /r "${STAGING_DIR}/*.*"

  CreateDirectory "$SMPROGRAMS\Kasumi Browser"
  CreateShortcut "$SMPROGRAMS\Kasumi Browser\Kasumi Browser.lnk" "$INSTDIR\${APPEXE}" "" "$INSTDIR\${APPEXE}" 0
  CreateShortcut "$DESKTOP\Kasumi Browser.lnk" "$INSTDIR\${APPEXE}"

  WriteRegStr HKLM "${APPREGKEY}" "Install_Dir" "$INSTDIR"
  WriteUninstaller "$INSTDIR\Uninstall.exe"

  ; Add/Remove Programs entry
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\KasumiBrowser" "DisplayName" "${APPNAME}"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\KasumiBrowser" "UninstallString" "$INSTDIR\Uninstall.exe"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\KasumiBrowser" "DisplayIcon" "$INSTDIR\${APPEXE}"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\KasumiBrowser" "Publisher" "Kasumi"
  WriteRegStr HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\KasumiBrowser" "DisplayVersion" "${APPVERSION}"
SectionEnd

Section "Uninstall"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir /r "$INSTDIR"
  Delete "$SMPROGRAMS\Kasumi Browser\*.*"
  RMDir "$SMPROGRAMS\Kasumi Browser"
  Delete "$DESKTOP\Kasumi Browser.lnk"
  DeleteRegKey HKLM "${APPREGKEY}"
  DeleteRegKey HKLM "Software\Microsoft\Windows\CurrentVersion\Uninstall\KasumiBrowser"
SectionEnd
