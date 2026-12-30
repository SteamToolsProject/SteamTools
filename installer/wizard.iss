// 安装引擎负责翻页、校验和键盘操作. 这里只调整控件的位置与内容.
const
  Night = $2C1B17;
  Field = $44302A;
  TextMain = $FFFAF8;
  TextSoft = $DECAC6;
  Sunrise = $7EBBFF;
  Danger = $9292FF;

var
  Heading, Description, Note: TNewStaticText;
  ReviewPath, ResultPath: TNewEdit;
  ActionFace, BrowseFace, BackFace, CancelFace: TPanel;
  BlockReason: String;

procedure Place(Control: TControl; X, Y, W, H: Integer);
begin
  Control.SetBounds(ScaleX(X), ScaleX(Y), ScaleX(X + W) - ScaleX(X),
    ScaleX(Y + H) - ScaleX(Y));
end;

procedure SetType(F: TFont; Size: Integer; Ink: TColor; Bold: Boolean);
begin
  F.Name := Ui('Microsoft YaHei UI', 'Segoe UI');
  F.Height := -ScaleX(Size);
  F.Color := Ink;
  if Bold then F.Style := [fsBold] else F.Style := [];
end;

function TextLine(Parent: TWinControl; X, Y, W, H, Size: Integer; Ink: TColor): TNewStaticText;
begin
  Result := TNewStaticText.Create(WizardForm);
  Result.Parent := Parent;
  Result.StyleElements := [];
  Result.AutoSize := False;
  Result.WordWrap := True;
  Result.ShowAccelChar := False;
  Result.Color := Night;
  SetType(Result.Font, Size, Ink, False);
  Place(Result, X, Y, W, H);
end;

// 只给按钮加一层配色. 禁用面板的命中测试, 鼠标和键盘仍由原按钮处理.
function StyleButton(Button: TNewButton; X, Y, W: Integer; Primary: Boolean): TPanel;
begin
  Button.Anchors := [akTop, akLeft];
  Button.Cursor := crHand;
  SetType(Button.Font, 15, TextMain, False);
  Place(Button, X, Y, W, 40);
  Result := TPanel.Create(WizardForm);
  Result.Parent := Button;
  Result.Enabled := False;
  Result.StyleElements := [];
  Result.ParentBackground := False;
  Result.BevelOuter := bvNone;
  if Primary then
  begin
    Result.Color := Sunrise;
    SetType(Result.Font, 15, Night, True);
  end
  else
  begin
    Result.Color := Field;
    SetType(Result.Font, 15, TextMain, False);
  end;
  Place(Result, 2, 2, W - 4, 36);
end;

function Rect(L, T, R, B: Integer): TRect;
begin
  Result.Left := L;
  Result.Top := T;
  Result.Right := R;
  Result.Bottom := B;
end;

procedure DrawFolder(Parent: TWinControl);
var Icon: TBitmapImage;
begin
  Icon := TBitmapImage.Create(WizardForm);
  Icon.Parent := Parent;
  Icon.AutoSize := False;
  Icon.Stretch := True;
  Place(Icon, 14, 10, 24, 24);
  Icon.Bitmap.Width := 24;
  Icon.Bitmap.Height := 24;
  with Icon.Bitmap.Canvas do
  begin
    Brush.Color := Field;
    FillRect(Rect(0, 0, 24, 24));
    Brush.Color := $4B80CB;
    FillRect(Rect(0, 6, 22, 20));
    FillRect(Rect(2, 4, 10, 6));
    Brush.Color := $C3EBFF;
    FillRect(Rect(4, 8, 20, 12));
    Brush.Color := Sunrise;
    FillRect(Rect(2, 10, 24, 20));
    FillRect(Rect(0, 14, 22, 22));
  end;
end;

// 复用目录编辑框, 保留路径自动补全. 另外两页的路径可横向滚动和复制.
procedure PathField(Page: TNewNotebookPage; Edit: TNewEdit; W: Integer);
var Row: TPanel;
begin
  Row := TPanel.Create(WizardForm);
  Row.Parent := Page;
  Row.StyleElements := [];
  Row.ParentBackground := False;
  Row.BevelOuter := bvNone;
  Row.Color := Field;
  Place(Row, 0, 0, W, 44);
  DrawFolder(Row);
  Edit.Parent := Row;
  Edit.StyleElements := [];
  Edit.BorderStyle := bsNone;
  Edit.AutoSize := False;
  Edit.Color := Field;
  Edit.AutoSelect := False;
  SetType(Edit.Font, 16, TextMain, False);
  Place(Edit, 52, 11, W - 66, 24);
end;

function ReadOnlyPath(Page: TNewNotebookPage): TNewEdit;
begin
  Result := TNewEdit.Create(WizardForm);
  Result.ReadOnly := True;
  PathField(Page, Result, 640);
end;

procedure SetSurface(Page: TNewNotebookPage);
begin
  Page.StyleElements := [];
  Page.ParentBackground := False;
  Page.Color := Night;
end;

procedure BuildLayout;
var VersionText: TNewStaticText;
begin
  with WizardForm do
  begin
    Caption := Ui('SteamTools 安装程序', 'SteamTools Setup');
    ClientWidth := ScaleX(720);
    ClientHeight := ScaleX(482);
    StyleElements := [seBorder];
    Color := Night;
    MainPanel.Hide;
    Bevel.Hide;
    Bevel1.Hide;
    WizardSmallBitmapImage.Parent := WizardForm;
    WizardSmallBitmapImage.AutoSize := False;
    WizardSmallBitmapImage.Stretch := True;
    WizardSmallBitmapImage.Anchors := [akTop, akLeft];
    Place(WizardSmallBitmapImage, 0, 0, 720, 204);
    WizardSmallBitmapImage.Show;

    Heading := TextLine(WizardForm, 40, 215, 640, 36, 24, TextMain);
    Heading.Font.Style := [fsBold];
    Description := TextLine(WizardForm, 40, 258, 640, 44, 15, TextSoft);
    Note := TextLine(WizardForm, 40, 358, 640, 46, 14, TextSoft);
    VersionText := TextLine(WizardForm, 40, 423, 210, 25, 14, TextSoft);
    VersionText.Caption := 'v{#VERSION}';

    // 完成页在外层容器, 目录和预览页在内层. 顶图和页脚共用.
    OuterNotebook.Anchors := [akTop, akLeft];
    InnerNotebook.Anchors := [akTop, akLeft];
    Place(OuterNotebook, 40, 300, 640, 46);
    Place(InnerNotebook, 0, 0, 640, 46);
    SetSurface(InnerPage);
    SetSurface(SelectDirPage);
    SetSurface(ReadyPage);
    SetSurface(InstallingPage);
    SetSurface(FinishedPage);
    SelectDirBitmapImage.Hide;
    SelectDirLabel.Hide;
    SelectDirBrowseLabel.Hide;
    DiskSpaceLabel.Hide;
    PathField(SelectDirPage, DirEdit, 528);
    BrowseFace := StyleButton(DirBrowseButton, 540, 2, 100, False);
    DirBrowseButton.Caption := Ui('浏览…', 'Browse…');
    ReadyLabel.Hide;
    ReviewPath := ReadOnlyPath(ReadyPage);
    WizardBitmapImage2.Hide;
    FinishedHeadingLabel.Hide;
    FinishedLabel.Hide;
    ResultPath := ReadOnlyPath(FinishedPage);
    BackFace := StyleButton(BackButton, 434, 414, 94, False);
    ActionFace := StyleButton(NextButton, 540, 414, 140, True);
    CancelFace := StyleButton(CancelButton, 328, 414, 94, False);
  end;
end;

procedure ShowPreparation;
begin
  with WizardForm do
  begin
    if BlockReason <> '' then
    begin
      Heading.Caption := Ui('暂时无法安装', 'Installation paused');
      Description.Caption := BlockReason;
      Description.Font.Color := Sunrise;
      Note.Caption := Ui('处理后，点击「返回」重新确认安装目录。',
        'Once resolved, go back and review your Steam folder.');
      OuterNotebook.Hide;
      if not NextButton.Enabled then
      begin
        NextButton.Hide;
        BackButton.Left := ScaleX(586);
        CancelButton.Left := ScaleX(480);
      end;
    end
    else
    begin
      // 重启管理器和系统错误需要完整的文件列表及单选项.
      WizardSmallBitmapImage.Hide;
      Heading.Hide;
      Description.Hide;
      Note.Hide;
      Place(OuterNotebook, 40, 36, 640, 350);
      InnerNotebook.SetBounds(0, 0, OuterNotebook.Width, OuterNotebook.Height);
      Place(PreparingErrorBitmapImage, 0, 4, 36, 36);
      Place(PreparingLabel, 54, 0, 586, 88);
      Place(PreparingMemo, 54, 92, 586, 154);
      Place(PreparingYesRadio, 54, 256, 586, 40);
      Place(PreparingNoRadio, 54, 300, 586, 40);
    end;
  end;
end;

procedure ShowPage(ID: Integer);
begin
  with WizardForm do
  begin
    Note.Caption := '';
    Note.Font.Color := TextSoft;
    Heading.Font.Color := TextMain;
    Description.Font.Color := TextSoft;
    CancelButton.Caption := Ui('取消', 'Cancel');
    BackButton.Caption := Ui('返回', 'Back');
    BackButton.Left := ScaleX(434);
    if BackButton.Visible then CancelButton.Left := ScaleX(328)
    else CancelButton.Left := ScaleX(434);
    Description.Show;
    Note.Visible := ID <> wpInstalling;
    WizardSmallBitmapImage.Show;
    Heading.Show;
    OuterNotebook.Show;
    if ID = wpInstalling then Place(OuterNotebook, 40, 300, 640, 102)
    else Place(OuterNotebook, 40, 300, 640, 46);
    InnerNotebook.SetBounds(0, 0, OuterNotebook.Width, OuterNotebook.Height);
    case ID of
      wpSelectDir:
        begin
          Heading.Caption := Ui('选择 Steam 目录', 'Choose your Steam folder');
          if MultipleRoots then
            Description.Caption := Ui('找到了多个 Steam 目录，请选择平时启动 Steam 的那一个。',
              'Several Steam folders found. Choose the one you normally use.')
          else if SteamFound = '' then
            Description.Caption := Ui('没有自动找到 Steam，请选择包含 steam.exe 的文件夹。',
              'Steam was not found. Select the folder containing steam.exe.')
          else
            Description.Caption := Ui('请确认这是你平时启动 Steam 的目录。',
              'Check that this is the folder you normally use to start Steam.');
          Note.Caption := Ui('安装前，请右键点击托盘里的 Steam 图标，选择「退出 Steam」。',
            'Before installing, right-click Steam in the system tray and select Exit Steam.');
          NextButton.Caption := Ui('下一步', 'Continue');
        end;
      wpReady:
        begin
          BlockReason := '';
          ReadyMemo.Hide;
          ReviewPath.Text := ReviewedDir;
          ReviewPath.SelStart := 0;
          if ReviewedFiles <> '' then
          begin
            Heading.Caption := Ui('将替换同名文件', 'Replace existing files?');
            Description.Caption := Ui('这些文件可能来自旧版或其他工具。若不确定来源，请返回检查目录。',
              'These files may belong to another tool. If unsure, go back and check the folder.');
            Note.Caption := ReviewedFiles;
            Note.Font.Color := Sunrise;
            NextButton.Caption := Ui('替换并安装', 'Replace files');
          end
          else
          begin
            Heading.Caption := Ui('确认安装', 'Ready to install');
            Description.Caption := Ui('SteamTools 将安装到以下目录。', 'SteamTools will be installed here.');
            Note.Caption := Ui('没有需要替换的同名核心文件。', 'No existing core files to replace.');
            NextButton.Caption := Ui('安装', 'Install');
          end;
        end;
      wpPreparing: ShowPreparation;
      wpInstalling:
        begin
          Heading.Caption := Ui('正在安装 SteamTools', 'Installing SteamTools');
          Description.Caption := Ui('正在写入并校验文件，请稍候。', 'Copying and verifying files…');
          Place(ProgressGauge, 0, 4, 640, 12);
          Place(StatusLabel, 0, 32, 640, 24);
          Place(FilenameLabel, 0, 58, 640, 24);
        end;
      wpFinished:
        begin
          ResultPath.Text := ReviewedDir;
          ResultPath.SelStart := 0;
          NextButton.Caption := Ui('关闭', 'Close');
          if FailedFiles <> '' then
          begin
            Heading.Caption := Ui('文件校验失败', 'Verification failed');
            Heading.Font.Color := Danger;
            Description.Caption := Ui('请退出 Steam，检查下列文件是否缺失或被占用，然后重新安装。',
              'Exit Steam, check for missing or locked files, then reinstall.');
            Note.Font.Color := Danger;
            Note.Caption := FailedFiles;
          end
          else
          begin
            Heading.Caption := Ui('安装完成', 'Installation complete');
            Description.Caption := Ui('三个核心文件均已通过校验。', 'All three core files passed verification.');
            Note.Caption := Ui('启动 Steam 后，请检查菜单中是否出现 SteamTools。',
              'Start Steam and check that SteamTools appears in the menu.');
          end;
          if YesRadio.Visible then
          begin
            ResultPath.Parent.Hide;
            Note.Hide;
            Description.Caption := Ui('需要重新启动电脑。请选择何时重启。',
              'A restart is required. Choose when to restart.');
            Place(OuterNotebook, 40, 300, 640, 98);
            Place(YesRadio, 0, 0, 640, 44);
            Place(NoRadio, 0, 48, 640, 44);
            NextButton.Caption := Ui('完成', 'Finish');
          end;
        end;
    end;
    ActionFace.Visible := (ID = wpSelectDir) or (ID = wpReady) or (ID = wpFinished);
    CancelFace.Visible := CancelButton.Enabled;
    BackFace.Visible := BackButton.Enabled;
    ActionFace.Caption := NextButton.Caption;
    BackFace.Caption := BackButton.Caption;
    CancelFace.Caption := CancelButton.Caption;
    BrowseFace.Caption := DirBrowseButton.Caption;
  end;
end;
