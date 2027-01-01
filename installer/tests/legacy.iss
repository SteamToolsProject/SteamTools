; 复现旧卸载记录的按路径删除行为. 仅允许在隔离目录运行.
#ifndef COEXIST_TEST
  #error Test builds only
#endif

[Setup]
AppId=SteamToolsCoexistFixture-614e005d-ec46-4d20-86dc-b53ff3a4dc77
AppName=SteamTools
AppVersion={#VERSION}
DefaultDirName={src}\sandbox
UsePreviousAppDir=no
UninstallFilesDir={app}\steamtools
PrivilegesRequired=lowest
CreateUninstallRegKey=no
CloseApplications=no
OutputDir=..\dist
OutputBaseFilename=SteamTools-Setup-{#VERSION}

[Files]
Source: "..\target\release\stbase.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\dwmapi.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\xinput1_4.dll"; DestDir: "{app}"; Flags: ignoreversion

[UninstallDelete]
Type: files; Name: "{app}\steamtools\user.txt"

[Code]
function PrepareToInstall(var NeedsRestart: Boolean): string;
begin
  Result := 'Test directory required';
  if (CompareText(WizardDirValue, ExpandConstant('{src}\sandbox')) = 0) and
    FileExists(ExpandConstant('{src}\sandbox\fixture.txt')) then Result := '';
end;
