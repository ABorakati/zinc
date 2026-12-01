; Zinc Windows NSIS installer hooks
;
; Implements the four standard lifecycle macros:
;   - NSIS_HOOK_PREINSTALL   : close running Zinc; stop running browser connector hosts and
;                              move a locked host aside (.old-<timestamp>); remove legacy Bun files.
;   - NSIS_HOOK_POSTINSTALL  : create Connector how-to Start-menu shortcut; register browser
;                              connector and Word COM add-in (skipping Word with a log line when
;                              Microsoft Word is running).
;   - NSIS_HOOK_PREUNINSTALL : close running Zinc; stop connector hosts; prompt whether to remove
;                              settings/logs (default No = keep; silent /REMOVEDATA); unregister
;                              connector and Word add-in; perform library-safe settings cleanup.
;   - NSIS_HOOK_POSTUNINSTALL: remove extra shortcuts and leftover connector runtime files.
;
; Note: cargo-packager 0.11.8 does not natively support an `installer-hooks` config key.
; `gpui-rs/scripts/package.ps1` includes this file in a patched copy of cargo-packager's
; `installer.nsi` template and invokes all four macros at the matching lifecycle points.

!include "LogicLib.nsh"

Var /GLOBAL ZN_PS
Var /GLOBAL ZN_RM_FLAG

!macro ZN_RESOLVE_POWERSHELL
  ; NSIS runs as a 32-bit process on 64-bit Windows; Sysnative resolves 64-bit PowerShell 5.1,
  ; which is required for 64-bit .NET Framework 4.8 COM registration of the Word add-in.
  IfFileExists "$WINDIR\Sysnative\WindowsPowerShell\v1.0\powershell.exe" 0 +3
    StrCpy $ZN_PS "$WINDIR\Sysnative\WindowsPowerShell\v1.0\powershell.exe"
    Goto +2
  StrCpy $ZN_PS "$SYSDIR\WindowsPowerShell\v1.0\powershell.exe"
!macroend

!macro ZN_ENSURE_APP_CLOSED LABEL_PREFIX ACTION_WORD
  System::Call 'Kernel32::SetEnvironmentVariable(t "ZN_INSTDIR", t "$INSTDIR")'

  ${LABEL_PREFIX}_check_app:
  nsExec::ExecToStack `"$ZN_PS" -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command "$$d = ([IO.Path]::GetFullPath($$env:ZN_INSTDIR).TrimEnd([char]92) + [char]92).ToLowerInvariant(); $$n = @('zinc-gpui.exe','zotero-next-gpui.exe','zhw.exe'); $$p = @(Get-CimInstance Win32_Process | Where-Object { $$n -contains $$_.Name.ToLowerInvariant() -and $$_.ExecutablePath -and $$_.ExecutablePath.ToLowerInvariant().StartsWith($$d) }); if ($$p.Count -gt 0) { exit 1 } else { exit 0 }"`
  Pop $0
  Pop $1
  ${If} $0 != 0
    IfSilent ${LABEL_PREFIX}_close_silent
    MessageBox MB_OKCANCEL|MB_ICONQUESTION "Zinc is running.$\r$\n$\r$\nClick OK to close it now, or Cancel to stop." IDOK ${LABEL_PREFIX}_close_now
    Abort "Zinc is running. Close it and run ${ACTION_WORD} again."

    ${LABEL_PREFIX}_close_silent:
    DetailPrint "Closing running Zinc..."
    nsExec::ExecToLog `"$ZN_PS" -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command "$$d = ([IO.Path]::GetFullPath($$env:ZN_INSTDIR).TrimEnd([char]92) + [char]92).ToLowerInvariant(); $$n = @('zinc-gpui.exe','zotero-next-gpui.exe','zhw.exe'); $$q = { @(Get-CimInstance Win32_Process | Where-Object { $$n -contains $$_.Name.ToLowerInvariant() -and $$_.ExecutablePath -and $$_.ExecutablePath.ToLowerInvariant().StartsWith($$d) }) }; foreach ($$x in (& $$q)) { & taskkill.exe /PID $$x.ProcessId | Out-Null }; $$w = 0; while ((& $$q).Count -gt 0 -and $$w -lt 15000) { Start-Sleep -Milliseconds 500; $$w += 500 }; if ((& $$q).Count -gt 0) { exit 1 }"`
    Pop $0
    ${If} $0 != 0
      Abort "Zinc is running and did not close. Close it and run ${ACTION_WORD} again."
    ${EndIf}
    Goto ${LABEL_PREFIX}_app_closed

    ${LABEL_PREFIX}_close_now:
    DetailPrint "Closing running Zinc..."
    nsExec::ExecToLog `"$ZN_PS" -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command "$$d = ([IO.Path]::GetFullPath($$env:ZN_INSTDIR).TrimEnd([char]92) + [char]92).ToLowerInvariant(); $$n = @('zinc-gpui.exe','zotero-next-gpui.exe','zhw.exe'); $$q = { @(Get-CimInstance Win32_Process | Where-Object { $$n -contains $$_.Name.ToLowerInvariant() -and $$_.ExecutablePath -and $$_.ExecutablePath.ToLowerInvariant().StartsWith($$d) }) }; foreach ($$x in (& $$q)) { & taskkill.exe /PID $$x.ProcessId | Out-Null }; $$w = 0; while ((& $$q).Count -gt 0 -and $$w -lt 15000) { Start-Sleep -Milliseconds 500; $$w += 500 }"`
    Pop $0
    Goto ${LABEL_PREFIX}_check_app
  ${EndIf}
  ${LABEL_PREFIX}_app_closed:
!macroend

!macro NSIS_HOOK_PREINSTALL
  !insertmacro ZN_RESOLVE_POWERSHELL
  !insertmacro ZN_ENSURE_APP_CLOSED "zn_preinst" "Setup"

  ; A browser with the Zinc extension open restarts zotero-next-host.exe within a second of
  ; termination, so overwriting it in place can fail with Access Denied. Stop any running host
  ; under $INSTDIR\connector, clean up earlier .old-* copies, and move a locked host aside so
  ; the new binary installs cleanly under the real name.
  DetailPrint "Stopping any running browser connector host..."
  System::Call 'Kernel32::SetEnvironmentVariable(t "ZN_INSTDIR", t "$INSTDIR")'
  nsExec::ExecToLog `"$ZN_PS" -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command "$$c = Join-Path $$env:ZN_INSTDIR 'connector'; if (Test-Path -LiteralPath $$c) { $$p = ([IO.Path]::GetFullPath($$c).TrimEnd([char]92) + [char]92).ToLowerInvariant(); $$procs = @(Get-CimInstance Win32_Process | Where-Object { $$_.Name -ieq 'zotero-next-host.exe' -and $$_.ExecutablePath -and $$_.ExecutablePath.ToLowerInvariant().StartsWith($$p) }); foreach ($$x in $$procs) { Write-Host ('Ending connector host PID ' + $$x.ProcessId); & taskkill.exe /F /PID $$x.ProcessId | Out-Null }; if ($$procs.Count -gt 0) { Start-Sleep -Milliseconds 500 }; Get-ChildItem -LiteralPath $$c -Filter 'zotero-next-host.exe.old-*' -File -ErrorAction SilentlyContinue | ForEach-Object { Remove-Item -LiteralPath $$_.FullName -Force -ErrorAction SilentlyContinue }; $$h = Join-Path $$c 'zotero-next-host.exe'; if (Test-Path -LiteralPath $$h) { try { Remove-Item -LiteralPath $$h -Force -ErrorAction Stop } catch { $$aside = 'zotero-next-host.exe.old-' + (Get-Date -Format 'yyyyMMddHHmmss'); Rename-Item -LiteralPath $$h -NewName $$aside -Force -ErrorAction SilentlyContinue; Write-Host ('Connector host in use: moved aside to ' + $$aside) } } }"`
  Pop $0

  ; Drop legacy Bun AOT binaries and folders when upgrading in place.
  Delete "$INSTDIR\zotero-next-gpui.exe"
  Delete "$INSTDIR\zhw.exe"
  Delete "$INSTDIR\zn_pdf.dll"
  RMDir /r "$INSTDIR\reader-host"
  RMDir /r "$INSTDIR\note-host"
  RMDir /r "$INSTDIR\pdfium-licenses"
!macroend

!macro NSIS_HOOK_POSTINSTALL
  !insertmacro ZN_RESOLVE_POWERSHELL

  ; Register the browser connector and Microsoft Word COM add-in (per-user HKCU).
  ; When Microsoft Word is running, the helper skips Word add-in registration with a log line.
  IfFileExists "$INSTDIR\installer\zinc-installer-helper.ps1" 0 zn_postinst_no_helper
    DetailPrint "Registering Zinc browser connector and Word add-in..."
    nsExec::ExecToLog `"$ZN_PS" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$INSTDIR\installer\zinc-installer-helper.ps1" -Action PostInstall -InstallDir "$INSTDIR"`
    Pop $0
  zn_postinst_no_helper:

  ; Create Start-menu shortcut to the browser extension setup guide when bundled.
  IfFileExists "$INSTDIR\connector\connector-howto.html" 0 zn_postinst_no_howto
    CreateShortCut "$SMPROGRAMS\Zinc Connector - how to install.lnk" "$INSTDIR\connector\connector-howto.html" "" "$INSTDIR\vendor\icon.ico" 0
  zn_postinst_no_howto:
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  !insertmacro ZN_RESOLVE_POWERSHELL
  !insertmacro ZN_ENSURE_APP_CLOSED "zn_preuninst" "Uninstall"

  ; Ask whether to also remove settings and logs (default No = keep everything; silent /REMOVEDATA).
  ; User libraries (*.sqlite*, *.db) and storage\ attachments are NEVER removed.
  StrCpy $ZN_RM_FLAG ""
  IfSilent zn_un_silent_check
    MessageBox MB_YESNO|MB_DEFBUTTON2|MB_ICONQUESTION "Also remove your Zinc settings and logs?$\r$\n$\r$\nYour library and PDF attachments are never removed. Choose No to keep everything." IDYES zn_un_set_rm
    Goto zn_un_run_helper
  zn_un_silent_check:
    System::Call 'Kernel32::SetEnvironmentVariable(t "ZN_CMDLINE", t "$CMDLINE")'
    nsExec::ExecToStack `"$ZN_PS" -NoProfile -NonInteractive -Command "if ($$env:ZN_CMDLINE -match '(?i)(^|\s)/REMOVEDATA(\s|$$)') { exit 0 } else { exit 1 }"`
    Pop $0
    Pop $1
    ${If} $0 == 0
      Goto zn_un_set_rm
    ${EndIf}
    Goto zn_un_run_helper
  zn_un_set_rm:
    StrCpy $ZN_RM_FLAG "-RemoveSettings"

  zn_un_run_helper:
  IfFileExists "$INSTDIR\installer\zinc-installer-helper.ps1" 0 zn_preuninst_done
    DetailPrint "Unregistering Zinc browser connector and Word add-in..."
    nsExec::ExecToLog `"$ZN_PS" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$INSTDIR\installer\zinc-installer-helper.ps1" -Action PreUninstall -InstallDir "$INSTDIR" $ZN_RM_FLAG`
    Pop $0
  zn_preuninst_done:
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  ; Remove extra shortcut and leftover runtime files generated inside $INSTDIR\connector.
  Delete "$SMPROGRAMS\Zinc Connector - how to install.lnk"
  Delete "$INSTDIR\connector\com.zotero_next.connector_host.json"
  Delete "$INSTDIR\connector\zotero-next-host.exe.old-*"
  RMDir /r "$INSTDIR\connector\extension\_metadata"
  RMDir "$INSTDIR\connector\extension"
  RMDir "$INSTDIR\connector"
  RMDir "$INSTDIR\installer"
  RMDir "$INSTDIR"
!macroend
