; VSM self-extracting installer.
; Contains: vsm-server / vsm-client / vsm-poc + launcher + desktop shortcut.
; Build: makensis /DROOT=<repo root> packaging/vsm.nsi

!include "MUI2.nsh"

!ifndef ROOT
  !define ROOT "."
!endif

Name "VSM"
OutFile "${ROOT}\dist\vsm-setup-windows-x86_64.exe"
InstallDir "$LOCALAPPDATA\VSM"
RequestExecutionLevel user
ShowInstDetails show
Unicode true

!define MUI_ABORTWARNING
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_LANGUAGE "SimpChinese"

Section "Install"
  SetShellVarContext current
  SetOutPath $INSTDIR
  File "${ROOT}\staging\vsm-server.exe"
  File "${ROOT}\staging\vsm-client.exe"
  File "${ROOT}\staging\vsm-poc.exe"
  File "${ROOT}\staging\start-vsm.bat"

  ; Desktop shortcut: one click brings up both S side and C side.
  CreateShortCut "$DESKTOP\VSM.lnk" "$INSTDIR\start-vsm.bat" "" "$INSTDIR\vsm-client.exe" 0
SectionEnd
