; Installeur Windows d'OSTranslator (NSIS 3, Unicode).
;
; Compilation : makensis /DVERSION=0.1.0 /DSTAGE=<dossier> /DOUTFILE=<setup.exe> ostranslator.nsi
; <dossier> contient ostranslator.exe, tesseract\ (Tesseract UB Mannheim + tessdata),
; config.example.toml, README.md et LICENSE.

Unicode true
ManifestDPIAware true
SetCompressor /SOLID lzma

!ifndef VERSION
  !define VERSION "0.0.0"
!endif
!ifndef STAGE
  !define STAGE "stage"
!endif
!ifndef OUTFILE
  !define OUTFILE "OSTranslator-${VERSION}-setup.exe"
!endif

!define APP "OSTranslator"
!define EXE "ostranslator.exe"
!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP}"

Name "${APP} ${VERSION}"
OutFile "${OUTFILE}"
InstallDir "$PROGRAMFILES64\${APP}"
InstallDirRegKey HKLM "Software\${APP}" "InstallDir"
RequestExecutionLevel admin
BrandingText "${APP} ${VERSION}"

VIProductVersion "${VERSION}.0"
VIAddVersionKey /LANG=1036 "ProductName" "${APP}"
VIAddVersionKey /LANG=1036 "FileDescription" "Installeur ${APP}"
VIAddVersionKey /LANG=1036 "FileVersion" "${VERSION}"
VIAddVersionKey /LANG=1036 "ProductVersion" "${VERSION}"
VIAddVersionKey /LANG=1036 "LegalCopyright" "Apache-2.0"

!include "MUI2.nsh"
!include "x64.nsh"

!define MUI_ICON "..\..\assets\ostranslator.ico"
!define MUI_UNICON "..\..\assets\ostranslator.ico"
!define MUI_ABORTWARNING
!define MUI_FINISHPAGE_RUN "$INSTDIR\${EXE}"
!define MUI_FINISHPAGE_RUN_TEXT "Lancer OSTranslator"
!define MUI_FINISHPAGE_SHOWREADME "$INSTDIR\README.md"
!define MUI_FINISHPAGE_SHOWREADME_TEXT "Lire le guide (README)"
!define MUI_FINISHPAGE_SHOWREADME_NOTCHECKED

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_LICENSE "${STAGE}\LICENSE"
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "French"

Function .onInit
  ${IfNot} ${RunningX64}
    MessageBox MB_ICONSTOP "OSTranslator nécessite Windows 64 bits."
    Abort
  ${EndIf}
  SetRegView 64
FunctionEnd

Function un.onInit
  SetRegView 64
FunctionEnd

Section "OSTranslator (requis)" SecMain
  SectionIn RO
  SetOutPath "$INSTDIR"
  File "${STAGE}\${EXE}"
  File "${STAGE}\config.example.toml"
  File "${STAGE}\README.md"
  File "${STAGE}\LICENSE"
  ; Tesseract OCR et ses langues, détectés automatiquement par OSTranslator.
  SetOutPath "$INSTDIR\tesseract"
  File /r "${STAGE}\tesseract\*.*"
  SetOutPath "$INSTDIR"

  WriteUninstaller "$INSTDIR\uninstall.exe"
  WriteRegStr HKLM "Software\${APP}" "InstallDir" "$INSTDIR"
  WriteRegStr HKLM "${UNINST_KEY}" "DisplayName" "${APP}"
  WriteRegStr HKLM "${UNINST_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKLM "${UNINST_KEY}" "Publisher" "${APP}"
  WriteRegStr HKLM "${UNINST_KEY}" "DisplayIcon" "$INSTDIR\${EXE}"
  WriteRegStr HKLM "${UNINST_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKLM "${UNINST_KEY}" "URLInfoAbout" "https://github.com/kibagami-nc/OSTranslator"
  WriteRegStr HKLM "${UNINST_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKLM "${UNINST_KEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKLM "${UNINST_KEY}" "NoModify" 1
  WriteRegDWORD HKLM "${UNINST_KEY}" "NoRepair" 1

  CreateDirectory "$SMPROGRAMS\${APP}"
  CreateShortcut "$SMPROGRAMS\${APP}\${APP}.lnk" "$INSTDIR\${EXE}"
  ; Ouvre une console pour suivre l'installation du moteur de traduction hors ligne.
  CreateShortcut "$SMPROGRAMS\${APP}\Installer la traduction hors ligne (LibreTranslate).lnk" \
    "$SYSDIR\cmd.exe" '/k ""$INSTDIR\${EXE}" --install-libretranslate"' "$INSTDIR\${EXE}"
  CreateShortcut "$SMPROGRAMS\${APP}\Désinstaller ${APP}.lnk" "$INSTDIR\uninstall.exe"
SectionEnd

Section "Ajouter au PATH (commande ostranslator)" SecPath
  nsExec::ExecToLog 'powershell -NoProfile -ExecutionPolicy Bypass -Command "$$d = \"$INSTDIR\"; $$p = [Environment]::GetEnvironmentVariable(\"Path\", \"Machine\"); if ((($$p -split \";\") | Where-Object { $$_ -eq $$d }).Count -eq 0) { [Environment]::SetEnvironmentVariable(\"Path\", $$p.TrimEnd(\";\") + \";\" + $$d, \"Machine\") }"'
  WriteRegDWORD HKLM "Software\${APP}" "AddedToPath" 1
SectionEnd

Section /o "Raccourci sur le bureau" SecDesktop
  CreateShortcut "$DESKTOP\${APP}.lnk" "$INSTDIR\${EXE}"
SectionEnd

!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${SecMain} "OSTranslator et Tesseract OCR (avec les langues courantes)."
  !insertmacro MUI_DESCRIPTION_TEXT ${SecPath} "Permet de lancer ostranslator depuis un terminal (ex. ostranslator --target fr)."
  !insertmacro MUI_DESCRIPTION_TEXT ${SecDesktop} "Ajoute un raccourci OSTranslator sur le bureau."
!insertmacro MUI_FUNCTION_DESCRIPTION_END

Section "Uninstall"
  ; Arrête une instance en cours pour pouvoir supprimer l'exécutable.
  nsExec::Exec 'taskkill /F /IM ${EXE}'

  ReadRegDWORD $0 HKLM "Software\${APP}" "AddedToPath"
  ${If} $0 == 1
    nsExec::ExecToLog 'powershell -NoProfile -ExecutionPolicy Bypass -Command "$$d = \"$INSTDIR\"; $$p = [Environment]::GetEnvironmentVariable(\"Path\", \"Machine\"); [Environment]::SetEnvironmentVariable(\"Path\", ((($$p -split \";\") | Where-Object { $$_ -and $$_ -ne $$d }) -join \";\"), \"Machine\")"'
  ${EndIf}

  Delete "$DESKTOP\${APP}.lnk"
  RMDir /r "$SMPROGRAMS\${APP}"
  RMDir /r "$INSTDIR\tesseract"
  Delete "$INSTDIR\${EXE}"
  Delete "$INSTDIR\config.example.toml"
  Delete "$INSTDIR\README.md"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"

  DeleteRegKey HKLM "${UNINST_KEY}"
  DeleteRegKey HKLM "Software\${APP}"
  ; La configuration et LibreTranslate (dossiers utilisateur) sont conservés.
SectionEnd
