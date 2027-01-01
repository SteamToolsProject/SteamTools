// 与 stt-update 的顺序一致. 前三行是主文件, 后三行是对应的备份.
const
  ReceiptName = 'steamtools\installed.sha256';
  PausedSuffix = '.stt-paused';

var
  LegacyReleases, ApprovedBackups: TArrayOfString;
  LegacyVersion: string;
  UpdateGuard: THandle;
  PauseMask: Integer;
  CanManage: Boolean;
  ManagementReceipt, PauseIssue: string;
  OstVersions, OstHosts, OstFirst, OstSecond: TArrayOfString;
  OstVersion: string;

// 上游正式版清单依次记录标签、压缩包、主文件和两个共享文件的 SHA-256.
// 编译进安装器和卸载器, 不从目标目录读取. 旧版缺少第二个文件时用减号.
procedure AddOstRow(const Row: string);
var Fields: TArrayOfString;
    N, I, Sep: Integer;
    Tail: string;
begin
  if Row = '' then Exit;
  SetArrayLength(Fields, 5);
  Tail := Row + ' ';
  for I := 0 to 4 do
  begin
    Sep := Pos(' ', Tail);
    if Sep < 2 then RaiseException('Invalid OST release list');
    Fields[I] := Copy(Tail, 1, Sep - 1);
    Delete(Tail, 1, Sep);
  end;
  if Tail <> '' then RaiseException('Invalid OST release list');
  N := GetArrayLength(OstVersions);
  SetArrayLength(OstVersions, N + 1);
  SetArrayLength(OstHosts, N + 1);
  SetArrayLength(OstFirst, N + 1);
  SetArrayLength(OstSecond, N + 1);
  OstVersions[N] := Fields[0];
  OstHosts[N] := Fields[2];
  OstFirst[N] := Fields[3];
  OstSecond[N] := Fields[4];
end;

procedure LoadOstList;
begin
  if GetArrayLength(OstVersions) > 0 then Exit;
#define OstFile FileOpen(AddBackslash(SourcePath) + "ost-releases.txt")
#sub ReadOstRow
  AddOstRow('{#FileRead(OstFile)}');
#endsub
#define OstIndex 0
#for {OstIndex = 0; !FileEof(OstFile) && OstIndex < 512; OstIndex++} ReadOstRow
#expr FileClose(OstFile)
  if GetArrayLength(OstVersions) = 0 then RaiseException('Empty OST release list');
end;

function IsOstFile(const Hash: string): Boolean;
var I: Integer;
begin
  Result := False;
  if Length(Hash) <> 64 then Exit;
  for I := 0 to GetArrayLength(OstVersions) - 1 do
    if (CompareText(Hash, OstFirst[I]) = 0) or (CompareText(Hash, OstSecond[I]) = 0)
      or (CompareText(Hash, OstHosts[I]) = 0) then
    begin
      Result := True;
      Exit;
    end;
end;

function MatchOst(const Host, First, Second: string): string;
var I: Integer;
begin
  Result := '';
  for I := 0 to GetArrayLength(OstVersions) - 1 do
    if (CompareText(Host, OstHosts[I]) = 0) and (CompareText(First, OstFirst[I]) = 0)
      and (CompareText(Second, OstSecond[I]) = 0) then
    begin
      Result := OstVersions[I];
      Exit;
    end;
end;

function OpenFileHandle(Path: string; Access, Share: LongWord; Security: THandle;
  Disposition, Flags: LongWord; Template: THandle): THandle;
  external 'CreateFileW@kernel32.dll stdcall';
function CloseFileHandle(Handle: THandle): Boolean;
  external 'CloseHandle@kernel32.dll stdcall';
function ReadAttributes(Path: string): LongWord;
  external 'GetFileAttributesW@kernel32.dll stdcall';
function ReplaceReceipt(Temp, Path: string; Flags: LongWord): Boolean;
  external 'MoveFileExW@kernel32.dll stdcall';
function NewReceiptTemp(Dir, Prefix: string; Unique: LongWord; Path: string): LongWord;
  external 'GetTempFileNameW@kernel32.dll stdcall';

procedure ReleaseUpdateGuard;
begin
  if UpdateGuard <> 0 then CloseFileHandle(UpdateGuard);
  UpdateGuard := 0;
end;

function AcquireUpdateGuard(const Base: string): string;
var Path: string;
begin
  ReleaseUpdateGuard;
  Result := Ui('无法锁定安装目录，请检查写入权限。', 'Cannot lock the folder. Check write access.');
  if not ForceDirectories(Base + 'steamtools') then Exit;
  Path := Base + 'steamtools\update.lock';
  // 与更新器共用 CREATE_NEW 和 FILE_FLAG_DELETE_ON_CLOSE. 进程退出时自动释放.
  UpdateGuard := OpenFileHandle(Path, $40000000, 0, 0, 1, $04000000, 0);
  if UpdateGuard = THandle(-1) then
  begin
    UpdateGuard := 0;
    if FileExists(Path) then
      Result := Ui('安装、卸载或更新正在进行，请稍后重试。',
        'Setup, uninstall or update in progress. Try again later.');
    Exit;
  end;
  Result := '';
end;

// 原子替换和卸载都需要删除权限. 变更前检查只读、链接和共享锁.
function CanRemoveFile(const Path: string): Boolean;
var Attributes, LastError: LongWord;
    Handle: THandle;
begin
  Result := False;
  Attributes := ReadAttributes(Path);
  if Attributes = $FFFFFFFF then
  begin
    LastError := DLLGetLastError;
    Result := (LastError = 2) or (LastError = 3);
    Exit;
  end;
  if (Attributes and $411) <> 0 then Exit;
  Handle := OpenFileHandle(Path, $00010000, 7, 0, 3, 0, 0);
  if Handle = THandle(-1) then Exit;
  CloseFileHandle(Handle);
  Result := True;
end;

procedure DeinitializeSetup;
begin
  ReleaseUpdateGuard;
end;

procedure DeinitializeUninstall;
begin
  ReleaseUpdateGuard;
end;

function CoreName(Index: Integer): string;
begin
  case Index mod 3 of
    0: Result := 'stbase.dll';
    1: Result := 'dwmapi.dll';
    2: Result := 'xinput1_4.dll';
  end;
  if Index >= 3 then Result := Result + '.old';
end;

function PackageHash(Index: Integer): string;
begin
  case Index of
    0: Result := '{#GetSHA256OfFile("..\target\release\stbase.dll")}';
    1: Result := '{#GetSHA256OfFile("..\target\release\dwmapi.dll")}';
    2: Result := '{#GetSHA256OfFile("..\target\release\xinput1_4.dll")}';
  else
    Result := '-';
  end;
end;

function FileDigest(const Path: string): string;
var Attributes, LastError: LongWord;
begin
  Result := '!';
  Attributes := ReadAttributes(Path);
  if Attributes = $FFFFFFFF then
  begin
    LastError := DLLGetLastError;
    if (LastError = 2) or (LastError = 3) then Result := '-';
    Exit;
  end;
  if (Attributes and $410) <> 0 then Exit;
  try
    Result := GetSHA256OfFile(Path);
  except
    Log('Could not verify ' + ExtractFileName(Path));
  end;
end;

function ReadReceipt(const Base: string; var Hashes: TArrayOfString): Boolean;
var I, J: Integer;
begin
  Result := False;
  if not LoadStringsFromFile(Base + ReceiptName, Hashes) then Exit;
  if GetArrayLength(Hashes) <> 6 then Exit;
  for I := 0 to 5 do
  begin
    if (I < 3) or (Hashes[I] <> '-') then
    begin
      if Length(Hashes[I]) <> 64 then Exit;
      for J := 1 to 64 do
        if Pos(Hashes[I][J], '0123456789abcdefABCDEF') = 0 then Exit;
    end;
  end;
  Result := True;
end;

function LoadReceipt(const Base: string; var Hashes: TArrayOfString): Boolean;
var I: Integer;
begin
  Result := ReadReceipt(Base, Hashes);
  if not Result then Exit;
  // 更新器先写入预期摘要. 若替换前中断或已回滚, 原件仍在主文件位置.
  for I := 0 to 2 do
    if (Hashes[I + 3] <> '-') and (FileDigest(Base + CoreName(I + 3)) = '-') and
      (CompareText(FileDigest(Base + CoreName(I)), Hashes[I + 3]) = 0) then
    begin
      Hashes[I] := Hashes[I + 3];
      Hashes[I + 3] := '-';
    end;
  Result := True;
end;

// 清单由安装包携带, 每行依次是版本和三个固定槽位的摘要.
function LegacyMatch(const Hashes: TArrayOfString; Slot: Integer): string;
var I, Sep: Integer;
    Row, Digests: string;
begin
  Result := '';
  for I := 0 to GetArrayLength(LegacyReleases) - 1 do
  begin
    Row := LegacyReleases[I];
    Sep := Pos(' ', Row);
    if (Sep > 1) and (Length(Row) = Sep + 3 * 64 + 2) then
    begin
      Digests := Copy(Row, Sep + 1, Length(Row));
      if Slot < 3 then
      begin
        if CompareText(Digests, Hashes[0] + ' ' + Hashes[1] + ' ' + Hashes[2]) = 0 then
          Result := Copy(Row, 1, Sep - 1);
      end
      else if CompareText(Copy(Digests, 1 + (Slot - 3) * 65, 64), Hashes[Slot]) = 0 then
        Result := Copy(Row, 1, Sep - 1);
      if Result <> '' then Exit;
    end;
  end;
end;

// 暂存文件和原位文件必须二选一. 不靠 OST 标记、文件名或用户目录里的清单认领文件.
function InspectPause(const Base: string; const Actual: TArrayOfString): string;
var Hashes, Saved: TArrayOfString;
    I: Integer;
    Hash, Name: string;
    Bundled: Boolean;
begin
  Result := '';
  PauseMask := 0;
  PauseIssue := '';
  CanManage := False;
  SetArrayLength(Saved, 3);
  for I := 1 to 2 do
  begin
    Name := CoreName(I) + PausedSuffix;
    Saved[I] := FileDigest(Base + Name);
    Result := Result + '|' + Saved[I];
    if Saved[I] <> '-' then
    begin
      PauseMask := PauseMask + I;
      if Actual[I] <> '-' then AddName(PauseIssue, CoreName(I));
    end;
  end;
  if (PauseIssue <> '') or (Length(ManagementReceipt) <> 64) then Exit;
  if not ReadReceipt(Base, Hashes) then Exit;
  Bundled := True;
  for I := 0 to 2 do
  begin
    if (Actual[I + 3] <> '-') or (Hashes[I + 3] <> '-') then Exit;
    if CompareText(PackageHash(I), Hashes[I]) <> 0 then Bundled := False;
    Hash := Actual[I];
    if (I > 0) and ((PauseMask and I) <> 0) then Hash := Saved[I];
    if CompareText(Hash, Hashes[I]) <> 0 then Exit;
  end;
  CanManage := Bundled or (LegacyMatch(Hashes, 0) <> '');
end;

function InspectFiles(const Dir: string; var Existing, Unknown: string; var HasOst: Boolean): string;
var Base, Hash, Name: string;
    Hashes, Actual: TArrayOfString;
    Recorded, Known: Boolean;
    I: Integer;
begin
  Base := AddBackslash(Dir);
  Existing := '';
  Unknown := '';
  HasOst := FileExists(Base + 'OpenSteamTool.dll') or FileExists(Base + 'opensteamtool.toml')
    or DirExists(Base + 'opensteamtool');
  Hash := FileDigest(Base + ReceiptName);
  ManagementReceipt := Hash;
  Result := IntToStr(Ord(HasOst)) + Hash;
  Recorded := LoadReceipt(Base, Hashes);
  SetArrayLength(Actual, 6);
  SetArrayLength(ApprovedBackups, 3);
  for I := 0 to 5 do Actual[I] := FileDigest(Base + CoreName(I));
  Hash := FileDigest(Base + 'OpenSteamTool.dll');
  Result := Result + '|' + Hash;
  OstVersion := MatchOst(Hash, Actual[1], Actual[2]);
  LegacyVersion := '';
  if ManagementReceipt = '-' then LegacyVersion := LegacyMatch(Actual, 0);
  for I := 0 to 5 do
  begin
    Name := CoreName(I);
    Hash := Actual[I];
    Result := Result + '|' + Hash;
    if I >= 3 then ApprovedBackups[I - 3] := '-';
    if Hash <> '-' then
    begin
      Known := CompareText(Hash, PackageHash(I)) = 0;
      if Recorded then Known := Known or (CompareText(Hash, Hashes[I]) = 0);
      if LegacyVersion <> '' then
        Known := (I < 3) or (LegacyMatch(Actual, I) <> '');
      if IsOstFile(Hash) then Known := False;
      if not Known then AddName(Unknown, Name)
      else if I < 3 then AddName(Existing, Name)
      else ApprovedBackups[I - 3] := Hash;
    end;
  end;
  Result := Result + InspectPause(Base, Actual);
  if Unknown <> '' then CanManage := False;
end;

procedure SaveReceipt(const Dir: string);
var Base, Hash, Temp: string;
    Hashes: TArrayOfString;
    I: Integer;
begin
  Base := AddBackslash(Dir);
  SetArrayLength(Hashes, 6);
  for I := 0 to 5 do
  begin
    Hash := FileDigest(Base + CoreName(I));
    Hashes[I] := PackageHash(I);
    if I >= 3 then Hashes[I] := ApprovedBackups[I - 3];
    if CompareText(Hash, Hashes[I]) <> 0 then AddName(FailedFiles, CoreName(I));
  end;
  if FailedFiles <> '' then Exit;
  SetLength(Temp, 260);
  if NewReceiptTemp(Base + 'steamtools', 'stt', 0, Temp) = 0 then
  begin
    AddName(FailedFiles, 'installed.sha256');
    Exit;
  end;
  Temp := Copy(Temp, 1, Pos(#0, Temp) - 1);
  try
    // 先完整写入同目录临时文件, 再替换原记录.
    if not SaveStringsToFile(Temp, Hashes, False) or
      not ReplaceReceipt(Temp, Base + ReceiptName, $00000009) then
      AddName(FailedFiles, 'installed.sha256');
  finally
    DeleteFile(Temp);
  end;
end;

// 暂停后原位可能已被其他软件使用. 卸载只核对暂存的副本, 不再回退到原位.
function UninstallName(I: Integer): string;
begin
  Result := CoreName(I);
  if (I >= 1) and (I <= 2) and ((PauseMask and I) <> 0) then Result := Result + PausedSuffix;
end;

function CheckUninstallFiles(const Base: string; const Hashes: TArrayOfString): string;
var I: Integer;
    Name, Hash: string;
begin
  Result := '';
  PauseMask := 0;
  for I := 1 to 2 do
  begin
    Name := CoreName(I) + PausedSuffix;
    Hash := FileDigest(Base + Name);
    if Hash <> '-' then
    begin
      if (CompareText(Hash, Hashes[I]) <> 0) or (CompareText(Hash, PackageHash(I)) <> 0) then
      begin
        Result := Name;
        Exit;
      end;
      PauseMask := PauseMask + I;
    end;
  end;
  for I := 0 to 5 do
  begin
    Name := UninstallName(I);
    Hash := FileDigest(Base + Name);
    if IsOstFile(Hash) then Continue;
    if (Hash = '!') or ((Hash <> '-') and (CompareText(Hash, Hashes[I]) = 0) and
      not CanRemoveFile(Base + Name)) then
    begin
      Result := Name;
      Exit;
    end;
  end;
end;

procedure CurUninstallStepChanged(Step: TUninstallStep);
var Base, Path, Digest: string;
    Hashes: TArrayOfString;
    I: Integer;
    Incomplete: Boolean;
begin
  if Step = usPostUninstall then
  begin
    ReleaseUpdateGuard;
    RemoveDir(ExpandConstant('{app}\steamtools'));
    Exit;
  end;
  if Step <> usUninstall then Exit;
  Base := AddBackslash(ExpandConstant('{app}'));
  if not LoadReceipt(Base, Hashes) then
  begin
    Log('No valid ownership record. Keeping core files.');
    Exit;
  end;
  Incomplete := False;
  for I := 0 to 5 do
  begin
    Path := Base + UninstallName(I);
    Digest := FileDigest(Path);
    if IsOstFile(Digest) then Continue;
    if (Digest <> '-') and (CompareText(Digest, Hashes[I]) = 0) then
    begin
      if not DeleteFile(Path) then
      begin
        Incomplete := True;
        Log('Unable to remove ' + UninstallName(I));
      end;
    end
    else if Digest <> '-' then
    begin
      if Digest = '!' then Incomplete := True;
      Log('Preserved changed file ' + UninstallName(I));
    end;
  end;
  if not Incomplete then DeleteFile(Base + ReceiptName);
end;
