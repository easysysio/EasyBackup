; The Windows installer, for Inno Setup 6.3 or later:
;
;   iscc /DVersion=0.1.0 /DBinaries=<directory> packaging\windows\easybackup.iss
;
; The directory holds x64\easybackup.exe, arm64\easybackup.exe and
; x86\easybackup.exe; the installer picks the one for the machine.

#ifndef Version
  #error Pass /DVersion=<version>
#endif
#ifndef Binaries
  #error Pass /DBinaries=<directory>
#endif

[Setup]
AppId={{6E0B6C0B-3B0D-4C39-9B53-0D1C5B0E7A64}
AppName=EasyBackup
AppVersion={#Version}
AppPublisher=EasyBackup contributors
AppPublisherURL=https://github.com/easysysio/EasyBackup
DefaultDirName={autopf}\EasyBackup
DisableProgramGroupPage=yes
DisableDirPage=auto
; The agent runs this program as SYSTEM, so only administrators may change it.
PrivilegesRequired=admin
ArchitecturesInstallIn64BitMode=x64compatible or arm64
MinVersion=10.0
ChangesEnvironment=yes
UninstallDisplayIcon={app}\easybackup.ico
SetupIconFile=easybackup.ico
WizardStyle=modern
Compression=lzma2
SolidCompression=yes
OutputDir=..\..\dist
OutputBaseFilename=EasyBackup-{#Version}-windows-setup

[Files]
Source: "{#Binaries}\x64\easybackup.exe"; DestDir: "{app}"; Check: IsX64OS; Flags: ignoreversion
Source: "{#Binaries}\arm64\easybackup.exe"; DestDir: "{app}"; Check: IsArm64; Flags: ignoreversion solidbreak
Source: "{#Binaries}\x86\easybackup.exe"; DestDir: "{app}"; Check: IsX86OS; Flags: ignoreversion solidbreak
Source: "easybackup.ico"; DestDir: "{app}"; Flags: ignoreversion solidbreak
Source: "..\..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
Source: "..\..\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\EasyBackup"; Filename: "{app}\easybackup.exe"; IconFilename: "{app}\easybackup.ico"

[Run]
Filename: "{app}\easybackup.exe"; Description: "Open EasyBackup"; Flags: postinstall nowait skipifsilent runasoriginaluser

[UninstallRun]
; Settings in C:\ProgramData\EasyBackup are kept.
Filename: "{app}\easybackup.exe"; Parameters: "--system agent uninstall"; Flags: runhidden; RunOnceId: "Agent"

[Code]
const
  EnvironmentKey = 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment';
  AgentTask = 'EasyBackup Agent';

function Schtasks(Arguments: String): Boolean;
var
  Code: Integer;
begin
  Result := Exec(ExpandConstant('{sys}\schtasks.exe'), Arguments + ' /TN "' + AgentTask + '"',
    '', SW_HIDE, ewWaitUntilTerminated, Code) and (Code = 0);
end;

{ Windows does not let go of a program that is running. }
function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  if Schtasks('/End') then
    Sleep(2000);
  Result := '';
end;

procedure AddToPath;
var
  Path, Directory: String;
begin
  Directory := ExpandConstant('{app}');
  if not RegQueryStringValue(HKLM, EnvironmentKey, 'Path', Path) then
    exit;
  if Pos(';' + Lowercase(Directory) + ';', ';' + Lowercase(Path) + ';') > 0 then
    exit;
  if (Path <> '') and (Path[Length(Path)] <> ';') then
    Path := Path + ';';
  RegWriteExpandStringValue(HKLM, EnvironmentKey, 'Path', Path + Directory);
end;

procedure RemoveFromPath;
var
  Path, Directory: String;
  Start: Integer;
begin
  Directory := ExpandConstant('{app}');
  if not RegQueryStringValue(HKLM, EnvironmentKey, 'Path', Path) then
    exit;
  Start := Pos(';' + Lowercase(Directory) + ';', ';' + Lowercase(Path) + ';');
  if Start = 0 then
    exit;
  { Together with the separator before it, or after it if it comes first. }
  if Start > 1 then
    Delete(Path, Start - 1, Length(Directory) + 1)
  else
    Delete(Path, 1, Length(Directory) + 1);
  RegWriteExpandStringValue(HKLM, EnvironmentKey, 'Path', Path);
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
  begin
    AddToPath;
    { After an upgrade, start the agent again. Fails if there is none. }
    Schtasks('/Run');
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usPostUninstall then
    RemoveFromPath;
end;
