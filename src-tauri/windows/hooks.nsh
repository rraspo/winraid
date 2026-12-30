; Installer hooks for the Tauri NSIS bundle.
;
; Earlier WinRaid releases were Electron builds installed per user under
; %LOCALAPPDATA%\Programs\WinRaid with their own uninstaller entry. The Tauri
; build installs to a different folder, so without this hook both copies would
; stay installed and could both start, watch and transfer at once. Before
; installing, run the old uninstaller silently and in place (_?= keeps it from
; copying itself to a temp folder, so ExecWait really waits), then remove what
; is left. User data in %APPDATA%\WinRaid is kept: the old uninstaller deletes
; it only when asked to, and this hook never asks.

!macro NSIS_HOOK_PREINSTALL
  IfFileExists "$LOCALAPPDATA\Programs\WinRaid\Uninstall WinRaid.exe" 0 winraid_no_electron
    DetailPrint "Removing the previous WinRaid (Electron) installation"
    ExecWait '"$LOCALAPPDATA\Programs\WinRaid\Uninstall WinRaid.exe" /S --updated _?=$LOCALAPPDATA\Programs\WinRaid'
    RMDir /r "$LOCALAPPDATA\Programs\WinRaid"
  winraid_no_electron:
!macroend
