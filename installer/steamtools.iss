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
; 安装位置定死为注册表里的 Steam 根目录, 不让用户改.
DisableDirPage=yes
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
; 安装器本身不改系统: 只往 Steam 目录写文件, 不需要 admin (Steam 装在
; Program Files 时由 PrivilegesRequiredOverridesAllowed 提示提权).

[Languages]
Name: "chinesesimplified"; MessagesFile: "compiler:Languages\ChineseSimplified.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Files]
Source: "..\target\release\stbase.dll"; DestDir: "{app}"; Flags: ignoreversion restartreplace
Source: "..\target\release\dwmapi.dll"; DestDir: "{app}"; Flags: ignoreversion restartreplace
Source: "..\target\release\xinput1_4.dll"; DestDir: "{app}"; Flags: ignoreversion restartreplace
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
  BestDir: string;
  BestTime: TFileTime;
  HasBest: Boolean;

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

function IsNewerFileTime(const A, B: TFileTime): Boolean;
begin
  if A.dwHighDateTime <> B.dwHighDateTime then
    Result := A.dwHighDateTime > B.dwHighDateTime
  else
    Result := A.dwLowDateTime > B.dwLowDateTime;
end;

function SteamExeTime(const Dir: string; var T: TFileTime): Boolean;
var
  FindRec: TFindRec;
begin
  Result := False;
  if FindFirst(AddBackslash(Dir) + 'steam.exe', FindRec) then
  begin
    T := FindRec.LastWriteTime;
    FindClose(FindRec);
    Result := True;
  end;
end;

// 多个候选根并存时取 steam.exe 最新的那个: 重装 Steam 后旧根可能还在.
procedure TryCandidate(const Dir: string);
var
  T: TFileTime;
begin
  if not IsSteamRoot(Dir) then Exit;
  if not SteamExeTime(Dir, T) then Exit;
  if (not HasBest) or IsNewerFileTime(T, BestTime) then
  begin
    BestDir := Dir;
    BestTime := T;
    HasBest := True;
  end;
end;

function GetFileSize(const FileName: String): Int64;
var
  FindRec: TFindRec;
begin
  Result := -1;
  if FindFirst(FileName, FindRec) then
  begin
    Result := (Int64(FindRec.SizeHigh) shl 32) or FindRec.SizeLow;
    FindClose(FindRec);
  end;
end;

// 从单个根键读 SteamPath / InstallPath.
function ReadSteamPathFromRoot(RootKey: Integer): string;
var
  Value: string;
begin
  Result := '';
  if RegQueryStringValue(RootKey, SteamPathKey, SteamPathValue, Value) then
    Result := TrimPath(Value);
  if (Result = '') and RegQueryStringValue(RootKey, SteamPathKey, SteamInstallValue, Value) then
    Result := TrimPath(Value);
end;

// 多源探测: HKCU → HKLM(32) → HKLM64 → 常见默认路径 (仅当该处确有 steam.exe).
// 多个候选并存时取 steam.exe 最新的那个, 避免旧根残留把安装器带偏.
// 未装 Steam / 注册表残留 / 路径损坏时返回空串, 由 InitializeSetup 明确拒绝.
function ReadSteamPath(): string;
begin
  BestDir := '';
  HasBest := False;

  TryCandidate(ReadSteamPathFromRoot(HKCU));
  TryCandidate(ReadSteamPathFromRoot(HKLM));
  // 64 位系统上部分安装把路径写在非重定向视图.
  if IsWin64 then
    TryCandidate(ReadSteamPathFromRoot(HKLM64));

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

  Result := BestDir;
end;

// 只返回已验证的 Steam 根目录; 找不到时给空串, 绝不臆造路径.
function GetSteamDir(Param: string): string;
begin
  Result := SteamFound;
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
var
  DiagPath: string;
  RawHkcu, RawHklm: string;
  SteamRunning: Boolean;
begin
  Result := False;

  // 诊断: 原始注册表值 vs 最终采用路径, 方便用户反馈 "没装 Steam 却怎样" 类问题.
  RawHkcu := ReadSteamPathFromRoot(HKCU);
  RawHklm := ReadSteamPathFromRoot(HKLM);
  SteamFound := ReadSteamPath();
  SteamRunning := IsSteamRunning();
  DiagPath := GetTempDir() + 'steamtools-iss-diag.txt';
  SaveStringToFile(
    DiagPath,
    'RawHKCU=[' + RawHkcu + '] RawHKLM=[' + RawHklm +
    '] SteamFound=[' + SteamFound + '] GetSteamDir=[' + GetSteamDir('') +
    '] SteamRunning=' + IntToStr(Ord(SteamRunning)),
    False);

  if SteamFound = '' then
  begin
    // 分三种失败形态, 文案直接可操作.
    if (RawHkcu <> '') or (RawHklm <> '') then
    begin
      if not DirExists(RawHkcu) and not DirExists(RawHklm) then
        MsgBox(
          '注册表里的 Steam 路径已失效 (可能已卸载):' + #13#10 +
          '  HKCU: ' + RawHkcu + #13#10 +
          '  HKLM: ' + RawHklm + #13#10#13#10 +
          '请重新安装 Steam 后再运行本安装器。',
          mbError, MB_OK)
      else
        MsgBox(
          '找到疑似 Steam 目录, 但其中没有 steam.exe:' + #13#10 +
          '  HKCU: ' + RawHkcu + #13#10 +
          '  HKLM: ' + RawHklm + #13#10#13#10 +
          '请修复 / 重装 Steam 后再运行本安装器。SteamTools 必须安装到 Steam 根目录。',
          mbError, MB_OK);
    end
    else
      MsgBox(
        '未检测到 Steam。' + #13#10#13#10 +
        'SteamTools 需要安装到 Steam 根目录 (与 steam.exe 同级), ' +
        '请先安装并至少运行一次 Steam, 再运行本安装器。',
        mbError, MB_OK);
    Exit;
  end;

  // 安装前确认 steam.exe 已退出, 否则 DLL 被锁, 复制会失败.
  if not ConfirmSteamNotRunning(False) then
    Exit;
  Result := True;
end;

function InitializeUninstall(): Boolean;
begin
  Result := ConfirmSteamNotRunning(True);
end;

// 装完逐个核对 3 个 DLL 是否真的替换成了安装包里的版本; 被占用时明确提示.
function VerifyBundledFile(const FileName: string): Boolean;
var
  Installed, Bundled: string;
  InstalledSize, BundledSize: Int64;
begin
  Installed := ExpandConstant('{app}\') + FileName;
  ExtractTemporaryFile(FileName);
  Bundled := ExpandConstant('{tmp}\') + FileName;
  InstalledSize := GetFileSize(Installed);
  BundledSize := GetFileSize(Bundled);
  Result := (InstalledSize >= 0) and (BundledSize >= 0) and (InstalledSize = BundledSize);
  if not Result then
    MsgBox(
      FileName + ' 未能立即替换成功 (可能被占用):' + #13#10 +
      '  目标: ' + Installed + #13#10 +
      '  已安装大小: ' + IntToStr(InstalledSize) + #13#10 +
      '  期望大小: ' + IntToStr(BundledSize) + #13#10#13#10 +
      '请完全退出 Steam 后重新运行安装器; 若安装器提示重启, 请重启后再启动 Steam。',
      mbError, MB_OK);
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
