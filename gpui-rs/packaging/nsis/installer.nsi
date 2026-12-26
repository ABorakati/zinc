; Zinc Windows installer (NSIS), a cargo-packager template.
;
; cargo-packager fills in the double-brace placeholders of this file and runs makensis on it. It replaces the default
; cargo-packager template (the `template` key under [package.metadata.packager.nsis] in
; gpui-rs/crates/zn-gpui-app/Cargo.toml), so everything below is Zinc's own. Build it with gpui-rs/scripts/package.ps1,
; which stages the payload and sets the environment variables read here:
;   ZN_BUNDLE_DIR      gpui-rs/dist/zinc (zinc-gpui.exe, vendor/, version.txt)
;   ZN_COMPONENTS_DIR  gpui-rs/dist/packager-components (installer/, word/, connector/)
;   ZN_BUILD_STAMP     <version>+<short-sha>-<yyyymmdd>, shown in Apps & features
;
; What it does (the same as the Inno Setup installer it replaces):
;   - per-user install into %LOCALAPPDATA%\Programs\Zinc, no administrator rights
;   - components: Zinc (always), Microsoft Word add-in, browser connector (all on by default) and a desktop shortcut
;   - registers the zinc: URL protocol and a Start menu shortcut under the current user
;   - an update or reinstall keeps the components that are installed; a new install gets all of them
;   - replaces an Inno Setup based Zinc: closes it, runs its uninstaller silently (library, attachments and settings
;     stay) and, if that fails, takes over its folder and drops its uninstall entry, so there is never a second Zinc
;   - silent install: /S (or the Inno switches /VERYSILENT /SILENT /SUPPRESSMSGBOXES, which already installed copies of
;     Zinc still send), /COMPONENTS="app,word,connector", /TASKS="desktopicon", /DIR="folder" (or /D=folder, last),
;     /ZNRELAUNCH (start Zinc again afterwards); /NORESTART and /LOG= are accepted and ignored
;   - uninstall keeps every library and attachment; it asks before removing settings and logs (default No) and then
;     deletes only the known settings and log files; silent: uninstall.exe /S [/REMOVEDATA]
;   - test hooks: /ZNTESTHIVE="file" (Word add-in into a private registry hive), /ZNAPPDATA="dir" (settings folder)
; Closing programs, registering the Word add-in and the connector, and the settings cleanup (known files only) run in
; zinc-installer-helper.ps1 (Windows PowerShell 5.1), called through nsExec.

!if "{{compression}}" == "off"
  SetCompress off
!else if "{{compression}}" == ""
  SetCompressor /SOLID lzma
!else
  SetCompressor /SOLID "{{compression}}"
!endif

Unicode true

!include MUI2.nsh
!include Sections.nsh
!include LogicLib.nsh
!include x64.nsh

!define MANUFACTURER "{{manufacturer}}"
!define PRODUCTNAME "{{product_name}}"
!define VERSION "{{version}}"
!define VERSIONWITHBUILD "{{version_with_build}}"
!define SHORTDESCRIPTION "{{short_description}}"
!define INSTALLERICON "{{installer_icon}}"
!define MAINBINARYNAME "{{main_binary_name}}"
!define MAINBINARYSRCPATH "{{main_binary_path}}"
!define IDENTIFIER "{{identifier}}"
!define COPYRIGHT "{{copyright}}"
!define OUTFILE "{{out_file}}"
!define PLUGINSPATH "{{additional_plugins_path}}"
!define UNINSTALLERSIGNCOMMAND "{{uninstaller_sign_cmd}}"

!define EXENAME "${MAINBINARYNAME}.exe"
!define UNINSTKEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCTNAME}"
; Setup's own key (the app keeps nothing here): the install folder, so that an update goes to the same place
!define MANUPRODUCTKEY "Software\${PRODUCTNAME}\Setup"
; The uninstall entry of the Inno Setup installer (AppId {C4D2B7A0-5E31-4F68-9A1B-3D8E6F20A5C7}) that this installer replaces
!define INNOKEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\{C4D2B7A0-5E31-4F68-9A1B-3D8E6F20A5C7}_is1"

; Folders staged by gpui-rs/scripts/package.ps1 (environment variables read by makensis)
!define ZNBUNDLE "$%ZN_BUNDLE_DIR%"
!define ZNCOMP "$%ZN_COMPONENTS_DIR%"
!define ZNSTAMP "$%ZN_BUILD_STAMP%"
!if "${ZNBUNDLE}" == ""
  !error "ZN_BUNDLE_DIR is not set. Build the installer with gpui-rs/scripts/package.ps1."
!endif
!if "${ZNCOMP}" == ""
  !error "ZN_COMPONENTS_DIR is not set. Build the installer with gpui-rs/scripts/package.ps1."
!endif
!if "${ZNSTAMP}" == ""
  !undef ZNSTAMP
  !define ZNSTAMP "${VERSION}"
!endif

; Optional components exist only when package.ps1 staged them (-SkipWord / -SkipConnector leave them out)
!if /FileExists "${ZNCOMP}\word\install.ps1"
  !define ZN_WITH_WORD
!endif
!if /FileExists "${ZNCOMP}\connector\install.ps1"
  !define ZN_WITH_CONNECTOR
!endif

Name "${PRODUCTNAME}"
BrandingText "${COPYRIGHT}"
OutFile "${OUTFILE}"

VIProductVersion "${VERSIONWITHBUILD}"
VIAddVersionKey "ProductName" "${PRODUCTNAME}"
VIAddVersionKey "FileDescription" "${SHORTDESCRIPTION}"
VIAddVersionKey "LegalCopyright" "${COPYRIGHT}"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${ZNSTAMP}"

!if "${PLUGINSPATH}" != ""
  !addplugindir "${PLUGINSPATH}"
!endif

!if "${UNINSTALLERSIGNCOMMAND}" != ""
  !uninstfinalize '${UNINSTALLERSIGNCOMMAND}'
!endif

; Per user: no administrator rights, no UAC prompt
RequestExecutionLevel user

InstallDir "$LOCALAPPDATA\Programs\${PRODUCTNAME}"
InstallDirRegKey HKCU "${MANUPRODUCTKEY}" "InstallDir"

!if "${INSTALLERICON}" != ""
  !define MUI_ICON "${INSTALLERICON}"
  !define MUI_UNICON "${INSTALLERICON}"
!endif
!define MUI_ABORTWARNING
!define MUI_COMPONENTSPAGE_SMALLDESC

Var ZnPS
Var ZnScript
Var ZnArgs
Var ZnRc
Var ZnDir
Var ZnWhat
Var ZnCloseAction
Var ZnCloseFlags
Var ZnExtra
Var ZnTestHive
Var ZnOptFound
Var ZnOptValue
Var ZnList
Var ZnItem
Var ZnHas
Var ZnNsisDir
Var ZnInnoDir
Var ZnInnoUninst
Var ZnExistingDir
Var ZnWordSkipped
Var ZnRemoveData
Var ZnCloseRc

; ---- installer pages
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_NOAUTOCLOSE
!define MUI_FINISHPAGE_RUN "$INSTDIR\${EXENAME}"
!define MUI_FINISHPAGE_RUN_TEXT "Launch Zinc"
!define MUI_FINISHPAGE_SHOWREADME "$INSTDIR\connector\connector-howto.html"
!define MUI_FINISHPAGE_SHOWREADME_TEXT "Show how to add the browser extension to Chrome or Edge"
!define MUI_PAGE_CUSTOMFUNCTION_SHOW ZnFinishShow
!insertmacro MUI_PAGE_FINISH

; ---- uninstaller pages
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "English"

; ---- shared functions (inserted twice: for the installer and, with the un. prefix, for the uninstaller)

; Reads one switch from the command line. In (stack): "/NAME=" to read a value (quotes around it are removed) or "/NAME"
; for a flag. Out: $ZnOptFound is "1" or "0"; $ZnOptValue is the value ("1" for a flag).
!macro ZN_DEFINE_GETOPT UN
Function ${UN}ZnGetOpt
  Exch $R0
  Push $R1
  Push $R2
  Push $R3
  Push $R4
  Push $R5
  Push $R6
  Push $R7
  StrCpy $ZnOptFound "0"
  StrCpy $ZnOptValue ""
  StrLen $R1 $CMDLINE
  StrLen $R2 $R0
  StrCpy $R3 0
  zn_go_loop:
    IntOp $R4 $R3 + $R2
    IntCmp $R4 $R1 zn_go_try zn_go_try zn_go_end
  zn_go_try:
    StrCpy $R5 $CMDLINE $R2 $R3
    StrCmp $R5 $R0 0 zn_go_next
    ; a switch starts at the beginning of the line or after a space
    StrCpy $R6 " "
    IntCmp $R3 0 zn_go_tok zn_go_tok 0
    IntOp $R7 $R3 - 1
    StrCpy $R6 $CMDLINE 1 $R7
  zn_go_tok:
    StrCmp $R6 " " 0 zn_go_next
    StrCpy $R6 $R0 1 -1
    StrCmp $R6 "=" zn_go_value
    ; a flag ends at a space or at the end of the line
    StrCpy $R6 $CMDLINE 1 $R4
    StrCmp $R6 "" zn_go_flag
    StrCmp $R6 " " zn_go_flag zn_go_next
  zn_go_flag:
    StrCpy $ZnOptFound "1"
    StrCpy $ZnOptValue "1"
    Goto zn_go_end
  zn_go_value:
    StrCpy $ZnOptFound "1"
    StrCpy $R6 $CMDLINE 1 $R4
    StrCmp $R6 '"' zn_go_quoted
  zn_go_plain:
    StrCpy $R6 $CMDLINE 1 $R4
    StrCmp $R6 "" zn_go_end
    StrCmp $R6 " " zn_go_end
    StrCpy $ZnOptValue "$ZnOptValue$R6"
    IntOp $R4 $R4 + 1
    Goto zn_go_plain
  zn_go_quoted:
    IntOp $R4 $R4 + 1
  zn_go_inquote:
    StrCpy $R6 $CMDLINE 1 $R4
    StrCmp $R6 "" zn_go_end
    StrCmp $R6 '"' zn_go_end
    StrCpy $ZnOptValue "$ZnOptValue$R6"
    IntOp $R4 $R4 + 1
    Goto zn_go_inquote
  zn_go_next:
    IntOp $R3 $R3 + 1
    Goto zn_go_loop
  zn_go_end:
  Pop $R7
  Pop $R6
  Pop $R5
  Pop $R4
  Pop $R3
  Pop $R2
  Pop $R1
  Pop $R0
FunctionEnd
!macroend

; Finds Windows PowerShell 5.1. The installer is a 32-bit program: Sysnative reaches the 64-bit PowerShell, which the
; 64-bit .NET Framework registration of the Word add-in needs.
!macro ZN_DEFINE_RUNHELPER UN
Function ${UN}ZnResolvePowerShell
  ${If} ${FileExists} "$WINDIR\Sysnative\WindowsPowerShell\v1.0\powershell.exe"
    StrCpy $ZnPS "$WINDIR\Sysnative\WindowsPowerShell\v1.0\powershell.exe"
  ${Else}
    StrCpy $ZnPS "$SYSDIR\WindowsPowerShell\v1.0\powershell.exe"
  ${EndIf}
FunctionEnd

; In: $ZnScript (the helper script), $ZnArgs (its arguments). Out: $ZnRc (the exit code; "error" when it did not start).
Function ${UN}ZnRunHelper
  Call ${UN}ZnResolvePowerShell
  nsExec::ExecToLog '"$ZnPS" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$ZnScript" $ZnArgs'
  Pop $ZnRc
FunctionEnd

; Closes Zinc in a folder. In: $ZnScript, $ZnDir (the install folder), $ZnWhat ("Setup" or "Uninstall") and $ZnCloseAction
; (the helper action that closes it). A silent run closes Zinc without asking, so it skips the check; a window asks first.
; Out: $ZnRc is the close action's exit code (0, or 4 when PreInstall -ReportWord found Word running).
Function ${UN}ZnEnsureClosed
  IfSilent zn_ec_close
  StrCpy $ZnArgs '-Action CheckRunning -InstallDir "$ZnDir"$ZnExtra'
  Call ${UN}ZnRunHelper
  ${If} $ZnRc != "0"
    MessageBox MB_OKCANCEL|MB_ICONQUESTION "Zinc is running.$\r$\n$\r$\nClick OK to close it now, or Cancel to stop." IDOK zn_ec_close
    Abort "Zinc is running. Close it and run $ZnWhat again."
  ${EndIf}
  zn_ec_close:
  StrCpy $ZnArgs '-Action $ZnCloseAction -InstallDir "$ZnDir"$ZnExtra$ZnCloseFlags'
  Call ${UN}ZnRunHelper
  ${If} $ZnRc != "0"
  ${AndIf} $ZnRc != "4"
    Abort "Zinc is running and did not close. Close it and run $ZnWhat again."
  ${EndIf}
FunctionEnd
!macroend

!insertmacro ZN_DEFINE_GETOPT ""
!insertmacro ZN_DEFINE_GETOPT "un."
!insertmacro ZN_DEFINE_RUNHELPER ""
!insertmacro ZN_DEFINE_RUNHELPER "un."

!macro ZN_OPT NAME
  Push "${NAME}"
  Call ZnGetOpt
!macroend

!macro ZN_UNOPT NAME
  Push "${NAME}"
  Call un.ZnGetOpt
!macroend

; Sets $ZnOptFound to "1" when a comma separated list holds an item (any case). In: $ZnList, $ZnItem. Out: $ZnHas.
Function ZnListHas
  Push $R0
  Push $R1
  Push $R2
  Push $R3
  Push $R4
  Push $R5
  StrCpy $ZnHas "0"
  StrCpy $R0 ",$ZnList,"
  StrCpy $R1 ",$ZnItem,"
  StrLen $R2 $R0
  StrLen $R3 $R1
  StrCpy $R4 0
  zn_lh_loop:
    IntOp $R5 $R4 + $R3
    IntCmp $R5 $R2 zn_lh_try zn_lh_try zn_lh_end
  zn_lh_try:
    StrCpy $R5 $R0 $R3 $R4
    StrCmp $R5 $R1 0 zn_lh_next
    StrCpy $ZnHas "1"
    Goto zn_lh_end
  zn_lh_next:
    IntOp $R4 $R4 + 1
    Goto zn_lh_loop
  zn_lh_end:
  Pop $R5
  Pop $R4
  Pop $R3
  Pop $R2
  Pop $R1
  Pop $R0
FunctionEnd

; ---- sections (they run in this order)

Section "-Prepare"
  Call ZnPrepare
SectionEnd

Section "Zinc" SecApp
  SectionIn RO
  SetOutPath "$INSTDIR"
  DetailPrint "Installing Zinc..."

  ; Drop the previous program folders and the files of older builds when updating in place
  RMDir /r "$INSTDIR\vendor"
  RMDir /r "$INSTDIR\reader-host"
  RMDir /r "$INSTDIR\note-host"
  RMDir /r "$INSTDIR\pdfium-licenses"
  Delete "$INSTDIR\zotero-next-gpui.exe"
  Delete "$INSTDIR\zhw.exe"
  Delete "$INSTDIR\zn_pdf.dll"

  File "${MAINBINARYSRCPATH}"
  File /r /x "${EXENAME}" "${ZNBUNDLE}\*"

  ; The helper script the uninstaller runs
  SetOutPath "$INSTDIR\installer"
  File "${ZNCOMP}\installer\zinc-installer-helper.ps1"
  SetOutPath "$INSTDIR"

  WriteUninstaller "$INSTDIR\uninstall.exe"

  ; Start menu shortcut
  CreateShortcut "$SMPROGRAMS\${PRODUCTNAME}.lnk" "$INSTDIR\${EXENAME}" "" "$INSTDIR\vendor\icon.ico" 0

  ; The zinc: URL protocol (current user)
  WriteRegStr HKCU "Software\Classes\zinc" "" "URL:Zinc Protocol"
  WriteRegStr HKCU "Software\Classes\zinc" "URL Protocol" ""
  WriteRegStr HKCU "Software\Classes\zinc\DefaultIcon" "" "$\"$INSTDIR\${EXENAME}$\",0"
  WriteRegStr HKCU "Software\Classes\zinc\shell\open\command" "" "$\"$INSTDIR\${EXENAME}$\" $\"%1$\""
SectionEnd

!ifdef ZN_WITH_WORD
Section "Microsoft Word add-in" SecWord
  ${If} $ZnWordSkipped == "1"
    DetailPrint "Microsoft Word is running: the Word add-in is left as it is."
  ${Else}
    DetailPrint "Installing the Word add-in..."
    RMDir /r "$INSTDIR\word"
    SetOutPath "$INSTDIR\word"
    File /r "${ZNCOMP}\word\*"
    SetOutPath "$INSTDIR"
  ${EndIf}
SectionEnd
!else
Section "-Word add-in (not in this build)" SecWord
SectionEnd
!endif

!ifdef ZN_WITH_CONNECTOR
Section "Browser connector" SecConn
  DetailPrint "Installing the browser connector..."
  RMDir /r "$INSTDIR\connector\extension"
  Delete "$INSTDIR\connector\zotero-next-host.exe"
  Delete "$INSTDIR\connector\com.zotero_next.connector_host.json"
  SetOutPath "$INSTDIR\connector"
  File /r "${ZNCOMP}\connector\*"
  SetOutPath "$INSTDIR"
  ${If} ${FileExists} "$INSTDIR\connector\connector-howto.html"
    CreateShortcut "$SMPROGRAMS\Zinc Connector - how to install.lnk" "$INSTDIR\connector\connector-howto.html" "" "$INSTDIR\vendor\icon.ico" 0
  ${EndIf}
SectionEnd
!else
Section "-Browser connector (not in this build)" SecConn
SectionEnd
!endif

Section /o "Desktop shortcut" SecDesktop
  SetOutPath "$INSTDIR"
  CreateShortcut "$DESKTOP\${PRODUCTNAME}.lnk" "$INSTDIR\${EXENAME}" "" "$INSTDIR\vendor\icon.ico" 0
SectionEnd

Section "-Finish"
  ; Apps & features entry (current user)
  WriteRegStr HKCU "${MANUPRODUCTKEY}" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTKEY}" "DisplayName" "${PRODUCTNAME}"
  WriteRegStr HKCU "${UNINSTKEY}" "DisplayIcon" "$INSTDIR\vendor\icon.ico"
  WriteRegStr HKCU "${UNINSTKEY}" "DisplayVersion" "${ZNSTAMP}"
  WriteRegStr HKCU "${UNINSTKEY}" "Publisher" "${MANUFACTURER}"
  WriteRegStr HKCU "${UNINSTKEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTKEY}" "UninstallString" "$\"$INSTDIR\uninstall.exe$\""
  WriteRegStr HKCU "${UNINSTKEY}" "QuietUninstallString" "$\"$INSTDIR\uninstall.exe$\" /S"
  WriteRegDWORD HKCU "${UNINSTKEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTKEY}" "NoRepair" 1
  SectionGetSize ${SecApp} $0
  ${If} ${SectionIsSelected} ${SecWord}
    SectionGetSize ${SecWord} $1
    IntOp $0 $0 + $1
  ${EndIf}
  ${If} ${SectionIsSelected} ${SecConn}
    SectionGetSize ${SecConn} $1
    IntOp $0 $0 + $1
  ${EndIf}
  WriteRegDWORD HKCU "${UNINSTKEY}" "EstimatedSize" $0

  ; Register the browser connector and the Word add-in for the current user
  StrCpy $1 ""
  ${If} $ZnWordSkipped == "1"
    StrCpy $1 "$1 -SkipWord"
  ${ElseIfNot} ${SectionIsSelected} ${SecWord}
    StrCpy $1 "$1 -SkipWord"
  ${EndIf}
  ${IfNot} ${SectionIsSelected} ${SecConn}
    StrCpy $1 "$1 -SkipConnector"
  ${EndIf}
  DetailPrint "Registering the browser connector and the Word add-in..."
  StrCpy $ZnScript "$INSTDIR\installer\zinc-installer-helper.ps1"
  StrCpy $ZnArgs '-Action PostInstall -InstallDir "$INSTDIR"$1$ZnExtra'
  Call ZnRunHelper

  ; The helper exit code: 1 connector not registered, 2 Word add-in not registered
  IfSilent zn_fin_done
  IntOp $2 $ZnRc & 1
  ${If} $2 <> 0
    MessageBox MB_OK|MB_ICONEXCLAMATION "Zinc is installed, but the browser connector could not be registered.$\r$\n$\r$\nYou can try again with: powershell -ExecutionPolicy Bypass -File $\"$INSTDIR\connector\install.ps1$\" -ManifestDir $\"$INSTDIR\connector$\""
  ${EndIf}
  IntOp $2 $ZnRc & 2
  ${If} $2 <> 0
    MessageBox MB_OK|MB_ICONEXCLAMATION "Zinc is installed, but the Word add-in could not be registered.$\r$\n$\r$\nYou can try again with: powershell -ExecutionPolicy Bypass -File $\"$INSTDIR\word\install.ps1$\" -AddinDir $\"$INSTDIR\word\addin$\""
  ${EndIf}
  zn_fin_done:
SectionEnd

Section "Uninstall"
  StrCpy $ZnScript "$INSTDIR\installer\zinc-installer-helper.ps1"
  StrCpy $ZnWhat "Uninstall"
  StrCpy $ZnCloseAction "CloseApp"
  StrCpy $ZnDir "$INSTDIR"

  ; Settings and logs go only when asked (default No). The library and the attachments always stay.
  StrCpy $ZnRemoveData "0"
  IfSilent zn_un_silent
  MessageBox MB_YESNO|MB_DEFBUTTON2|MB_ICONQUESTION "Also remove your Zinc settings and logs?$\r$\n$\r$\nYour library and PDF attachments are never removed. Choose No to keep settings and logs." IDNO zn_un_asked
  StrCpy $ZnRemoveData "1"
  Goto zn_un_asked
  zn_un_silent:
  !insertmacro ZN_UNOPT "/REMOVEDATA"
  ${If} $ZnOptFound == "1"
    StrCpy $ZnRemoveData "1"
  ${EndIf}
  zn_un_asked:

  ${If} ${FileExists} "$ZnScript"
    Call un.ZnEnsureClosed

    ; Microsoft Word holds the add-in: wait for it to close (a silent run goes on and leaves the add-in registered)
    ${If} ${FileExists} "$INSTDIR\word\uninstall.ps1"
    ${AndIf} $ZnTestHive == ""
      zn_un_wordloop:
      StrCpy $ZnArgs '-Action CheckWord -InstallDir "$INSTDIR"$ZnExtra'
      Call un.ZnRunHelper
      ${If} $ZnRc != "0"
        IfSilent zn_un_wordgo
        MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "Microsoft Word is running, and the Word add-in cannot be removed while it is open.$\r$\n$\r$\nClose Word, then click Retry. Click Cancel to stop." IDRETRY zn_un_wordloop
        Abort "Uninstall stopped: Microsoft Word is open."
      ${EndIf}
      zn_un_wordgo:
    ${EndIf}

    DetailPrint "Unregistering the browser connector and the Word add-in..."
    ${If} $ZnRemoveData == "1"
      StrCpy $ZnArgs '-Action PreUninstall -InstallDir "$INSTDIR" -RemoveSettings$ZnExtra'
    ${Else}
      StrCpy $ZnArgs '-Action PreUninstall -InstallDir "$INSTDIR"$ZnExtra'
    ${EndIf}
    Call un.ZnRunHelper
  ${EndIf}

  ; Program files only: nothing outside these folders is touched
  Delete "$INSTDIR\${EXENAME}"
  Delete "$INSTDIR\bin\zinc.exe"
  RMDir "$INSTDIR\bin"
  Delete "$INSTDIR\DirectML.dll"
  Delete "$INSTDIR\msvcp140*.dll"
  Delete "$INSTDIR\vcruntime140*.dll"
  Delete "$INSTDIR\version.txt"
  Delete "$INSTDIR\zotero-next-gpui.exe"
  Delete "$INSTDIR\zhw.exe"
  Delete "$INSTDIR\zn_pdf.dll"
  RMDir /r "$INSTDIR\vendor"
  RMDir /r "$INSTDIR\word"
  RMDir /r "$INSTDIR\connector"
  RMDir /r "$INSTDIR\installer"
  RMDir /r "$INSTDIR\reader-host"
  RMDir /r "$INSTDIR\note-host"
  RMDir /r "$INSTDIR\pdfium-licenses"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"

  Delete "$SMPROGRAMS\${PRODUCTNAME}.lnk"
  Delete "$SMPROGRAMS\Zinc Connector - how to install.lnk"
  Delete "$DESKTOP\${PRODUCTNAME}.lnk"

  DeleteRegKey HKCU "Software\Classes\zinc"
  DeleteRegValue HKCU "Software\ZoteroNextWord" "Launcher"
  DeleteRegKey HKCU "${UNINSTKEY}"
  DeleteRegKey HKCU "${MANUPRODUCTKEY}"
  DeleteRegKey /ifempty HKCU "Software\${PRODUCTNAME}"
SectionEnd

; ---- component descriptions (shown on the components page)

!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${SecApp} "Zinc, with its citation styles, translators and fonts."
  !insertmacro MUI_DESCRIPTION_TEXT ${SecWord} "Cite from your library inside Microsoft Word."
  !insertmacro MUI_DESCRIPTION_TEXT ${SecConn} "Save from Chrome or Edge without Zinc being open."
  !insertmacro MUI_DESCRIPTION_TEXT ${SecDesktop} "Put a Zinc shortcut on the desktop."
!insertmacro MUI_FUNCTION_DESCRIPTION_END

; ---- callbacks

Function .onInit
  ${If} ${RunningX64}
    SetRegView 64
  ${EndIf}
  SetShellVarContext current

  ; The Inno Setup switches that already installed copies of Zinc send also mean a silent run
  !insertmacro ZN_OPT "/VERYSILENT"
  ${If} $ZnOptFound == "1"
    SetSilent silent
  ${EndIf}
  !insertmacro ZN_OPT "/SILENT"
  ${If} $ZnOptFound == "1"
    SetSilent silent
  ${EndIf}
  !insertmacro ZN_OPT "/SUPPRESSMSGBOXES"
  ${If} $ZnOptFound == "1"
    SetSilent silent
  ${EndIf}

  ; Test hooks, passed on to the helper script
  StrCpy $ZnExtra ""
  StrCpy $ZnTestHive ""
  !insertmacro ZN_OPT "/ZNTESTHIVE="
  ${If} $ZnOptFound == "1"
  ${AndIf} $ZnOptValue != ""
    StrCpy $ZnTestHive $ZnOptValue
    StrCpy $ZnExtra '$ZnExtra -TestHive "$ZnOptValue"'
  ${EndIf}
  !insertmacro ZN_OPT "/ZNAPPDATA="
  ${If} $ZnOptFound == "1"
  ${AndIf} $ZnOptValue != ""
    StrCpy $ZnExtra '$ZnExtra -AppDataOverride "$ZnOptValue"'
  ${EndIf}

  ; Installs found before this one: NSIS (its uninstall entry) and Inno Setup
  ReadRegStr $ZnNsisDir HKCU "${UNINSTKEY}" "InstallLocation"
  ReadRegStr $ZnInnoUninst HKCU "${INNOKEY}" "UninstallString"
  ReadRegStr $ZnInnoDir HKCU "${INNOKEY}" "Inno Setup: App Path"
  ${If} $ZnInnoDir == ""
    ReadRegStr $ZnInnoDir HKCU "${INNOKEY}" "InstallLocation"
  ${EndIf}
  StrCpy $0 $ZnInnoUninst 1
  ${If} $0 == '"'
    StrCpy $ZnInnoUninst $ZnInnoUninst "" 1
    StrCpy $ZnInnoUninst $ZnInnoUninst -1
  ${EndIf}
  StrCpy $0 $ZnInnoDir 1 -1
  ${If} $0 == "\"
    StrCpy $ZnInnoDir $ZnInnoDir -1
  ${EndIf}
  ${IfNot} ${FileExists} "$ZnInnoUninst"
    StrCpy $ZnInnoUninst ""
  ${EndIf}
  ${If} $ZnInnoDir == ""
    StrCpy $ZnInnoUninst ""
  ${EndIf}

  ; The install folder: /DIR=, else the folder of the earlier install, else %LOCALAPPDATA%\Programs\Zinc
  !insertmacro ZN_OPT "/DIR="
  ${If} $ZnOptFound == "1"
  ${AndIf} $ZnOptValue != ""
    StrCpy $INSTDIR $ZnOptValue
  ${ElseIf} $ZnInnoUninst != ""
  ${AndIf} $ZnNsisDir == ""
  ${AndIf} $INSTDIR == "$LOCALAPPDATA\Programs\${PRODUCTNAME}"
    StrCpy $INSTDIR $ZnInnoDir
  ${EndIf}
  StrCpy $0 $INSTDIR 1 -1
  ${If} $0 == "\"
    StrCpy $INSTDIR $INSTDIR -1
  ${EndIf}

  ; An update keeps the components that are installed; a new install gets all of them
  StrCpy $ZnExistingDir $ZnNsisDir
  ${If} $ZnExistingDir == ""
    StrCpy $ZnExistingDir $ZnInnoDir
  ${EndIf}
  ${If} $ZnExistingDir != ""
    ${IfNot} ${FileExists} "$ZnExistingDir\word\uninstall.ps1"
      !insertmacro UnselectSection ${SecWord}
    ${EndIf}
    ${IfNot} ${FileExists} "$ZnExistingDir\connector\uninstall.ps1"
      !insertmacro UnselectSection ${SecConn}
    ${EndIf}
    ${If} ${FileExists} "$DESKTOP\${PRODUCTNAME}.lnk"
      !insertmacro SelectSection ${SecDesktop}
    ${EndIf}
  ${EndIf}

  ; /COMPONENTS="app,word,connector" and /TASKS="desktopicon" choose exactly what they list
  !insertmacro ZN_OPT "/COMPONENTS="
  ${If} $ZnOptFound == "1"
    StrCpy $ZnList $ZnOptValue
    StrCpy $ZnItem "word"
    Call ZnListHas
    ${If} $ZnHas == "1"
      !insertmacro SelectSection ${SecWord}
    ${Else}
      !insertmacro UnselectSection ${SecWord}
    ${EndIf}
    StrCpy $ZnItem "connector"
    Call ZnListHas
    ${If} $ZnHas == "1"
      !insertmacro SelectSection ${SecConn}
    ${Else}
      !insertmacro UnselectSection ${SecConn}
    ${EndIf}
  ${EndIf}
  !insertmacro ZN_OPT "/TASKS="
  ${If} $ZnOptFound == "1"
    StrCpy $ZnList $ZnOptValue
    StrCpy $ZnItem "desktopicon"
    Call ZnListHas
    ${If} $ZnHas == "1"
      !insertmacro SelectSection ${SecDesktop}
    ${Else}
      !insertmacro UnselectSection ${SecDesktop}
    ${EndIf}
  ${EndIf}

  ; Components this build does not carry
!ifndef ZN_WITH_WORD
  !insertmacro UnselectSection ${SecWord}
!endif
!ifndef ZN_WITH_CONNECTOR
  !insertmacro UnselectSection ${SecConn}
!endif
FunctionEnd

; Runs first in the install: replaces an Inno Setup based Zinc, closes Zinc, waits for Word, drops deselected components.
Function ZnPrepare
  InitPluginsDir
  File "/oname=$PLUGINSDIR\zinc-installer-helper.ps1" "${ZNCOMP}\installer\zinc-installer-helper.ps1"
  StrCpy $ZnScript "$PLUGINSDIR\zinc-installer-helper.ps1"
  StrCpy $ZnWhat "Setup"
  StrCpy $ZnCloseAction "PreInstall"

  ; An Inno Setup based Zinc is removed first. Its uninstaller keeps the library, attachments and settings.
  ${If} $ZnInnoUninst != ""
    StrCpy $ZnDir $ZnInnoDir
    Call ZnEnsureClosed
    DetailPrint "Removing the earlier Zinc installation..."
    ; _?= runs the uninstaller in place, so that this installer can wait for it
    ExecWait '"$ZnInnoUninst" /VERYSILENT /SUPPRESSMSGBOXES /NORESTART "_?=$ZnInnoDir"' $0
    DetailPrint "The earlier uninstaller exited with code $0"
    Delete "$ZnInnoDir\unins000.exe"
    Delete "$ZnInnoDir\unins000.dat"
    Delete "$ZnInnoDir\unins000.msg"
    DeleteRegKey HKCU "${INNOKEY}"
    ${If} ${FileExists} "$ZnInnoDir\${EXENAME}"
      ; The uninstaller did not finish: install over that folder, so there is still only one Zinc
      DetailPrint "The earlier installation could not be removed: installing over its folder."
      StrCpy $INSTDIR $ZnInnoDir
    ${Else}
      RMDir "$ZnInnoDir"
    ${EndIf}
  ${EndIf}

  ; Zinc and, when the connector is selected, the connector host in the install folder. Stopping the host deletes or
  ; renames its exe, so an update that leaves the connector alone does not do it. (Removing the connector stops the
  ; host itself, in RemoveComponent below.) The same helper run reports whether Word runs (exit 4), which saves
  ; starting PowerShell again for the first Word check below.
  StrCpy $ZnCloseFlags " -ReportWord"
!ifdef ZN_WITH_CONNECTOR
  ${If} ${SectionIsSelected} ${SecConn}
    StrCpy $ZnCloseFlags "$ZnCloseFlags -StopConnector"
  ${EndIf}
!endif
  StrCpy $ZnDir $INSTDIR
  Call ZnEnsureClosed
  StrCpy $ZnCloseRc $ZnRc
  StrCpy $ZnCloseFlags ""

  ; Word cannot change its add-in while it runs: a window asks, a silent run leaves the add-in as it is.
  ; Ask only when this build offers the add-in and it is installed or selected.
  StrCpy $ZnWordSkipped "0"
!ifdef ZN_WITH_WORD
  StrCpy $0 "0"
  ${If} ${SectionIsSelected} ${SecWord}
    StrCpy $0 "1"
  ${EndIf}
  ${If} ${FileExists} "$INSTDIR\word\uninstall.ps1"
    StrCpy $0 "1"
  ${EndIf}
  ${If} $0 == "1"
  ${AndIf} $ZnTestHive == ""
    StrCpy $ZnRc "0"
    ${If} $ZnCloseRc == "4"
      StrCpy $ZnRc "1"
    ${EndIf}
    Goto zn_wg_check
    zn_wg_loop:
    StrCpy $ZnArgs '-Action CheckWord -InstallDir "$INSTDIR"$ZnExtra'
    Call ZnRunHelper
    zn_wg_check:
    ${If} $ZnRc != "0"
      IfSilent zn_wg_skip
      MessageBox MB_YESNOCANCEL|MB_ICONQUESTION "Microsoft Word is running, and the Word add-in cannot be changed while it is open.$\r$\n$\r$\nClose Word, then click Yes to continue.$\r$\nClick No to leave the Word add-in as it is this time, or Cancel to stop." IDYES zn_wg_loop IDNO zn_wg_skip
      Abort "Setup stopped: Microsoft Word is open."
      zn_wg_skip:
      StrCpy $ZnWordSkipped "1"
    ${EndIf}
  ${EndIf}
!endif

  ; Components that were installed and are deselected now. A component this build does not offer is not
  ; deselected: it stays installed and registered as it is.
!ifdef ZN_WITH_CONNECTOR
  ${IfNot} ${SectionIsSelected} ${SecConn}
    ${If} ${FileExists} "$INSTDIR\connector\uninstall.ps1"
      DetailPrint "Removing the browser connector..."
      StrCpy $ZnArgs '-Action RemoveComponent -Component connector -InstallDir "$INSTDIR"$ZnExtra'
      Call ZnRunHelper
      Delete "$SMPROGRAMS\Zinc Connector - how to install.lnk"
    ${EndIf}
  ${EndIf}
!endif
!ifdef ZN_WITH_WORD
  ${IfNot} ${SectionIsSelected} ${SecWord}
    ${If} ${FileExists} "$INSTDIR\word\uninstall.ps1"
    ${AndIf} $ZnWordSkipped == "0"
      DetailPrint "Removing the Word add-in..."
      StrCpy $ZnArgs '-Action RemoveComponent -Component word -InstallDir "$INSTDIR"$ZnExtra'
      Call ZnRunHelper
    ${EndIf}
  ${EndIf}
!endif
FunctionEnd

; The finish page offers the connector how-to only when the connector was installed
Function ZnFinishShow
  ${IfNot} ${SectionIsSelected} ${SecConn}
    ShowWindow $mui.FinishPage.ShowReadme 0
  ${EndIf}
FunctionEnd

Function .onInstSuccess
  IfSilent 0 zn_ois_done
  !insertmacro ZN_OPT "/ZNRELAUNCH"
  ${If} $ZnOptFound == "1"
    SetOutPath "$INSTDIR"
    Exec '"$INSTDIR\${EXENAME}"'
  ${EndIf}
  zn_ois_done:
FunctionEnd

Function un.onInit
  ${If} ${RunningX64}
    SetRegView 64
  ${EndIf}
  SetShellVarContext current
  StrCpy $ZnExtra ""
  StrCpy $ZnTestHive ""
  !insertmacro ZN_UNOPT "/ZNTESTHIVE="
  ${If} $ZnOptFound == "1"
  ${AndIf} $ZnOptValue != ""
    StrCpy $ZnTestHive $ZnOptValue
    StrCpy $ZnExtra '$ZnExtra -TestHive "$ZnOptValue"'
  ${EndIf}
  !insertmacro ZN_UNOPT "/ZNAPPDATA="
  ${If} $ZnOptFound == "1"
  ${AndIf} $ZnOptValue != ""
    StrCpy $ZnExtra '$ZnExtra -AppDataOverride "$ZnOptValue"'
  ${EndIf}
FunctionEnd
