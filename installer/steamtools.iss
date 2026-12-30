; SteamTools Inno Setup 安装器
;
; 构建: iscc /DVERSION=0.1.0 installer/steamtools.iss
; 安装器把 3 个 DLL 放进 Steam 根目录, 注册卸载信息; 卸载时删文件与数据目录.

#ifndef VERSION
  #define VERSION "0.0.0"
#endif
#ifndef CONNECT_HELPER_SOURCE
  #define CONNECT_HELPER_SOURCE "..\target\release\stt-connect-helper.exe"
#endif

#define APP_NAME "SteamTools"
#define APP_PUBLISHER "SteamTools Project"
#define APP_URL "https://github.com/SteamToolsProject/SteamTools"

[Setup]
AppId={{8A3E6C11-3D1E-4F9A-9B4C-2D0F6E5A7B1C}
AppName={#APP_NAME}
AppVersion={#VERSION}
AppPublisher={#APP_PUBLISHER}
AppPublisherURL={#APP_URL}
AppSupportURL={#APP_URL}
DefaultDirName={code:GetSteamDir}
; 显示实际目录, 浏览时不要额外拼接子目录.
DisableDirPage=no
AppendDefaultDirName=no
DirExistsWarning=no
DisableReadyPage=no
AlwaysShowDirOnReadyPage=yes
; 不沿用旧安装目录: 旧版可能装到了已废弃的 Steam 根, 必须按本次探测结果覆盖.
UsePreviousAppDir=no
; 卸载器收敛进数据目录, 别污染 Steam 根目录.
; 不放 {app}\steamtools\update: 那是自更新工作区, 版本追平后会被整体清理.
UninstallFilesDir={app}\steamtools
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
OutputDir=..\dist
OutputBaseFilename=SteamTools-Setup-{#VERSION}
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
UninstallDisplayName={#APP_NAME} {#VERSION}
UninstallDisplayIcon={app}\stbase.dll
; 权限模式由用户选择. 锁定的文件不能推迟到重启后静默覆盖.

[Languages]
Name: "chinesesimplified"; MessagesFile: "compiler:Languages\ChineseSimplified.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Files]
Source: "..\target\release\stbase.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\dwmapi.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\xinput1_4.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\assets\steam_api64.dll"; DestDir: "{app}\steamtools\connect"; Flags: ignoreversion
Source: "..\assets\wintun.dll"; DestDir: "{app}\steamtools\connect"; Flags: ignoreversion
Source: "{#CONNECT_HELPER_SOURCE}"; DestDir: "{app}\steamtools\connect"; DestName: "SteamTools 联机组网.exe"; Flags: ignoreversion
Source: "..\target\release\stbase.dll"; DestDir: "{tmp}"; Flags: dontcopy
Source: "..\target\release\dwmapi.dll"; DestDir: "{tmp}"; Flags: dontcopy
Source: "..\target\release\xinput1_4.dll"; DestDir: "{tmp}"; Flags: dontcopy
Source: "..\README.md"; DestDir: "{app}\steamtools"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}\steamtools"; Flags: ignoreversion

[InstallDelete]
; 旧版联机辅助程序叫 stt-connect-helper.exe, 升级后清掉.
Type: files; Name: "{app}\steamtools\connect\stt-connect-helper.exe"

[UninstallDelete]
; 数据目录整体删掉 (含 host.log / lua / pattern 缓存 / update staging).
Type: filesandordirs; Name: "{app}\steamtools"
; 更新/恢复留下的备份与中间文件一并清掉.
Type: files; Name: "{app}\stbase.dll.old"
Type: files; Name: "{app}\stbase.dll.new"
Type: files; Name: "{app}\stbase.dll.bad"
Type: files; Name: "{app}\dwmapi.dll.old"
Type: files; Name: "{app}\xinput1_4.dll.old"

[Code]
// 用 WMI 查 steam.exe 进程, 不用窗口标题: 任意标题为 "Steam" 的窗口都会误报,
// 用户关干净 Steam / 重启后仍装不上.
// 注: 先前 Toolhelp32 方案没编过 — PascalScript 的 Char 是 1 字节,
// 和 W 版快照返回的 WCHAR 缓冲布局对不上, 且 char 数组不能直接转 string.
var
  SteamFound: string;
  MultipleRoots: Boolean;
  FailedFiles: string;
  ReviewedDir, ReviewedFiles: string;

const
  SteamPathKey = 'Software\Valve\Steam';
  SteamPathValue = 'SteamPath';
  SteamInstallValue = 'InstallPath';

// 去掉首尾空白与包裹引号; Steam 注册表偶发带引号或尾随空格.
function TrimPath(const S: string): string;
var
  L, R: Integer;
begin
  L := 1;
  R := Length(S);
  while (L <= R) and (S[L] <= ' ') do
    L := L + 1;
  while (R >= L) and (S[R] <= ' ') do
    R := R - 1;
  if (L <= R) and (S[L] = '"') and (S[R] = '"') and (R > L) then
  begin
    L := L + 1;
    R := R - 1;
  end;
  Result := Copy(S, L, R - L + 1);
  // 注册表常见 e:/program files/steam, 统一成反斜杠便于后续拼接.
  StringChangeEx(Result, '/', '\', True);
  // 去掉尾部反斜杠, 避免 steam.exe 拼成 ...\\steam.exe.
  while (Length(Result) > 3) and (Result[Length(Result)] = '\') do
    SetLength(Result, Length(Result) - 1);
end;

// 目录里必须有 steam.exe, 才算真正的 Steam 根目录 (排除卸载残留注册表).
function IsSteamRoot(const Dir: string): Boolean;
begin
  Result := (Dir <> '') and DirExists(Dir) and FileExists(AddBackslash(Dir) + 'steam.exe');
end;

function Ui(const Zh, En: string): string;
begin
  if ActiveLanguage = 'chinesesimplified' then Result := Zh else Result := En;
end;

// 保留第一个有效候选. 文件修改时间不能证明用户正在使用该目录.
procedure TryCandidate(const Dir: string);
begin
  if not IsSteamRoot(Dir) then Exit;
  if SteamFound = '' then SteamFound := Dir
  else if CompareText(SteamFound, Dir) <> 0 then MultipleRoots := True;
end;

// 同一根键中的两项独立验证, 旧路径不能挡住新路径.
procedure ReadSteamPathFromRoot(RootKey: Integer);
var
  Value: string;
begin
  if RegQueryStringValue(RootKey, SteamPathKey, SteamPathValue, Value) then
    TryCandidate(TrimPath(Value));
  if RegQueryStringValue(RootKey, SteamPathKey, SteamInstallValue, Value) then
    TryCandidate(TrimPath(Value));
end;

procedure ReadSteamPath;
begin
  SteamFound := '';
  MultipleRoots := False;

  ReadSteamPathFromRoot(HKCU);
  ReadSteamPathFromRoot(HKLM);
  // 64 位系统上部分安装把路径写在非重定向视图.
  if IsWin64 then
    ReadSteamPathFromRoot(HKLM64);

  // 注册表缺失但 Steam 装在常见位置时兜底; 仍要求 steam.exe 存在.
  TryCandidate('C:\Program Files (x86)\Steam');
  TryCandidate('C:\Program Files\Steam');
  TryCandidate('D:\Program Files\Steam');
  TryCandidate('D:\Program Files (x86)\Steam');
  TryCandidate('E:\Program Files\Steam');
  TryCandidate('E:\Program Files (x86)\Steam');
  TryCandidate('C:\Steam');
  TryCandidate('D:\Steam');
  TryCandidate('E:\Steam');

end;

// 未检测到时仅为目录页提供初始盘符. 向导会清空输入框并要求用户选择.
function GetSteamDir(Param: string): string;
begin
  Result := SteamFound;
  if Result = '' then Result := ExpandConstant('{sd}\');
end;

// 只认 steam.exe 进程: 安装器要换的 DLL 由它加载; 窗口标题不可靠.
// WQL 的文本比较不区分大小写, 等价于 SameText.
function IsSteamRunning(): Boolean;
var
  Locator, Service, Processes: Variant;
begin
  Result := False;
  try
    Locator := CreateOleObject('WbemScripting.SWbemLocator');
    Service := Locator.ConnectServer('.', 'root\CIMV2', '', '');
    Processes := Service.ExecQuery(
      'SELECT ProcessId FROM Win32_Process WHERE Name = ''steam.exe''');
    Result := Processes.Count > 0;
    Processes := Unassigned;
    Service := Unassigned;
    Locator := Unassigned;
  except
    // WMI 服务不可用时放行 (复制若真被占用, Inno 会重试), 不误拦.
    Result := False;
  end;
end;

// 循环提示直到 steam.exe 退出, 或用户取消; 避免一次误判就整段安装中止.
function ConfirmSteamNotRunning(const ForUninstall: Boolean): Boolean;
var
  Hint: string;
begin
  if ForUninstall then
    Hint := '卸载'
  else
    Hint := '安装';

  while IsSteamRunning() do
  begin
    if MsgBox(
         '检测到 steam.exe 仍在运行, 无法' + Hint + ' (DLL 会被占用).' + #13#10#13#10 +
         '请完全退出 Steam: 托盘图标右键 → 退出 Steam.' + #13#10 +
         '也可在任务管理器结束 steam.exe 后点「重试」.' + #13#10#13#10 +
         '若任务管理器已无 steam.exe 仍提示, 请反馈本信息.',
         mbError, MB_RETRYCANCEL) <> IDRETRY then
    begin
      Result := False;
      Exit;
    end;
  end;
  Result := True;
end;

function InitializeSetup(): Boolean;
begin
  ReadSteamPath;
  Result := not (WizardSilent and (MultipleRoots or (SteamFound = '')) and
    (ExpandConstant('{param:DIR|}') = ''));
  if not Result then Log('A unique Steam directory is required for silent setup.');
end;

function InitializeUninstall(): Boolean;
begin
  Result := ConfirmSteamNotRunning(True);
end;

procedure AddName(var Names: string; const Name: string);
begin
  if Names <> '' then Names := Names + ', ';
  Names := Names + Name;
end;

function ExistingFiles(const Dir: string): string;
var Base: string;
begin
  Base := AddBackslash(Dir);
  Result := '';
  if FileExists(Base + 'stbase.dll') then AddName(Result, 'stbase.dll');
  if FileExists(Base + 'dwmapi.dll') then AddName(Result, 'dwmapi.dll');
  if FileExists(Base + 'xinput1_4.dll') then AddName(Result, 'xinput1_4.dll');
end;

procedure InitializeWizard;
begin
  if (SteamFound = '') and (ExpandConstant('{param:DIR|}') = '') then
    WizardForm.DirEdit.Text := '';
end;

procedure CurPageChanged(CurPageID: Integer);
begin
  // 从准备页返回时, Inno 可能复用上次的摘要. 每次显示前都要重新检查.
  if CurPageID = wpReady then
  begin
    ReviewedDir := WizardDirValue;
    ReviewedFiles := ExistingFiles(ReviewedDir);
    WizardForm.ReadyMemo.Text := ReviewedDir;
    if ReviewedFiles <> '' then
    begin
      WizardForm.ReadyMemo.Lines.Add(Ui('将替换以下同名文件，可能影响其他工具。', 'Replacing these files may affect other tools.'));
      WizardForm.ReadyMemo.Lines.Add(ReviewedFiles);
      WizardForm.NextButton.Caption := Ui('替换并安装', 'Replace files');
    end;
  end
  else if (CurPageID = wpFinished) and (FailedFiles <> '') then
  begin
    WizardForm.FinishedHeadingLabel.Caption := Ui('文件校验失败', 'Verification failed');
    WizardForm.FinishedLabel.Caption := FailedFiles;
  end;
end;

function NextButtonClick(CurPageID: Integer): Boolean;
begin
  Result := True;
  if (CurPageID = wpSelectDir) and not IsSteamRoot(WizardDirValue) then
  begin
    SuppressibleMsgBox(Ui('请选择包含 steam.exe 的目录。', 'Select a folder containing steam.exe.'), mbError, MB_OK, IDOK);
    Result := False;
  end;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var Dir, Files: String;
begin
  Dir := WizardDirValue;
  Files := ExistingFiles(Dir);
  Result := '';
  if not IsSteamRoot(Dir) then
    Result := Ui('目录中没有 steam.exe，请重新选择。', 'The selected folder does not contain steam.exe.')
  else if (not WizardSilent) and ((CompareText(ReviewedDir, Dir) <> 0) or (ReviewedFiles <> Files)) then
    Result := Ui('目录或文件列表有变化，请返回确认。', 'The destination changed. Go back and review it again.')
  else if WizardSilent and (Files <> '') and FileExists(AddBackslash(Dir) + 'OpenSteamTool.dll') then
    Result := Ui('发现其他工具的同名文件风险，请使用交互安装确认。', 'Possible file conflict. Review in interactive setup.')
  else if IsSteamRunning() then
    Result := Ui('请从托盘完全退出 Steam 后重试。', 'Exit Steam from the system tray and retry.');
end;

procedure VerifyBundledFile(const FileName: string);
var Installed, Bundled: string;
begin
  try
    Installed := AddBackslash(ExpandConstant('{app}')) + FileName;
    ExtractTemporaryFile(FileName);
    Bundled := AddBackslash(ExpandConstant('{tmp}')) + FileName;
    if FileExists(Installed) and (GetSHA256OfFile(Installed) = GetSHA256OfFile(Bundled)) then Exit;
  except
    Log('Verification unavailable for ' + FileName);
  end;
  AddName(FailedFiles, FileName);
  Log('Verification failed for ' + FileName);
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
  begin
    VerifyBundledFile('stbase.dll');
    VerifyBundledFile('dwmapi.dll');
    VerifyBundledFile('xinput1_4.dll');
  end;
end;

function GetCustomSetupExitCode: Integer;
begin
  Result := 0;
  if FailedFiles <> '' then Result := 10;
end;
