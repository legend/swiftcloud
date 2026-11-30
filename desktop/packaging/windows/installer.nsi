# SwiftCloud for Windows: a per-user installer (no administrator rights, nothing outside
# the user's own profile and HKCU).
#
#   makensis /DVERSION=1.0.0 /DEXE=..\..\target\release\swiftcloud.exe /DOUTFILE=SwiftCloud-1.0.0-setup.exe installer.nsi
#   (scripts/package-windows.ps1 does this; windows.yml uploads the result)
#
# What it sets up:
#   - %LOCALAPPDATA%\Programs\SwiftCloud: the app, its icon and the licences of what is bundled
#   - a Start menu entry "SwiftCloud"
#   - the swiftcloud:// URL scheme (HKCU\Software\Classes\swiftcloud), so the browser sign-in
#     ("Continue with SoundCloud") finds its way back to the running window; the second process
#     it starts forwards the link over loopback TCP and exits (src/signin.rs). The same keys as
#     register-url-scheme.ps1, which stays for running from a build folder.
#   - the app's identity for the system media overlay and notifications
#     (HKCU\Software\Classes\AppUserModelId\<APP_ID>): the name and icon the volume flyout shows.
#     APP_ID is smtc.rs's APP_ID (a test keeps them equal).
#   - an uninstall entry (Settings > Apps), which removes all of the above. The user's data
#     (%APPDATA%\NativeCloud, downloads) is never touched.
#
# Updates (src/updater.rs) run this same installer silently: `setup.exe /S /UPDATE [/RELAUNCH]
# /D=<install folder>`. /UPDATE waits until the quitting app lets go of its exe; /RELAUNCH
# starts the new version afterwards.
#
# Code signing: /DSIGN_CMD="<signtool command>" signs the installer and the uninstaller it
# writes (NSIS appends the file's path, "%1"); package-windows.ps1 passes it from
# SWIFTCLOUD_SIGN_CMD and signs swiftcloud.exe before it is packed.

Unicode true
RequestExecutionLevel user
SetCompressor /SOLID lzma

!ifndef VERSION
  !error "pass /DVERSION=x.y.z"
!endif
!ifndef EXE
  !define EXE "..\..\target\release\swiftcloud.exe"
!endif
!ifndef OUTFILE
  !define OUTFILE "SwiftCloud-${VERSION}-setup.exe"
!endif

!define NAME "SwiftCloud"
!define APP_ID "app.swiftcloud.SwiftCloud"
!define SCHEME "swiftcloud"
!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${NAME}"

Name "${NAME}"
OutFile "${OUTFILE}"
InstallDir "$LOCALAPPDATA\Programs\${NAME}"
InstallDirRegKey HKCU "Software\${NAME}" "InstallDir"
BrandingText "${NAME} ${VERSION}"
Icon "swiftcloud.ico"
UninstallIcon "swiftcloud.ico"

VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "${NAME}"
VIAddVersionKey "FileDescription" "${NAME} installer"
VIAddVersionKey "LegalCopyright" "${NAME}"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"

!ifdef SIGN_CMD
  !finalize '${SIGN_CMD} "%1"' = 0
  !uninstfinalize '${SIGN_CMD} "%1"' = 0
!endif

!include "MUI2.nsh"
!include "FileFunc.nsh"
!define MUI_ICON "swiftcloud.ico"
!define MUI_UNICON "swiftcloud.ico"
!define MUI_FINISHPAGE_RUN "$INSTDIR\swiftcloud.exe"
!define MUI_FINISHPAGE_RUN_TEXT "Open ${NAME}"
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

Var Updating
Var Relaunch

Function .onInit
  ${GetParameters} $R0
  ClearErrors
  ${GetOptions} $R0 "/UPDATE" $R1
  IfErrors +2 0
    StrCpy $Updating "1"
  ClearErrors
  ${GetOptions} $R0 "/RELAUNCH" $R1
  IfErrors +2 0
    StrCpy $Relaunch "1"
FunctionEnd

Function .onInstSuccess
  StrCmp $Relaunch "1" 0 +2
    Exec '"$INSTDIR\swiftcloud.exe"'
FunctionEnd

# A failed update (the exe was still in use…) leaves the old version: Restart still brings
# it back, and it says that the update didn't take.
Function .onInstFailed
  StrCmp $Updating "1" 0 +3
  StrCmp $Relaunch "1" 0 +2
    Exec '"$INSTDIR\swiftcloud.exe"'
FunctionEnd

Section "Install"
  SetOutPath "$INSTDIR"
  # An update starts while the app is still quitting: wait (up to 30 s) until its exe can
  # be removed. Otherwise a running copy keeps its file open and the install fails with a
  # clear message instead of leaving half an app.
  StrCmp $Updating "1" 0 install_files
  StrCpy $R2 0
  wait_for_exit:
    ClearErrors
    Delete "$INSTDIR\swiftcloud.exe"
    IfErrors 0 install_files
    IntOp $R2 $R2 + 1
    IntCmp $R2 120 install_files
    Sleep 250
    Goto wait_for_exit
  install_files:
  File "/oname=swiftcloud.exe" "${EXE}"
  File "swiftcloud.ico"
  File "register-url-scheme.ps1"
  SetOutPath "$INSTDIR\sf-symbols"
  File "/oname=manifest.json" "..\..\..\build\sf-symbols\manifest.json"
  File "..\..\..\build\sf-symbols\*.png"
  SetOutPath "$INSTDIR"
  File "/oname=LICENSE-SF-Pro.txt" "..\..\packaging\linux\LICENSE-SF-Pro.txt"
  File "/oname=LICENSE-Lucide.txt" "..\..\..\design\icons\lucide\LICENSE"

  WriteUninstaller "$INSTDIR\uninstall.exe"
  WriteRegStr HKCU "Software\${NAME}" "InstallDir" "$INSTDIR"

  # swiftcloud://
  WriteRegStr HKCU "Software\Classes\${SCHEME}" "" "URL:${NAME} sign-in"
  WriteRegStr HKCU "Software\Classes\${SCHEME}" "URL Protocol" ""
  WriteRegStr HKCU "Software\Classes\${SCHEME}\DefaultIcon" "" "$INSTDIR\swiftcloud.ico"
  WriteRegStr HKCU "Software\Classes\${SCHEME}\shell\open\command" "" '"$INSTDIR\swiftcloud.exe" "%1"'

  # The overlay's name and icon.
  WriteRegStr HKCU "Software\Classes\AppUserModelId\${APP_ID}" "DisplayName" "${NAME}"
  WriteRegStr HKCU "Software\Classes\AppUserModelId\${APP_ID}" "IconUri" "$INSTDIR\swiftcloud.ico"

  # Start menu
  CreateShortCut "$SMPROGRAMS\${NAME}.lnk" "$INSTDIR\swiftcloud.exe" "" "$INSTDIR\swiftcloud.ico" 0

  # Settings > Apps
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayName" "${NAME}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "Publisher" "${NAME}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayIcon" "$INSTDIR\swiftcloud.ico"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${UNINSTALL_KEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoRepair" 1
SectionEnd

Section "Uninstall"
  Delete "$SMPROGRAMS\${NAME}.lnk"
  DeleteRegKey HKCU "Software\Classes\${SCHEME}"
  DeleteRegKey HKCU "Software\Classes\AppUserModelId\${APP_ID}"
  DeleteRegKey HKCU "${UNINSTALL_KEY}"
  DeleteRegKey HKCU "Software\${NAME}"
  Delete "$INSTDIR\swiftcloud.exe"
  Delete "$INSTDIR\swiftcloud.ico"
  Delete "$INSTDIR\register-url-scheme.ps1"
  Delete "$INSTDIR\LICENSE-SF-Pro.txt"
  Delete "$INSTDIR\LICENSE-Lucide.txt"
  Delete "$INSTDIR\uninstall.exe"
  Delete "$INSTDIR\sf-symbols\*.*"
  RMDir "$INSTDIR\sf-symbols"
  RMDir "$INSTDIR"
SectionEnd
