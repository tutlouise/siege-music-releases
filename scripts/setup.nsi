; Package the player and its video helper together for the current Windows user.
Unicode true
RequestExecutionLevel user
ManifestSupportedOS Win10
ManifestDPIAware true
XPStyle on
SetCompressor /SOLID lzma
SetCompressorDictSize 16
CRCCheck force

!include "LogicLib.nsh"
!include "x64.nsh"
!include "WinVer.nsh"
!include "nsDialogs.nsh"

!define APP "Siege Music"
!define KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\SiegeMusic"
!define SITE "https://tutlouise.github.io/siege-music-releases/"
!define PLAYER "siege-music.exe"
!define VIDEO "siege-music-video.exe"
!define LINK "$SMPROGRAMS\Siege Music\Siege Music.lnk"
!define DESKTOPLINK "$DESKTOP\Siege Music.lnk"
Name "${APP}"
Caption "${APP} Setup"
UninstallCaption "Uninstall ${APP}"
BrandingText "${APP}  ${VERSION}"
OutFile "..\target\dist\SiegeMusicSetup.exe"
Icon "..\assets\logo.ico"
UninstallIcon "..\assets\logo.ico"
InstallDir "$LOCALAPPDATA\Programs\Siege Music"
InstallDirRegKey HKCU "${KEY}" "InstallLocation"
VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "${APP}"
VIAddVersionKey "FileDescription" "${APP} Setup"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "FileVersion" "${VERSION}.0"
VIAddVersionKey "CompanyName" "tutlouise"
VIAddVersionKey "LegalCopyright" "Copyright 2026 Siege Music contributors"
SetFont "Segoe UI" 9
AutoCloseWindow true
ShowInstDetails nevershow
ShowUninstDetails nevershow

Var Launch
Var Shortcut
Var CheckLaunch
Var CheckShortcut
Var CaptionFont
Var Logo
Var Staging
Var HasOldPlayer
Var HasOldVideo
Var OwnedDesktop

Page custom Options SaveOptions
Page instfiles
UninstPage uninstConfirm
UninstPage instfiles
UninstallText "Remove Siege Music and its shortcuts? Your downloads, playlists and settings will stay on this PC."
InstallButtonText "&Install"

!macro SetupLock
    System::Call 'kernel32::CreateMutexW(p 0, i 0, w "Local\SiegeMusicSetup") p .r0 ?e'
    Pop $1
    ${If} $1 == 183
        MessageBox MB_OK|MB_ICONINFORMATION "Siege Music Setup is already open." /SD IDOK
        SetErrorLevel 2
        Abort
    ${EndIf}
    SetRegView 64
    SetShellVarContext current
!macroend

Function .onInit
    ${IfNot} ${RunningX64}
    ${OrIfNot} ${AtLeastWin10}
        MessageBox MB_OK|MB_ICONEXCLAMATION "Siege Music requires 64-bit Windows 10 or 11." /SD IDOK
        SetErrorLevel 2
        Abort
    ${EndIf}
    !insertmacro SetupLock
    ; Silent installs never launch the player or add a desktop icon.
    StrCpy $Launch 0
    ClearErrors
    ReadRegDWORD $OwnedDesktop HKCU "${KEY}" "DesktopShortcut"
    ${If} ${Errors}
        StrCpy $OwnedDesktop 0
    ${EndIf}
    StrCpy $Shortcut $OwnedDesktop
FunctionEnd

Function un.onInit
    !insertmacro SetupLock
    ReadRegStr $0 HKCU "${KEY}" "InstallLocation"
    ${If} $0 != $INSTDIR
        MessageBox MB_OK|MB_ICONEXCLAMATION "Open Installed apps in Windows Settings to remove Siege Music." /SD IDOK
        SetErrorLevel 2
        Abort
    ${EndIf}
FunctionEnd

Function Options
    nsDialogs::Create 1018
    Pop $0
    ${If} $0 == error
        Abort
    ${EndIf}
    ${NSD_CreateIcon} 8u 10u 28u 28u ""
    Pop $1
    ${NSD_SetIconFromInstaller} $1 $Logo
    ${NSD_CreateLabel} 42u 6u -45u 23u "Install Siege Music"
    Pop $1
    CreateFont $CaptionFont "Segoe UI" 15 650
    SendMessage $1 ${WM_SETFONT} $CaptionFont 1
    ${NSD_CreateLabel} 43u 31u -46u 15u "Windows 10 and 11   ·   64-bit   ·   Version ${VERSION}"
    Pop $1
    ${NSD_CreateCheckbox} 44u 58u -48u 15u "Open Siege Music after installation"
    Pop $CheckLaunch
    ${NSD_Check} $CheckLaunch
    ${NSD_CreateCheckbox} 44u 78u -48u 15u "Create a desktop shortcut"
    Pop $CheckShortcut
    ReadRegStr $2 HKCU "${KEY}" "InstallLocation"
    ${If} $2 == ""
    ${OrIf} $OwnedDesktop == 1
        ${NSD_Check} $CheckShortcut
    ${EndIf}
    ${NSD_CreateLink} 44u 106u -48u 15u "Source code and license"
    Pop $1
    ${NSD_OnClick} $1 ViewSource
    nsDialogs::Show
    ${NSD_FreeIcon} $Logo
    System::Call 'gdi32::DeleteObject(p $CaptionFont)'
FunctionEnd

Function ViewSource
    Pop $0
    ExecShell "open" "https://github.com/tutlouise/siege-music-releases/tree/v${VERSION}"
FunctionEnd

Function SaveOptions
    ${NSD_GetState} $CheckLaunch $Launch
    ${NSD_GetState} $CheckShortcut $Shortcut
FunctionEnd

; Opening an existing image for writing fails while Windows is running it.
; Never terminate someone else's player or change either file in this case.
!macro CheckClosed FILE
    ${Do}
        ${IfNot} ${FileExists} "$INSTDIR\${FILE}"
            ${ExitDo}
        ${EndIf}
        System::Call 'kernel32::CreateFileW(w "$INSTDIR\${FILE}", i 0x40000000, i 0, p 0, i 3, i 0, p 0) p .r0'
        ${If} $0 != -1
            System::Call 'kernel32::CloseHandle(p r0)'
            ${ExitDo}
        ${EndIf}
        MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "Close Siege Music and its video window, then choose Retry." /SD IDCANCEL IDRETRY +3
        SetErrorLevel 3
        Abort
    ${Loop}
!macroend

Section "Siege Music"
    !insertmacro CheckClosed "${PLAYER}"
    !insertmacro CheckClosed "${VIDEO}"
    ; Extract on the destination volume first. Only swap complete, matched players.
    SetOutPath "$INSTDIR"
    GetTempFileName $Staging "$INSTDIR"
    Delete "$Staging"
    CreateDirectory "$Staging"
    SetOutPath "$Staging"
    File "..\target\x86_64-pc-windows-msvc\release\${PLAYER}"
    File "..\target\x86_64-pc-windows-msvc\release\${VIDEO}"
    SetOutPath "$INSTDIR"
    ClearErrors
    ${If} ${FileExists} "$INSTDIR\${PLAYER}"
        Rename "$INSTDIR\${PLAYER}" "$Staging\old-player"
        IfErrors failed
        StrCpy $HasOldPlayer 1
    ${EndIf}
    ${If} ${FileExists} "$INSTDIR\${VIDEO}"
        Rename "$INSTDIR\${VIDEO}" "$Staging\old-video"
        IfErrors failed
        StrCpy $HasOldVideo 1
    ${EndIf}
    Rename "$Staging\${VIDEO}" "$INSTDIR\${VIDEO}"
    IfErrors failed
    Rename "$Staging\${PLAYER}" "$INSTDIR\${PLAYER}"
    IfErrors remove_new_video
    Delete "$Staging\old-video"
    Delete "$Staging\old-player"
    RMDir "$Staging"

    File "/oname=License.txt" "..\LICENSE"
    File "..\target\release-meta\ThirdPartyNotices.txt"
    WriteUninstaller "$INSTDIR\Uninstall.exe"
    CreateDirectory "$SMPROGRAMS\Siege Music"
    CreateShortCut "${LINK}" "$INSTDIR\${PLAYER}"
    ${If} $Shortcut == 1
        ${IfNot} ${FileExists} "${DESKTOPLINK}"
            ClearErrors
            CreateShortCut "${DESKTOPLINK}" "$INSTDIR\${PLAYER}"
            ${IfNot} ${Errors}
                StrCpy $OwnedDesktop 1
            ${EndIf}
        ${EndIf}
    ${ElseIf} $OwnedDesktop == 1
        Delete "${DESKTOPLINK}"
        StrCpy $OwnedDesktop 0
    ${EndIf}
    WriteRegStr HKCU "${KEY}" "DisplayName" "${APP}"
    WriteRegStr HKCU "${KEY}" "DisplayVersion" "${VERSION}"
    WriteRegStr HKCU "${KEY}" "Publisher" "tutlouise"
    WriteRegStr HKCU "${KEY}" "DisplayIcon" '"$INSTDIR\${PLAYER}",0'
    WriteRegStr HKCU "${KEY}" "InstallLocation" "$INSTDIR"
    WriteRegStr HKCU "${KEY}" "URLInfoAbout" "${SITE}"
    WriteRegStr HKCU "${KEY}" "URLUpdateInfo" "${SITE}"
    WriteRegStr HKCU "${KEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
    WriteRegStr HKCU "${KEY}" "QuietUninstallString" '"$INSTDIR\Uninstall.exe" /S'
    WriteRegDWORD HKCU "${KEY}" "NoModify" 1
    WriteRegDWORD HKCU "${KEY}" "NoRepair" 1
    WriteRegDWORD HKCU "${KEY}" "EstimatedSize" ${SIZE_KB}
    WriteRegDWORD HKCU "${KEY}" "DesktopShortcut" $OwnedDesktop
    ${If} $Launch == 1
        Exec '"$INSTDIR\${PLAYER}"'
    ${EndIf}
    Goto done

    remove_new_video:
        Delete "$INSTDIR\${VIDEO}"
    failed:
        ${If} $HasOldPlayer == 1
            Rename "$Staging\old-player" "$INSTDIR\${PLAYER}"
        ${EndIf}
        ${If} $HasOldVideo == 1
            Rename "$Staging\old-video" "$INSTDIR\${VIDEO}"
        ${EndIf}
        Delete "$Staging\${PLAYER}"
        Delete "$Staging\${VIDEO}"
        RMDir "$Staging"
        MessageBox MB_OK|MB_ICONEXCLAMATION "Couldn't install Siege Music. Close both players and check the folder permissions." /SD IDOK
        SetErrorLevel 4
        Abort
    done:
SectionEnd

Section "Uninstall"
    !insertmacro CheckClosed "${PLAYER}"
    !insertmacro CheckClosed "${VIDEO}"
    ReadRegDWORD $OwnedDesktop HKCU "${KEY}" "DesktopShortcut"
    ${If} $OwnedDesktop == 1
        Delete "${DESKTOPLINK}"
    ${EndIf}
    Delete "${LINK}"
    RMDir "$SMPROGRAMS\Siege Music"
    Delete "$INSTDIR\${PLAYER}"
    Delete "$INSTDIR\${VIDEO}"
    Delete "$INSTDIR\License.txt"
    Delete "$INSTDIR\ThirdPartyNotices.txt"
    Delete "$INSTDIR\Uninstall.exe"
    DeleteRegKey HKCU "${KEY}"
    RMDir "$INSTDIR"
SectionEnd
