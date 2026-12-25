Unicode True
!include "MUI2.nsh"

!ifndef APP_VERSION
  !define APP_VERSION "0.3.0"
!endif

!define APP_NAME "ClipFlow"
!define APP_EXE "clipflow.exe"
!define APP_PUBLISHER "ackd7"
!define APP_URL "https://github.com/ackd7/clipflow"
!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\ClipFlow"
!define LEGACY_UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\WinVRs"
!define RUN_KEY "Software\Microsoft\Windows\CurrentVersion\Run"

Name "${APP_NAME} ${APP_VERSION}"
OutFile "..\dist\clipflow-v${APP_VERSION}-x86_64-setup.exe"
InstallDir "$LOCALAPPDATA\Programs\ClipFlow"
InstallDirRegKey HKCU "${UNINST_KEY}" "InstallLocation"
RequestExecutionLevel user
SetCompressor /SOLID lzma

!define MUI_ICON "..\assets\clipflow.ico"
!define MUI_UNICON "..\assets\clipflow.ico"
!define MUI_ABORTWARNING
!define MUI_FINISHPAGE_RUN "$INSTDIR\${APP_EXE}"
!define MUI_FINISHPAGE_RUN_TEXT "立即启动 ${APP_NAME}（驻留右下角托盘，按 Win+V 呼出）"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "SimpChinese"
!insertmacro MUI_LANGUAGE "English"

Section "ClipFlow 主程序（必需）" SecCore
  SectionIn RO

  ; Stop existing running instances (including legacy winv-rs.exe) before upgrading
  nsExec::ExecToLog 'taskkill /IM ${APP_EXE} /F'
  nsExec::ExecToLog 'taskkill /IM winv-rs.exe /F'
  Sleep 300

  ; Clean up legacy WinVRs startup entry if upgrading
  DeleteRegValue HKCU "${RUN_KEY}" "WinVRs"
  DeleteRegKey HKCU "${LEGACY_UNINST_KEY}"

  SetOutPath "$INSTDIR"
  File "..\target\release\${APP_EXE}"
  File "..\LICENSE"
  File "..\README.md"

  WriteUninstaller "$INSTDIR\Uninstall.exe"

  ; Register in Windows Settings -> Installed Apps
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayName" "${APP_NAME} (Windows 11 剪贴板增强)"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayVersion" "${APP_VERSION}"
  WriteRegStr HKCU "${UNINST_KEY}" "Publisher" "${APP_PUBLISHER}"
  WriteRegStr HKCU "${UNINST_KEY}" "URLInfoAbout" "${APP_URL}"
  WriteRegStr HKCU "${UNINST_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayIcon" "$INSTDIR\${APP_EXE}"
  WriteRegStr HKCU "${UNINST_KEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoRepair" 1
  WriteRegDWORD HKCU "${UNINST_KEY}" "EstimatedSize" 1900
SectionEnd

Section "创建开始菜单快捷方式" SecStartMenu
  CreateDirectory "$SMPROGRAMS\${APP_NAME}"
  CreateShortcut "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk" "$INSTDIR\${APP_EXE}" "" "$INSTDIR\${APP_EXE}" 0
  CreateShortcut "$SMPROGRAMS\${APP_NAME}\卸载 ${APP_NAME}.lnk" "$INSTDIR\Uninstall.exe"
SectionEnd

Section "创建桌面快捷方式" SecDesktop
  CreateShortcut "$DESKTOP\${APP_NAME}.lnk" "$INSTDIR\${APP_EXE}" "" "$INSTDIR\${APP_EXE}" 0
SectionEnd

Section "开机自动启动" SecAutostart
  WriteRegStr HKCU "${RUN_KEY}" "ClipFlow" '"$INSTDIR\${APP_EXE}"'
SectionEnd

Section "彻底替代系统原版 Win+V（推荐）" SecReplaceWinV
  nsExec::ExecToLog '"$INSTDIR\${APP_EXE}" --enable-replace-winv'
SectionEnd

!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${SecCore} "安装 ClipFlow 原生 Windows 11 剪贴板程序与卸载器。"
  !insertmacro MUI_DESCRIPTION_TEXT ${SecStartMenu} "在开始菜单中创建 ClipFlow 与卸载快捷方式。"
  !insertmacro MUI_DESCRIPTION_TEXT ${SecDesktop} "在桌面创建 ClipFlow 快捷方式。"
  !insertmacro MUI_DESCRIPTION_TEXT ${SecAutostart} "登录 Windows 时自动在后台启动并接管 Win+V。"
  !insertmacro MUI_DESCRIPTION_TEXT ${SecReplaceWinV} "禁用 Windows 自带 Win+V 剪贴板热键，让 ClipFlow 在管理员窗口下也能 100% 稳定接管。"
!insertmacro MUI_FUNCTION_DESCRIPTION_END

Section "Uninstall"
  nsExec::ExecToLog 'taskkill /IM ${APP_EXE} /F'
  Sleep 300

  ; Restore system Win+V cleanly before deleting the executable
  nsExec::ExecToLog '"$INSTDIR\${APP_EXE}" --disable-replace-winv'

  Delete "$INSTDIR\${APP_EXE}"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\README.md"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"

  Delete "$DESKTOP\${APP_NAME}.lnk"
  Delete "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk"
  Delete "$SMPROGRAMS\${APP_NAME}\卸载 ${APP_NAME}.lnk"
  RMDir "$SMPROGRAMS\${APP_NAME}"

  DeleteRegValue HKCU "${RUN_KEY}" "ClipFlow"
  DeleteRegKey HKCU "${UNINST_KEY}"
SectionEnd
