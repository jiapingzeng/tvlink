; The Windows setup. Build it with release\build.ps1, which passes Version and Bin.
; /DTest makes one that needs no administrator rights and leaves the service alone.
#if !Defined(Version) || !Defined(Numeric)
  #error Run release\build.ps1
#endif

[Setup]
#ifdef Test
AppId=tvlink-test
PrivilegesRequired=lowest
#else
AppId={{6E0C1B0E-6B0F-4E0B-9C57-5B1C7C0E9D42}
PrivilegesRequired=admin
#endif
AppName=tvlink
AppVersion={#Version}
AppVerName=tvlink {#Version}
AppPublisher=tvlink
VersionInfoVersion={#Numeric}
DefaultDirName={autopf}\tvlink
; The service must stay in a folder that only administrators can write to.
DisableDirPage=yes
DisableProgramGroupPage=yes
UsePreviousAppDir=no
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
CloseApplications=force
RestartApplications=no
UninstallDisplayIcon={app}\tvlink-app.exe
OutputBaseFilename=tvlink-{#Version}-x64-setup
Compression=lzma2
SolidCompression=yes
WizardStyle=modern

[Files]
Source: "{#Bin}\tvlinkd.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Bin}\tvlink.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Bin}\tvlink-app.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
Source: "{#Bin}\THIRD-PARTY.txt"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
#ifndef Test
Name: "{autoprograms}\tvlink"; Filename: "{app}\tvlink-app.exe"
#endif

[Run]
Filename: "{app}\tvlink-app.exe"; Description: "Open tvlink"; Flags: postinstall nowait skipifsilent runasoriginaluser

[UninstallRun]
#ifndef Test
Filename: "{sys}\taskkill.exe"; Parameters: "/f /im tvlink-app.exe"; Flags: runhidden; RunOnceId: "app"
Filename: "{app}\tvlinkd.exe"; Parameters: "uninstall"; Flags: runhidden; RunOnceId: "service"
#endif

[UninstallDelete]
Type: filesandordirs; Name: "{app}\update"

[Code]
var
  ServiceFailed: Boolean;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Code: Integer;
begin
  Result := '';
#ifndef Test
  // Fails harmlessly when there is no service yet.
  Exec(ExpandConstant('{sys}\net.exe'), 'stop tvlink', '', SW_HIDE, ewWaitUntilTerminated, Code);
  // The process outlives the service by a moment.
  Sleep(1000);
#endif
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  Code: Integer;
  Command: String;
begin
  if CurStep <> ssPostInstall then
    exit;
#ifdef Test
  Command := '--version';
#else
  Command := 'install';
#endif
  if not Exec(ExpandConstant('{app}\tvlinkd.exe'), Command, '', SW_HIDE, ewWaitUntilTerminated, Code) or (Code <> 0) then
  begin
    ServiceFailed := True;
    SuppressibleMsgBox('The tvlink service could not be installed. To see why, run this in an administrator terminal:'
      + #13#10 + ExpandConstant('"{app}\tvlinkd.exe" install'), mbError, MB_OK, IDOK);
  end;
end;

function GetCustomSetupExitCode: Integer;
begin
  Result := 0;
  if ServiceFailed then
    Result := 100;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
#ifndef Test
  if CurUninstallStep = usPostUninstall then
    RegDeleteValue(HKEY_CURRENT_USER, 'Software\Microsoft\Windows\CurrentVersion\Run', 'tvlink');
#endif
end;
