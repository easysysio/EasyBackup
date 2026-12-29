; The Windows installer, for Inno Setup 6.3 or later:
;
;   iscc /DVersion=0.1.0 /DBinaries=<directory> packaging\windows\easybackup.iss
;
; The directory holds the x64 easybackup.exe, which Windows 11 on ARM runs too.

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
; Only administrators may write there, which matters because the agent runs this
; program as SYSTEM.
DisableDirPage=yes
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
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
Source: "{#Binaries}\easybackup.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "easybackup.ico"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
Source: "..\..\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\EasyBackup"; Filename: "{app}\easybackup.exe"; IconFilename: "{app}\easybackup.ico"

[Run]
Filename: "{app}\easybackup.exe"; Description: "Open EasyBackup"; Flags: postinstall nowait skipifsilent runasoriginaluser

[Code]
const
  EnvironmentKey = 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment';
  AgentTask = 'EasyBackup Agent';

var
  AgentsStopped: Boolean;

function Schtasks(Arguments: String): Boolean;
var
  Code: Integer;
begin
  Result := Exec(ExpandConstant('{sys}\schtasks.exe'), Arguments + ' /TN "' + AgentTask + '"',
    '', SW_HIDE, ewWaitUntilTerminated, Code) and (Code = 0);
end;

{ People may have an agent of their own too, named `EasyBackup Agent (<user>)`. }
procedure PersonalAgents(Action: String);
var
  Code: Integer;
begin
  Exec(ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe'),
    '-NoProfile -NonInteractive -Command "Get-ScheduledTask -TaskName ''' + AgentTask +
    ' (*'' -ErrorAction SilentlyContinue | ' + Action + '"', '', SW_HIDE,
    ewWaitUntilTerminated, Code);
end;

procedure StartAgents;
begin
  { Fails if there is none. }
  Schtasks('/Run');
  PersonalAgents('Start-ScheduledTask');
  AgentsStopped := False;
end;

{ Whether Windows would refuse to replace or delete the program. }
function InUse(Path: String): Boolean;
var
  Stream: TFileStream;
begin
  Result := False;
  if not FileExists(Path) then
    exit;
  try
    { fmOpenReadWrite or fmShareExclusive }
    Stream := TFileStream.Create(Path, $0012);
    Stream.Free;
  except
    Result := True;
  end;
end;

{ An agent that was told to stop takes a moment to be gone, and Windows does
  not let go of its program until then. Gives up after 15 seconds, as somebody
  may have the window open. }
procedure WaitForAgent;
var
  Tries: Integer;
begin
  Tries := 0;
  while (Tries < 60) and InUse(ExpandConstant('{app}\easybackup.exe')) do
  begin
    Sleep(250);
    Tries := Tries + 1;
  end;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  AgentsStopped := True;
  Schtasks('/End');
  PersonalAgents('Stop-ScheduledTask');
  WaitForAgent;
  Result := '';
end;

{ However setup ends, cancelled or failed too. }
procedure DeinitializeSetup;
begin
  if AgentsStopped then
    StartAgents;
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
    StartAgents;
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Code: Integer;
begin
  { Before any file is deleted, which is tried only once.
    Settings in C:\ProgramData\EasyBackup are kept. }
  if CurUninstallStep = usUninstall then
  begin
    Exec(ExpandConstant('{app}\easybackup.exe'), '--system agent uninstall', '', SW_HIDE,
      ewWaitUntilTerminated, Code);
    PersonalAgents('ForEach-Object { $_ | Stop-ScheduledTask; $_ | Unregister-ScheduledTask -Confirm:$false }');
    WaitForAgent;
  end;
  if CurUninstallStep = usPostUninstall then
    RemoveFromPath;
end;
