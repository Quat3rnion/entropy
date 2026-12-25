; Per-user installer for the Entropy Windows desktop package, compiled by
; scripts/release-windows.sh, which passes:
;   /DSTAGE_DIR=<staged package layout>
;   /DINSTALLER=<output installer path>
;   /DAPP_VERSION=<numeric x.y.z for VIProductVersion>
;   /DVERSION_STR=<full release version for display>
;
; The staged layout is the contract crates/desktop/src/win.rs checks:
; entropy-server.exe beside entropy-desktop.exe and the web UI at
; <resource dir>/controller/web/index.html. On Windows the Tauri resource
; directory is the install directory, so controller\web sits beside the
; executables.
;
; The install is per-user and never needs elevation: it lives under
; %LOCALAPPDATA%\Programs and registers under HKCU. Uninstall removes the
; installed files and shortcuts only; user state under %APPDATA% (the saved
; controller choice and the controller data directory) stays.

Unicode true
SetCompressor /SOLID lzma

Name "Entropy"
OutFile "${INSTALLER}"
InstallDir "$LOCALAPPDATA\Programs\Entropy"
RequestExecutionLevel user

!include LogicLib.nsh

!define WEBVIEW2_KEY "SOFTWARE\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"

VIProductVersion "${APP_VERSION}.0"
VIAddVersionKey "ProductName" "Entropy"
VIAddVersionKey "FileDescription" "Entropy desktop"
VIAddVersionKey "ProductVersion" "${VERSION_STR}"
VIAddVersionKey "FileVersion" "${VERSION_STR}"

Icon "${STAGE_DIR}\icon.ico"

Var WebView2Found

; Sets $WebView2Found to the runtime product version, or leaves it empty.
; The Evergreen runtime registers under both registry views; any non-empty
; pv counts, and an existing runtime is never replaced.
Function CheckWebView2
  StrCpy $WebView2Found ""
  SetRegView 64
  ReadRegStr $R0 HKLM "${WEBVIEW2_KEY}" "pv"
  ${If} $R0 != ""
    StrCpy $WebView2Found $R0
  ${EndIf}
  ${If} $WebView2Found == ""
    ReadRegStr $R0 HKCU "${WEBVIEW2_KEY}" "pv"
    ${If} $R0 != ""
      StrCpy $WebView2Found $R0
    ${EndIf}
  ${EndIf}
  SetRegView 32
  ReadRegStr $R0 HKLM "${WEBVIEW2_KEY}" "pv"
  ${If} $R0 != ""
    StrCpy $WebView2Found $R0
  ${EndIf}
  ${If} $WebView2Found == ""
    ReadRegStr $R0 HKCU "${WEBVIEW2_KEY}" "pv"
    ${If} $R0 != ""
      StrCpy $WebView2Found $R0
    ${EndIf}
  ${EndIf}
  SetRegView lastused
FunctionEnd

Function EnsureWebView2
  Call CheckWebView2
  ${If} $WebView2Found != ""
  ${AndIf} $WebView2Found != "0.0.0.0"
    Return
  ${EndIf}
  MessageBox MB_OK|MB_ICONSTOP "Install the Microsoft Edge WebView2 Evergreen Runtime from Microsoft, then run this installer again." /SD IDOK
  SetErrorLevel 2
  Quit
FunctionEnd

Section Install
  Call EnsureWebView2
  SetOutPath "$INSTDIR"
  File "${STAGE_DIR}\entropy-desktop.exe"
  File "${STAGE_DIR}\entropy-server.exe"
  File "${STAGE_DIR}\LICENSE"
  File "${STAGE_DIR}\NOTICE"
  File "${STAGE_DIR}\THIRD_PARTY_NOTICES.md"
  SetOutPath "$INSTDIR\controller\web"
  File /r "${STAGE_DIR}\controller\web\*"
  CreateDirectory "$SMPROGRAMS\Entropy"
  CreateShortcut "$SMPROGRAMS\Entropy\Entropy.lnk" "$INSTDIR\entropy-desktop.exe"
  WriteUninstaller "$INSTDIR\Uninstall Entropy.exe"
  CreateShortcut "$SMPROGRAMS\Entropy\Uninstall Entropy.lnk" "$INSTDIR\Uninstall Entropy.exe"
SectionEnd

Section Uninstall
  ; The app must be closed: a running executable keeps its file alive, and
  ; Delete fails silently on a locked file. Refuse the uninstall while a
  ; window is open instead of reporting success with files left behind.
  FindWindow $R0 "" "Entropy"
  ${If} $R0 != 0
    MessageBox MB_OK|MB_ICONEXCLAMATION "Close Entropy, then run the uninstall again." /SD IDOK
    SetErrorLevel 2
    Quit
  ${EndIf}
  Delete "$INSTDIR\entropy-desktop.exe"
  IfFileExists "$INSTDIR\entropy-desktop.exe" uninstall_failed
  Delete "$INSTDIR\entropy-server.exe"
  IfFileExists "$INSTDIR\entropy-server.exe" uninstall_failed
  ClearErrors
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\NOTICE"
  Delete "$INSTDIR\THIRD_PARTY_NOTICES.md"
  RMDir /r "$INSTDIR\controller"
  IfErrors uninstall_failed
  Delete "$INSTDIR\Uninstall Entropy.exe"
  Delete "$SMPROGRAMS\Entropy\Entropy.lnk"
  Delete "$SMPROGRAMS\Entropy\Uninstall Entropy.lnk"
  RMDir "$SMPROGRAMS\Entropy"
  RMDir "$INSTDIR"
  Goto uninstall_done
uninstall_failed:
  MessageBox MB_OK|MB_ICONEXCLAMATION "Entropy files are still in use. Close Entropy and run the uninstall again." /SD IDOK
  SetErrorLevel 2
  Quit
uninstall_done:
SectionEnd
