; SteamTools Inno Setup 安装器
;
; 构建: 先构建发布文件和 stt-maintenance, 再用 iscc /DVERSION=0.1.0 installer/steamtools.iss
; 仅清理能确认属于本次安装的文件.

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
#ifdef COEXIST_TEST
AppId=SteamToolsCoexistFixture-614e005d-ec46-4d20-86dc-b53ff3a4dc77
CreateUninstallRegKey=no
CloseApplications=no
#else
AppId={{8A3E6C11-3D1E-4F9A-9B4C-2D0F6E5A7B1C}
#endif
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
; 旧记录会按路径删除后装的文件. 本版重新登记随包文件, 保留未登记数据.
UninstallLogMode=overwrite
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
OutputDir=..\dist
OutputBaseFilename=SteamTools-Setup-{#VERSION}
Compression=lzma2
SolidCompression=yes
WizardStyle=modern dark
WizardSizePercent=100
WizardSmallImageFile=rail.png
SetupIconFile=rail.ico
DisableWelcomePage=yes
UninstallDisplayName={#APP_NAME} {#VERSION}
UninstallDisplayIcon={app}\stbase.dll
; 权限模式由用户选择. 锁定的文件不能推迟到重启后静默覆盖.

[Languages]
Name: "chinesesimplified"; MessagesFile: "compiler:Languages\ChineseSimplified.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Files]
Source: "legacy-releases.txt"; Flags: dontcopy
Source: "..\target\release\stt-maintenance.exe"; Flags: dontcopy
Source: "..\target\release\stbase.dll"; DestDir: "{app}"; Flags: ignoreversion uninsneveruninstall
Source: "..\target\release\dwmapi.dll"; DestDir: "{app}"; Flags: ignoreversion uninsneveruninstall
Source: "..\target\release\xinput1_4.dll"; DestDir: "{app}"; Flags: ignoreversion uninsneveruninstall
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
Type: dirifempty; Name: "{app}\steamtools\connect"
Type: dirifempty; Name: "{app}\steamtools"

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
  ReviewedSnapshot, Conflicts: string;
  OstPresent, SteamCheckFailed: Boolean;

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
  SteamCheckFailed := False;
#ifdef COEXIST_TEST
  Exit;
#endif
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
    SteamCheckFailed := True;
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
#ifdef COEXIST_TEST
  SteamFound := ExpandConstant('{src}\sandbox');
  Result := FileExists(AddBackslash(SteamFound) + 'fixture.txt');
#else
  ReadSteamPath;
  Result := not (WizardSilent and (MultipleRoots or (SteamFound = '')) and
    (ExpandConstant('{param:DIR|}') = ''));
  if not Result then Log('A unique Steam directory is required for silent setup.');
#endif
end;

procedure AddName(var Names: string; const Name: string);
begin
  if Names <> '' then Names := Names + ', ';
  Names := Names + Name;
end;

#include "ownership.iss"

function InitializeUninstall(): Boolean;
var Base, Problem: string;
    Hashes: TArrayOfString;
begin
  LoadOstList;
  Base := AddBackslash(ExpandConstant('{app}'));
  Result := False;
  if not LoadReceipt(Base, Hashes) then
  begin
    Log('Uninstall paused: missing or invalid ownership record.');
    if not UninstallSilent then
      MsgBox(Ui('安装记录缺失或损坏，文件已保留。请用相同版本安装器核对文件后重试。',
        'Installation record missing or damaged. Verify the files with the same setup version and retry.'),
        mbError, MB_OK);
    Exit;
  end;
  if UninstallSilent then
  begin
    if IsSteamRunning() then Exit;
  end
  else if not ConfirmSteamNotRunning(True) then Exit;
  Problem := AcquireUpdateGuard(Base);
  if Problem <> '' then
  begin
    Log(Problem);
    if not UninstallSilent then MsgBox(Problem, mbError, MB_OK);
    Exit;
  end;
  Result := CanRemoveFile(Base + ReceiptName) and LoadReceipt(Base, Hashes);
  if Result then Problem := CheckUninstallFiles(Base, Hashes);
  if Problem <> '' then
  begin
    Result := False;
    Log('Uninstall paused: cannot verify or remove ' + Problem);
    if not UninstallSilent then
      MsgBox(Ui('无法核对或移除下列文件，请检查版本、占用和写入权限。',
        'Check the version, file locks and permissions for this file.') + #13#10 + Problem,
        mbError, MB_OK);
    Exit;
  end;
  if not Result and not UninstallSilent then
    MsgBox(Ui('安装记录不可用，请检查文件权限后重试。',
      'Cannot access the installation record. Check permissions and retry.'), mbError, MB_OK);
end;

procedure ManageClick(Sender: TObject); forward;

#include "wizard.iss"

procedure InitializeWizard;
begin
  LoadOstList;
  ExtractTemporaryFile('legacy-releases.txt');
  if not LoadStringsFromFile(ExpandConstant('{tmp}\legacy-releases.txt'), LegacyReleases) then
    RaiseException(Ui('无法读取旧版文件清单。', 'Cannot read the bundled release list.'));
  if (SteamFound = '') and (ExpandConstant('{param:DIR|}') = '') then
    WizardForm.DirEdit.Text := '';
  BuildLayout;
#ifdef COEXIST_TEST
  // 每次测试使用独立标题, 避免操作其他安装窗口.
  WizardForm.Caption := 'SteamTools fixture ' + ExtractFileName(ExtractFileDir(ExpandConstant('{src}')));
#endif
end;

procedure RefreshWizardPage(CurPageID: Integer; Rescanned: Boolean);
begin
  // 从准备页返回时, Inno 可能复用上次的摘要. 每次显示前都要重新检查.
  if CurPageID = wpReady then
  begin
    ReviewedDir := WizardDirValue;
    ReviewedSnapshot := InspectFiles(ReviewedDir, ReviewedFiles, Conflicts, OstPresent);
  end;
  ShowPage(CurPageID, Rescanned);
end;

procedure CurPageChanged(CurPageID: Integer);
begin
  RefreshWizardPage(CurPageID, False);
end;

procedure CancelButtonClick(CurPageID: Integer; var Cancel, Confirm: Boolean);
begin
  if (CurPageID = wpReady) and ManagementDone then Confirm := False;
end;

function ApplyManagement(Mask: Integer): string;
var Files, Unknown, Params, ProgramPath: string;
    HasOst: Boolean;
    Code: Integer;
begin
  Result := Ui('目录或文件已变化', 'Folder or files changed');
  if (CompareText(ReviewedDir, WizardDirValue) <> 0) or not IsSteamRoot(ReviewedDir) then Exit;
#ifdef COEXIST_TEST
  if (CompareText(ReviewedDir, SteamFound) <> 0) or
    not FileExists(AddBackslash(ReviewedDir) + 'fixture.txt') then Exit;
#endif
  if ReviewedSnapshot <> InspectFiles(ReviewedDir, Files, Unknown, HasOst) then Exit;
  if not CanManage or (Mask <> PauseMask) then Exit;
  if IsSteamRunning() or SteamCheckFailed then
  begin
    Result := Ui('请确认 Steam 已完全退出', 'Check that Steam has exited');
    Exit;
  end;
  Result := Ui('操作未完成，请重新核对', 'Change incomplete · Review files');
  ProgramPath := ExpandConstant('{tmp}\stt-maintenance.exe');
  if not FileExists(ProgramPath) then ExtractTemporaryFile('stt-maintenance.exe');
  if CompareText(FileDigest(ProgramPath),
    '{#GetSHA256OfFile("..\target\release\stt-maintenance.exe")}') <> 0 then Exit;
  Params := '"' + AddBackslash(ReviewedDir) + '." ' + IntToStr(Mask) + ' ' + ManagementReceipt;
  if not Exec(ProgramPath, Params, ExpandConstant('{tmp}'), SW_HIDE, ewWaitUntilTerminated, Code) then Exit;
  if Code = 2 then
    Result := Ui('安装、卸载或更新正在进行', 'Another operation is in progress')
  else if Code = 0 then Result := '';
end;

procedure ManageClick(Sender: TObject);
var Question, Status: string;
    Mask: Integer;
begin
  if WizardSilent or not CanManage or not ManageButton.Visible then Exit;
  Mask := PauseMask;
  if Mask = 0 then
    Question := Ui('暂停 SteamTools，暂存以下两个文件？不会启用其他工具。',
      'Pause SteamTools and save these files? Other tools will not be enabled.')
  else
    Question := Ui('恢复 SteamTools 的文件？不会覆盖已有文件。',
      'Restore SteamTools files? Existing files will not be overwritten.');
  Question := Question + #13#10#13#10 + ReviewedDir + #13#10 + CoreName(1) + ', ' + CoreName(2);
  if MsgBox(Question, mbConfirmation, MB_YESNO or MB_DEFBUTTON2) <> IDYES then Exit;
  ManageButton.Enabled := False;
  try
    try
      Status := ApplyManagement(Mask);
    except
      Status := Ui('无法完成文件操作', 'File operation failed');
    end;
    RefreshWizardPage(wpReady, False);
    if (Status = '') and (not CanManage or ((Mask = 0) and (PauseMask <> 3)) or
      ((Mask <> 0) and (PauseMask <> 0))) then
      Status := Ui('操作后文件校验未通过', 'File verification failed');
    if Status <> '' then ShowManagementResult(Status, False)
    else if Mask = 0 then ShowManagementResult(Ui('SteamTools 已暂停', 'SteamTools is paused'), True)
    else ShowManagementResult(Ui('SteamTools 文件已恢复', 'SteamTools files restored'), True);
  finally
    ManageButton.Enabled := True;
  end;
end;

function NextButtonClick(CurPageID: Integer): Boolean;
begin
  Result := True;
  if (CurPageID = wpReady) and (ManagementNotice or (Conflicts <> '') or (PauseMask <> 0)) and not WizardSilent then
  begin
    // 本次只刷新结果. 即使冲突已解除, 也要留在确认页.
    RefreshWizardPage(wpReady, not ManagementNotice and (PauseMask = 0));
    Result := False;
    Exit;
  end;
  if (CurPageID = wpSelectDir) and not IsSteamRoot(WizardDirValue) then
  begin
    SuppressibleMsgBox(Ui('请选择包含 steam.exe 的目录。', 'Select a folder containing steam.exe.'), mbError, MB_OK, IDOK);
    Result := False;
  end;
end;

function ReviewChangeReason(const Unknown: string): string;
begin
  BlockedFiles := Unknown;
  if BlockedFiles <> '' then
    Result := Ui('确认后发现同名文件冲突。原文件已保留，请点击「返回」核对。',
      'Setup found a new conflict and kept the files. Click Back to review.')
  else
    Result := Ui('目录或文件内容有变化，请返回确认。', 'The destination changed. Go back and review it again.');
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var Dir, Files, Snapshot, Unknown: String;
    HasOst: Boolean;
#ifdef COEXIST_TEST
    Waits: Integer;
#endif
begin
  ReleaseUpdateGuard;
  BlockedFiles := '';
  Dir := WizardDirValue;
#ifdef COEXIST_TEST
  if (CompareText(Dir, SteamFound) <> 0) or not FileExists(AddBackslash(Dir) + 'fixture.txt') then
  begin
    Result := 'Test directory required';
    Exit;
  end;
#endif
  Snapshot := InspectFiles(Dir, Files, Unknown, HasOst);
  Result := '';
  if not IsSteamRoot(Dir) then
    Result := Ui('目录中没有 steam.exe，请重新选择。', 'The selected folder does not contain steam.exe.')
  else if (not WizardSilent) and ((CompareText(ReviewedDir, Dir) <> 0) or (ReviewedSnapshot <> Snapshot)) then
    Result := ReviewChangeReason(Unknown)
  else if PauseMask <> 0 then
    Result := Ui('发现暂存的文件，请在安装向导中核对后再安装。',
      'Saved files found. Review them in the setup wizard first.')
  else if Unknown <> '' then
    Result := Ui('已保留来源不明的文件，安装已暂停。', 'Unrecognized files preserved. Setup paused. ') + Unknown
  else if IsSteamRunning() then
    Result := Ui('请从托盘完全退出 Steam 后重试。', 'Exit Steam from the system tray and retry.')
  else
    Result := AcquireUpdateGuard(AddBackslash(Dir));
  if Result = '' then
  begin
#ifdef COEXIST_TEST
    Waits := 0;
    while FileExists(AddBackslash(Dir) + 'hold.fixture') and (Waits < 240) do
    begin
      Sleep(50);
      Waits := Waits + 1;
    end;
#endif
    if Snapshot <> InspectFiles(Dir, Files, Unknown, HasOst) then
      Result := ReviewChangeReason(Unknown)
    else if not CanRemoveFile(AddBackslash(Dir) + ReceiptName) then
      Result := Ui('无法更新 installed.sha256，请检查只读属性或文件占用后重试。',
        'Cannot replace installed.sha256. Check for a read-only or locked file and retry.');
  end;
  if Result <> '' then ReleaseUpdateGuard;
  BlockReason := Result;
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
    if FailedFiles = '' then SaveReceipt(ExpandConstant('{app}'));
  end;
end;

function GetCustomSetupExitCode: Integer;
begin
  Result := 0;
  if FailedFiles <> '' then Result := 10;
end;
