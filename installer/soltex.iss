; Soltex installer (Inno Setup 6).
;
; Soltex runs without administrator rights, so this installs for the current account and never asks for them.
; installer\build.ps1 builds the program folder and then this:
;
;   ISCC.exe /DAppDir=<program folder> /DAppVersion=<x.y.z> /DOutputDir=<folder> installer\soltex.iss

#ifndef AppDir
  #error AppDir is missing. Run installer\build.ps1.
#endif
#ifndef AppVersion
  #error AppVersion is missing. Run installer\build.ps1.
#endif
#ifndef OutputDir
  #define OutputDir "..\dist"
#endif

#define AppName "Soltex"
#define AppPublisher "Soltex"
#define AppUrl "https://github.com/cel3bi/soltex"
#define AppExeName "Soltex.exe"

[Setup]
AppId={{8E1F0C6A-5B3D-4A77-9F2E-1C4D6B8A0E52}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher={#AppPublisher}
AppPublisherURL={#AppUrl}
AppSupportURL={#AppUrl}/issues
AppUpdatesURL={#AppUrl}/releases
VersionInfoVersion={#AppVersion}
VersionInfoProductName={#AppName}
VersionInfoCompany={#AppPublisher}
VersionInfoCopyright=Copyright (C) 2026 Soltex contributors. GPL-3.0-or-later.

; Per-user install: {autopf} resolves to {localappdata}\Programs, no UAC prompt.
PrivilegesRequired=lowest
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
; The folder is asked for on a first install only; upgrades reuse it.
DisableDirPage=auto
DisableReadyPage=yes
DisableWelcomePage=no
AllowNoIcons=yes

; The app targets Windows 10 version 2004 (build 19041) or newer.
MinVersion=10.0.19041
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible

SetupIconFile=..\crates\app\assets\Soltex.ico
UninstallDisplayIcon={app}\{#AppExeName}
UninstallDisplayName={#AppName}
WizardStyle=modern
WizardImageFile=wizard-100.bmp,wizard-200.bmp
WizardSmallImageFile=small-100.bmp,small-200.bmp
WizardImageAlphaFormat=premultiplied

OutputDir={#OutputDir}
OutputBaseFilename=Soltex-{#AppVersion}-win-x64-setup
Compression=lzma2/max
SolidCompression=yes
; Soltex itself is asked to quit first (see [Code]); this covers anything else using the files.
CloseApplications=yes
CloseApplicationsFilter=*.exe
RestartApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Messages]
WelcomeLabel2=This installs [name/ver] for your account. No administrator rights are needed.%n%nNothing in Windows changes until you turn it on in the app, and every change can be undone from History.
FinishedLabel=Soltex is installed. Find it in the Start menu, or in the notification area while it runs.

[Tasks]
; First install only. After that the app's own "Start when I sign in to Windows" switch decides, so an
; upgrade never turns sign-in start back on.
Name: "startup"; Description: "Start Soltex when I sign in (keeps your taskbar, desktop and key settings working after a restart)"; Check: not IsUpgrade
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; Flags: unchecked

[InstallDelete]
; Versions before 2.0 brought the .NET runtime along: about 400 files that nothing uses any more.
Type: files; Name: "{app}\*.dll"; Check: HasDotNetVersion
Type: files; Name: "{app}\createdump.exe"; Check: HasDotNetVersion
Type: files; Name: "{app}\Soltex*.json"; Check: HasDotNetVersion
Type: files; Name: "{app}\BUILD.json"; Check: HasDotNetVersion
Type: files; Name: "{app}\SHA256.json"; Check: HasDotNetVersion
Type: files; Name: "{app}\LICENSE.txt"; Check: HasDotNetVersion
Type: filesandordirs; Name: "{app}\Soltex.Audio.Host"; Check: HasDotNetVersion
Type: filesandordirs; Name: "{app}\TaskbarHelper"; Check: HasDotNetVersion
Type: filesandordirs; Name: "{app}\CoolingHelper"; Check: HasDotNetVersion
Type: filesandordirs; Name: "{app}\licenses"; Check: HasDotNetVersion
Type: filesandordirs; Name: "{app}\cs"; Check: HasDotNetVersion
Type: filesandordirs; Name: "{app}\de"; Check: HasDotNetVersion
Type: filesandordirs; Name: "{app}\es"; Check: HasDotNetVersion
Type: filesandordirs; Name: "{app}\fr"; Check: HasDotNetVersion
Type: filesandordirs; Name: "{app}\it"; Check: HasDotNetVersion
Type: filesandordirs; Name: "{app}\ja"; Check: HasDotNetVersion
Type: filesandordirs; Name: "{app}\ko"; Check: HasDotNetVersion
Type: filesandordirs; Name: "{app}\pl"; Check: HasDotNetVersion
Type: filesandordirs; Name: "{app}\pt-BR"; Check: HasDotNetVersion
Type: filesandordirs; Name: "{app}\ru"; Check: HasDotNetVersion
Type: filesandordirs; Name: "{app}\tr"; Check: HasDotNetVersion
Type: filesandordirs; Name: "{app}\zh-Hans"; Check: HasDotNetVersion
Type: filesandordirs; Name: "{app}\zh-Hant"; Check: HasDotNetVersion

[UninstallDelete]
; Made by "Desktop shortcut that locks" on the Vigil page (crates/vigil/src/shortcut.rs).
Type: files; Name: "{userdesktop}\Lock with Vigil.lnk"

[Files]
Source: "{#AppDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
; Directly in Start's app list (no folder), like most current apps.
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExeName}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExeName}"; Tasks: desktopicon

[Registry]
; Same value the app's own "Start when I sign in to Windows" switch writes, so the switch shows it as on.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "Soltex"; ValueData: """{app}\{#AppExeName}"" --tray"; Tasks: startup; Check: not IsUpgrade; Flags: uninsdeletevalue
; Removed on uninstall even when it was turned on later from inside the app.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: none; ValueName: "Soltex"; Flags: uninsdeletevalue dontcreatekey

[Run]
Filename: "{app}\{#AppExeName}"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: nowait postinstall skipifsilent

; Uninstall removes the program files, its shortcuts and the sign-in entry. Settings and the change
; history stay in %LOCALAPPDATA%\Soltex and HKCU\Software\Soltex, and the Full De-Windows (administrator)
; history in %ProgramData%\Soltex\System, so reinstalling keeps them and can still undo. A taskbar
; look stays in File Explorer, with the helper DLL from %LOCALAPPDATA%\Soltex\Taskbar loaded, until the
; user signs out or restarts; README.md says how to remove everything.

[Code]
const
  { Exit codes of Soltex.exe --quit (crates/app/src/instance.rs). It waits up to 20 seconds itself. }
  QuitExited = 0;
  QuitNotRunning = 1;
  QuitCancelled = 2;
  QuitTimedOut = 3;
  { Soltex before 1.1 returns from --quit at once, so also wait for its program file to be free. }
  FileFreeTimeoutMs = 20000;

  { CreateFileW arguments and result. }
  WinGenericWrite = $40000000;
  WinFileShareRead = $00000001;
  WinOpenExisting = 3;
  WinFileAttributeNormal = $00000080;
  WinInvalidHandle = -1;

  { The cooling helper's service (crates/cooling-helper), present only after the Cooling page installed it. }
  CoolingHelperServiceKey = 'SYSTEM\CurrentControlSet\Services\SoltexCoolingHelper';

  { The key Setup writes for this AppId. }
  UninstallKey = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\{8E1F0C6A-5B3D-4A77-9F2E-1C4D6B8A0E52}_is1';

  RunKey = 'Software\Microsoft\Windows\CurrentVersion\Run';

var
  Upgrading: Boolean;
  DotNetVersion: Boolean;

function WinCreateFile(lpFileName: String; dwDesiredAccess, dwShareMode, lpSecurityAttributes, dwCreationDisposition, dwFlagsAndAttributes, hTemplateFile: Cardinal): Integer;
  external 'CreateFileW@kernel32.dll stdcall';
procedure WinCloseHandle(hObject: Integer);
  external 'CloseHandle@kernel32.dll stdcall';

function InitializeSetup(): Boolean;
begin
  { Decided before anything is written. }
  Upgrading := RegValueExists(HKCU, UninstallKey, 'UninstallString');
  Result := True;
end;

{ True when this replaces a version that came with the .NET runtime. Asked once: deleting the files changes the answer. }
function HasDotNetVersion(): Boolean;
begin
  Result := DotNetVersion;
end;

function IsUpgrade(): Boolean;
begin
  Result := Upgrading;
end;

{ True while a running program has the file open, as Windows does with Soltex.exe while Soltex runs. }
function FileInUse(const FileName: String): Boolean;
var
  FileHandle: Integer;
begin
  Result := False;
  if not FileExists(FileName) then
    Exit;
  FileHandle := WinCreateFile(FileName, WinGenericWrite, WinFileShareRead, 0, WinOpenExisting, WinFileAttributeNormal, 0);
  if FileHandle = WinInvalidHandle then
    Result := True
  else
    WinCloseHandle(FileHandle);
end;

function WaitUntilFileFree(const FileName: String; TimeoutMs: Integer): Boolean;
var
  Waited: Integer;
begin
  Waited := 0;
  while FileInUse(FileName) and (Waited < TimeoutMs) do
  begin
    Sleep(250);
    Waited := Waited + 250;
  end;
  Result := not FileInUse(FileName);
end;

{ Asks a running Soltex to quit and waits until it has exited. Returns '' once it is not running,
  otherwise why not. Soltex.exe --quit never shows anything itself; the running copy may ask first
  while audio is playing. }
function QuitSoltex(const ExeName: String): String;
var
  ResultCode: Integer;
begin
  Result := '';
  if not FileExists(ExeName) then
    Exit;
  if not Exec(ExeName, '--quit', '', SW_HIDE, ewWaitUntilTerminated, ResultCode) then
    ResultCode := QuitNotRunning;
  Log(Format('Soltex.exe --quit returned %d.', [ResultCode]));
  if ResultCode = QuitCancelled then
    Result := 'Soltex is still running because quitting was cancelled in Soltex.'
  else if ResultCode = QuitTimedOut then
    Result := 'Soltex is still running: it did not quit within 20 seconds. It may be waiting for an answer in its own window.'
  else if not WaitUntilFileFree(ExeName, FileFreeTimeoutMs) then
    Result := 'Soltex is still running.';
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Reason: String;
begin
  Result := '';
  { Upgrading: Soltex must have quit before its files can be replaced. A silent setup stops with exit code 7. }
  Reason := QuitSoltex(ExpandConstant('{app}\{#AppExeName}'));
  if Reason <> '' then
    Result := Reason + #13#10#13#10 + 'Quit Soltex from its icon in the notification area, then run Setup again.'
  else
    DotNetVersion := FileExists(ExpandConstant('{app}\Soltex.deps.json'));
end;

{ Removes the cooling helper (a Windows service) with one permission prompt; it gives the motherboard fans back to the
  BIOS as it stops. If the prompt is declined, or the uninstall is silent, the helper notices that Soltex is gone and
  removes itself within ten minutes. }
procedure RemoveCoolingHelper();
var
  Helper: String;
  ResultCode: Integer;
begin
  if not RegKeyExists(HKLM, CoolingHelperServiceKey) then
    Exit;
  if UninstallSilent() then
  begin
    Log('Silent uninstall: the cooling helper removes itself once it finds Soltex gone.');
    Exit;
  end;
  Helper := ExpandConstant('{app}\SoltexCoolingHelper.exe');
  if not FileExists(Helper) then
    Helper := ExpandConstant('{commonpf64}\Soltex\CoolingHelper\SoltexCoolingHelper.exe');
  if ShellExec('runas', Helper, '--uninstall', '', SW_HIDE, ewWaitUntilTerminated, ResultCode) then
    Log(Format('SoltexCoolingHelper --uninstall returned %d.', [ResultCode]))
  else
    Log('The cooling helper was not removed now: ' + SysErrorMessage(ResultCode));
end;

{ "Lock when I sign in" on the Vigil page. The separate Vigil app has the same entry for its own program: that one stays. }
procedure RemoveVigilStart();
var
  Command: String;
begin
  if RegQueryStringValue(HKCU, RunKey, 'Vigil', Command)
    and (Pos(Lowercase(ExpandConstant('{app}\{#AppExeName}')), Lowercase(Command)) > 0) then
    RegDeleteValue(HKCU, RunKey, 'Vigil');
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then
  begin
    RemoveCoolingHelper();
    RemoveVigilStart();
  end;
end;

function InitializeUninstall(): Boolean;
var
  Reason: String;
begin
  Result := True;
  if not UninstallSilent() then
    Result := MsgBox('Remove Soltex?' + #13#10#13#10 +
      'Changes Soltex made to Windows stay as they are. To undo them first, choose No, open Soltex and use History.' + #13#10#13#10 +
      'If you changed the taskbar look, set it to Windows default in Soltex first. Otherwise it stays until you sign out or restart Windows.',
      mbConfirmation, MB_YESNO) = IDYES;
  if not Result then
    Exit;
  { Soltex must have quit before its files can be removed. A silent uninstall stops with a non-zero exit code. }
  Reason := QuitSoltex(ExpandConstant('{app}\{#AppExeName}'));
  if Reason <> '' then
  begin
    Log('Uninstall stopped: ' + Reason);
    if not UninstallSilent() then
      MsgBox(Reason + #13#10#13#10 + 'Quit Soltex from its icon in the notification area, then uninstall again.', mbError, MB_OK);
    Result := False;
  end;
end;
