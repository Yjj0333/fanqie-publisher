Unicode true
!include "MUI2.nsh"

!define APPNAME "Fanqie Publisher"
!define APPEXE "FanqiePublisher.exe"
!define APPVERSION "0.1.0"

Name "${APPNAME}"
OutFile "FanqiePublisher_0.1.0_x64-setup.exe"
InstallDir "$LOCALAPPDATA\Programs\FanqiePublisher"
InstallDirRegKey HKCU "Software\FanqiePublisher" "InstallDir"
RequestExecutionLevel user
SetCompressor /SOLID lzma

!define MUI_ABORTWARNING
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "SimpChinese"

Section "Fanqie Publisher" SecMain
  SetOutPath "$INSTDIR"
  File /r "dist\FanqiePublisher\*.*"
  WriteUninstaller "$INSTDIR\uninstall.exe"

  CreateDirectory "$SMPROGRAMS\Fanqie Publisher"
  CreateShortcut "$SMPROGRAMS\Fanqie Publisher\Fanqie Publisher.lnk" "$INSTDIR\${APPEXE}" "" "$INSTDIR\${APPEXE}" 0
  CreateShortcut "$DESKTOP\Fanqie Publisher.lnk" "$INSTDIR\${APPEXE}" "" "$INSTDIR\${APPEXE}" 0

  WriteRegStr HKCU "Software\FanqiePublisher" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\FanqiePublisher" "DisplayName" "${APPNAME}"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\FanqiePublisher" "DisplayVersion" "${APPVERSION}"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\FanqiePublisher" "Publisher" "Fanqie Publisher"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\FanqiePublisher" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\FanqiePublisher" "DisplayIcon" "$INSTDIR\${APPEXE}"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\FanqiePublisher" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\FanqiePublisher" "NoModify" 1
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\FanqiePublisher" "NoRepair" 1
SectionEnd

Section "Uninstall"
  Delete "$DESKTOP\Fanqie Publisher.lnk"
  RMDir /r "$SMPROGRAMS\Fanqie Publisher"
  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\FanqiePublisher"
  DeleteRegKey HKCU "Software\FanqiePublisher"
  RMDir /r "$INSTDIR"
SectionEnd
