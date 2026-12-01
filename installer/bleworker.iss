; BLEWorker installer (Inno Setup 6)
; Do not compile this file directly: run installer\build.ps1, which builds the
; release executable, checks the third-party notices and passes the version.

#ifndef AppVersion
  #error AppVersion is not defined. Pass it on the command line: ISCC /DAppVersion=x.y.z installer\bleworker.iss
#endif
#define AppName "BLEWorker"
#define AppExe "bleworker.exe"

[Setup]
; AppId identifies the installed app for upgrades and uninstall.
; Never change this value.
AppId={{A7E9E26D-1B21-47C7-8A1F-18145A49A356}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
VersionInfoVersion={#AppVersion}
AppPublisher=DHPLab Consulting
AppPublisherURL=https://dhplab.com
AppCopyright=Copyright (C) 2026 DHPLab Consulting
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
; Per-user install by default (no administrator rights needed); the dialog lets
; the user choose an install for all users instead.
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.19041
OutputDir=..\dist
OutputBaseFilename=BLEWorker-{#AppVersion}-windows-x64-setup
SetupIconFile=..\crates\app-egui\assets\app-icon\icon.ico
UninstallDisplayIcon={app}\{#AppExe}
UninstallDisplayName={#AppName}
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
; Close a running BLEWorker during an upgrade.
CloseApplications=yes
RestartApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "korean"; MessagesFile: "compiler:Languages\Korean.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "..\target\release\{#AppExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE-MIT"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE-APACHE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\THIRD-PARTY-NOTICES.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExe}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Tasks: desktopicon

; No file associations, no auto-start, no [UninstallDelete]: the per-user data
; folder (%APPDATA%\com.dhplab.bleworker) is left in place on uninstall.

[Run]
; The icon path (bleworker.exe,0) stays the same across versions, so Explorer can keep
; showing a cached old icon: refresh the icon cache (Windows 10 and later).
Filename: "{sys}\ie4uinit.exe"; Parameters: "-show"; Flags: runhidden waituntilterminated skipifdoesntexist
Filename: "{app}\{#AppExe}"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: nowait postinstall skipifsilent
