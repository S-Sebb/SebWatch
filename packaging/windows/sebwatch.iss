; SebWatch's Windows installer (#191): one SebWatch-setup-<version>.exe that installs, upgrades
; and uninstalls SebWatch and the SebWatchHelper ETW service in SebChat's Picnic look, then opens
; SebWatch's setup wizard at the Common settings page.
;
; Build with Inno Setup 6:
;   ISCC /DVersion=<X.Y.Z> /DIn=<dir with sebwatch.exe, sebwatch-net.exe, setup-pictures\> packaging\windows\sebwatch.iss

#ifndef Version
  #error /DVersion=<X.Y.Z> is required
#endif
#ifndef In
  #error /DIn=<folder containing built binaries and setup-pictures> is required
#endif
#define Pictures In + "\setup-pictures"
#define Repo SourcePath + "\..\.."

#if !FileExists(In + "\sebwatch.exe")
  #error sebwatch.exe is missing from /DIn
#endif
#if !FileExists(In + "\sebwatch-net.exe")
  #error sebwatch-net.exe is missing from /DIn
#endif
#if !FileExists(Pictures + "\cloth.png")
  #error setup-pictures missing from /DIn: run packaging/windows/pictures.py first
#endif

[Setup]
AppId={{4F3A7B6E-8C2D-4E91-A5B0-9D1C6E3F2A84}
AppName=SebWatch
AppVersion={#Version}
AppVerName=SebWatch {#Version}
AppPublisher=S-Sebb
AppPublisherURL=https://github.com/S-Sebb/SebWatch
AppSupportURL=https://github.com/S-Sebb/SebWatch/issues
DefaultDirName={autopf}\SebWatch
DisableDirPage=yes
DisableProgramGroupPage=yes
DisableReadyPage=yes
; Setup copies files and installs the helper service; then SebWatch's setup wizard shows Common settings & Ready.
DisableFinishedPage=yes
DisableWelcomePage=no
PrivilegesRequired=admin
; PrepareToInstall stops running SebWatch and SebWatchHelper cleanly before replacing binaries.
CloseApplications=no
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
OutputDir=..\..\target\packages
OutputBaseFilename=SebWatch-setup-{#Version}
SetupIconFile={#Pictures}\sebwatch.ico
UninstallDisplayIcon={app}\sebwatch.ico
UninstallDisplayName=SebWatch
SolidCompression=yes
ShowLanguageDialog=yes
LanguageDetectionMethod=uilanguage
; SebChat/Picnic look: checkered picnic cloth behind every page, cream card with SebWatch icon.
WizardStyle=modern hidebevels
WizardBackColor=#FBE9D6
WizardBackImageFile={#Pictures}\cloth.png
WizardImageFile={#Pictures}\welcome-1.png,{#Pictures}\welcome-2.png
WizardSmallImageFile={#Pictures}\small-1.png,{#Pictures}\small-2.png

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"
Name: "zh"; MessagesFile: "ChineseSimplified.isl"

[Messages]
en.WelcomeLabel1=Hi! Let's set up SebWatch
zh.WelcomeLabel1=你好！来安装 SebWatch 吧
en.WelcomeLabel2=See what each app uses — RAM, CPU, GPU, disk, and network — with the parts adding up to the totals.%n%nThis installs SebWatch and the SebWatch Helper service for per-app disk and network activity, then opens quick common settings.%n%nAlready have SebWatch? This updates it and keeps all your settings.
zh.WelcomeLabel2=一目了然地查看每个应用占用的内存、CPU、GPU、磁盘与网络，各项之和精确等于系统总量。%n%n这将安装 SebWatch 及用于按应用统计磁盘和网络活动的 SebWatch Helper 服务，随后打开常用设置向导。%n%n已经装过 SebWatch？这次会直接更新它，并保留你的全部设置。
en.WizardSelectTasks=Shortcuts
zh.WizardSelectTasks=快捷方式
en.SelectTasksDesc=Pick where you'd like SebWatch shortcuts.
zh.SelectTasksDesc=选择需要创建的快捷方式。
en.SelectTasksLabel2=Click Install when you're ready.
zh.SelectTasksLabel2=准备好了就点击“安装”。
en.WizardInstalling=Setting up SebWatch
zh.WizardInstalling=正在安装 SebWatch
en.InstallingLabel=Installing SebWatch and starting its helper service. Your settings stay.
zh.InstallingLabel=正在安装 SebWatch 并启动助手服务。你的设置会保留。
ClickFinish=
en.ConfirmUninstall=Remove SebWatch from this PC?%n%nThis removes SebWatch and the SebWatch Helper service.
zh.ConfirmUninstall=要从这台电脑上移除 SebWatch 吗？%n%n这将移除 SebWatch 和 SebWatch Helper 服务。
en.UninstalledAll=SebWatch was removed from this PC.
zh.UninstalledAll=SebWatch 已从此电脑移除。
en.WizardUninstalling=Removing SebWatch
zh.WizardUninstalling=正在移除 SebWatch
en.UninstallStatusLabel=Bye for now! Removing SebWatch and its helper service.
zh.UninstallStatusLabel=下次见！正在移除 SebWatch 及其助手服务。

[CustomMessages]
en.Shortcuts=Shortcuts
zh.Shortcuts=快捷方式
en.Desktop=SebWatch on the desktop
zh.Desktop=在桌面上创建 SebWatch 快捷方式
en.StartingHelper=Starting SebWatch Helper service...
zh.StartingHelper=正在启动 SebWatch Helper 服务…
en.RemovingHelper=Stopping and removing SebWatch Helper service...
zh.RemovingHelper=正在停止并移除 SebWatch Helper 服务…
en.HelperFailed=SebWatch was installed, but the SebWatch Helper service could not be configured or started (code %1).%n%nRunning Setup again usually fixes it.
zh.HelperFailed=SebWatch 已安装，但未能配置或启动 SebWatch Helper 服务（代码 %1）。%n%n再运行一次安装程序通常可以解决。

[Tasks]
Name: "desktopicon"; Description: "{cm:Desktop}"; GroupDescription: "{cm:Shortcuts}"; Flags: unchecked

[Files]
Source: "{#In}\sebwatch.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#In}\sebwatch-net.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Repo}\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Pictures}\sebwatch.ico"; DestDir: "{app}"; Flags: ignoreversion
; The uninstaller's look: it runs from {app}, without Setup's own files.
Source: "{#Pictures}\cloth.png"; DestDir: "{app}\look"; Flags: ignoreversion
Source: "{#Pictures}\small-1.png"; DestDir: "{app}\look"; Flags: ignoreversion
Source: "{#Pictures}\small-2.png"; DestDir: "{app}\look"; Flags: ignoreversion
Source: "{#Repo}\crates\app\fonts\Jersey10-Regular.ttf"; DestDir: "{app}\look"; Flags: ignoreversion
Source: "{#Repo}\crates\app\fonts\Nunito-Bold.ttf"; DestDir: "{app}\look"; Flags: ignoreversion
Source: "{#Repo}\crates\app\fonts\OFL-Jersey10.txt"; DestDir: "{app}\look"; Flags: ignoreversion
Source: "{#Repo}\crates\app\fonts\OFL-Nunito.txt"; DestDir: "{app}\look"; Flags: ignoreversion
; Setup's own fonts, unpacked to {tmp} only while Setup runs.
Source: "{#Repo}\crates\app\fonts\Jersey10-Regular.ttf"; Flags: dontcopy
Source: "{#Repo}\crates\app\fonts\Nunito-Bold.ttf"; Flags: dontcopy

[Icons]
Name: "{autoprograms}\SebWatch"; Filename: "{app}\sebwatch.exe"; WorkingDir: "{app}"; IconFilename: "{app}\sebwatch.ico"
Name: "{autodesktop}\SebWatch"; Filename: "{app}\sebwatch.exe"; WorkingDir: "{app}"; IconFilename: "{app}\sebwatch.ico"; Tasks: desktopicon

[Registry]
; Self-update detects installed copies via HKLM\Software\SebWatch\InstallDir.
Root: HKLM; Subkey: "Software\SebWatch"; ValueType: string; ValueName: "InstallDir"; ValueData: "{app}"; Flags: uninsdeletekey

[Run]
; Launch the setup wizard at Common settings as the user who started Setup (skipped on silent / self-update runs).
Filename: "{app}\sebwatch.exe"; Parameters: "--setup-after-install --lang {language}{code:UpgradeFlag}"; Flags: nowait runasoriginaluser; Check: UserWizard

[Code]
const
  Ink = $222F4A;    // SebChat ink #4A2F22 as TColor ($BBGGRR)
  Berry = $5F44B8;  // SebWatch SebChat accent #B8445F as TColor ($BBGGRR)
  FR_PRIVATE = $10;

var
  FailCode: Integer;
  WasInstalled: Boolean;

function AddFontResourceEx(Name: String; Flags: Cardinal; Reserved: Cardinal): Integer;
  external 'AddFontResourceExW@gdi32.dll stdcall';
function RemoveFontResourceEx(Name: String; Flags: Cardinal; Reserved: Cardinal): Integer;
  external 'RemoveFontResourceExW@gdi32.dll stdcall';

function Silent: Boolean;
begin
  if IsUninstaller then
    Result := UninstallSilent
  else
    Result := WizardSilent;
end;

procedure Tell(Text: String; Typ: TMsgBoxType);
begin
  Log(Text);
  if not Silent then
    MsgBox(Text, Typ, MB_OK);
end;

// /NOUSERSTEPS: passed by SebWatch's in-app self-update so Setup installs silently without opening the wizard.
function NoUserSteps: Boolean;
var
  I: Integer;
begin
  Result := False;
  for I := 1 to ParamCount do
    if CompareText(ParamStr(I), '/NOUSERSTEPS') = 0 then
      Result := True;
end;

procedure Restyle(C: TNewStaticText; FontName: String; Size: Integer; Colour: TColor);
begin
  C.StyleElements := C.StyleElements - [seFont];
  if FontName <> '' then
    C.Font.Name := FontName;
  if Size > 0 then
    C.Font.Size := Size;
  C.Font.Color := Colour;
end;

procedure Heading(C: TNewStaticText; Size: Integer);
begin
  if ActiveLanguage = 'en' then
    Restyle(C, 'Jersey 10', Size, Berry)
  else
  begin
    Restyle(C, 'Microsoft YaHei UI', Size * 2 div 3, Berry);
    C.Font.Style := [fsBold];
  end;
end;

procedure Body(C: TNewStaticText);
begin
  if ActiveLanguage = 'en' then
    Restyle(C, 'Nunito', 0, Ink)
  else
    Restyle(C, '', 0, Ink);
end;

procedure LoadFonts;
begin
  AddFontResourceEx(ExpandConstant('{tmp}\Jersey10-Regular.ttf'), FR_PRIVATE, 0);
  AddFontResourceEx(ExpandConstant('{tmp}\Nunito-Bold.ttf'), FR_PRIVATE, 0);
end;

procedure UnloadFonts;
begin
  RemoveFontResourceEx(ExpandConstant('{tmp}\Jersey10-Regular.ttf'), FR_PRIVATE, 0);
  RemoveFontResourceEx(ExpandConstant('{tmp}\Nunito-Bold.ttf'), FR_PRIVATE, 0);
end;

function Scale: String;
begin
  if ScaleX(100) >= 150 then Result := '2' else Result := '1';
end;

procedure InitializeWizard;
begin
  ExtractTemporaryFile('Jersey10-Regular.ttf');
  ExtractTemporaryFile('Nunito-Bold.ttf');
  LoadFonts;
  Heading(WizardForm.WelcomeLabel1, 24);
  Heading(WizardForm.PageNameLabel, 16);
  WizardForm.WelcomeLabel1.Height := ScaleY(40);
  WizardForm.WelcomeLabel2.Top := WizardForm.WelcomeLabel1.Top + ScaleY(44);
  WizardForm.PageNameLabel.Top := WizardForm.PageNameLabel.Top - ScaleY(6);
  WizardForm.PageNameLabel.Height := WizardForm.PageNameLabel.Height + ScaleY(8);
  Body(WizardForm.WelcomeLabel2);
  Body(WizardForm.PageDescriptionLabel);
  Body(WizardForm.SelectTasksLabel);
  Body(WizardForm.FilenameLabel);
  Restyle(WizardForm.StatusLabel, '', 0, Ink);
end;

function UserWizard: Boolean;
begin
  Result := not Silent and not NoUserSteps and (FailCode = 0);
end;

function UpgradeFlag(Param: String): String;
begin
  if WasInstalled then
    Result := ' --upgrade'
  else
    Result := '';
end;

function InitializeSetup: Boolean;
begin
  WasInstalled :=
    RegKeyExists(HKLM, 'SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\{4F3A7B6E-8C2D-4E91-A5B0-9D1C6E3F2A84}_is1') or
    RegKeyExists(HKLM, 'SOFTWARE\SebWatch');
  Result := True;
end;

function ShouldSkipPage(PageID: Integer): Boolean;
begin
  Result := WasInstalled and ((PageID = wpWelcome) or (PageID = wpSelectTasks));
end;

procedure CurPageChanged(CurPageID: Integer);
begin
  if CurPageID = wpSelectTasks then
    WizardForm.NextButton.Caption := SetupMessage(msgButtonInstall);
  // On an interactive upgrade, skip past the hidden Ready page straight into installing.
  if WasInstalled and not WizardSilent and (CurPageID = wpReady) then
    PostMessage(WizardForm.NextButton.Parent.Handle, $0111, 0, WizardForm.NextButton.Handle);
end;

// Stops any running SebWatch app and SebWatchHelper service before replacing or removing files.
procedure StopSebWatch;
var
  Code: Integer;
begin
  Exec('taskkill.exe', '/f /im sebwatch.exe', '', SW_HIDE, ewWaitUntilTerminated, Code);
  Log('taskkill sebwatch.exe: ' + IntToStr(Code));
  Exec('powershell.exe',
    '-NoProfile -NonInteractive -Command "' +
    '$s = Get-Service -Name ''SebWatchHelper'' -ErrorAction SilentlyContinue; ' +
    'if ($s -and $s.Status -ne ''Stopped'') { ' +
    '  Stop-Service -Name ''SebWatchHelper'' -Force -ErrorAction SilentlyContinue; ' +
    '  try { $s.WaitForStatus(''Stopped'', [TimeSpan]::FromSeconds(15)) } catch {} ' +
    '}; ' +
    'Stop-Process -Name ''sebwatch-net'' -Force -ErrorAction SilentlyContinue"',
    '', SW_HIDE, ewWaitUntilTerminated, Code);
  Log('stop SebWatchHelper: ' + IntToStr(Code));
end;

// Cleanly removes any legacy pre-0.4.0 WiX MSI install so Add/Remove Programs has only one entry.
procedure UninstallLegacyMsi;
var
  Code: Integer;
begin
  Exec('powershell.exe',
    '-NoProfile -NonInteractive -Command "' +
    '$msis = Get-ItemProperty ''HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\*'' -ErrorAction SilentlyContinue | ' +
    'Where-Object { $_.DisplayName -eq ''SebWatch'' -and $_.WindowsInstaller -eq 1 }; ' +
    'foreach ($m in $msis) { ' +
    '  $p = Start-Process -FilePath ''msiexec.exe'' -ArgumentList @(''/x'', $m.PSChildName, ''/qn'', ''/norestart'') -Wait -PassThru; ' +
    '  Write-Output (''legacy MSI uninstall '' + $m.PSChildName + '': '' + $p.ExitCode) ' +
    '}"',
    '', SW_HIDE, ewWaitUntilTerminated, Code);
  Log('legacy MSI check: ' + IntToStr(Code));
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  StopSebWatch;
  UninstallLegacyMsi;
  Result := '';
end;

// Installs (or updates) and starts the SebWatchHelper LocalSystem service with automatic restart on failure.
procedure InstallHelperService;
var
  Code: Integer;
  BinPath: String;
  Args: String;
begin
  BinPath := ExpandConstant('{app}\sebwatch-net.exe');
  Exec('sc.exe', 'query SebWatchHelper', '', SW_HIDE, ewWaitUntilTerminated, Code);
  Args := 'SebWatchHelper binPath= "\"' + BinPath + '\"" start= auto DisplayName= "SebWatch Helper"';
  if Code = 1060 then
  begin
    if not Exec('sc.exe', 'create ' + Args, '', SW_HIDE, ewWaitUntilTerminated, Code) or (Code <> 0) then
    begin
      Log('sc.exe create SebWatchHelper failed: ' + IntToStr(Code));
      FailCode := 1;
      Tell(FmtMessage(CustomMessage('HelperFailed'), [IntToStr(Code)]), mbError);
      Exit;
    end;
  end
  else
  begin
    if not Exec('sc.exe', 'config ' + Args, '', SW_HIDE, ewWaitUntilTerminated, Code) or (Code <> 0) then
    begin
      Log('sc.exe config SebWatchHelper failed: ' + IntToStr(Code));
      FailCode := 1;
      Tell(FmtMessage(CustomMessage('HelperFailed'), [IntToStr(Code)]), mbError);
      Exit;
    end;
  end;

  Exec('sc.exe', 'description SebWatchHelper "Collects per-app disk and network activity for SebWatch."', '', SW_HIDE, ewWaitUntilTerminated, Code);
  Exec('sc.exe', 'failure SebWatchHelper reset= 86400 actions= restart/10000/restart/10000/restart/10000', '', SW_HIDE, ewWaitUntilTerminated, Code);

  // 1056 (ERROR_SERVICE_ALREADY_RUNNING) is fine if the service was already up.
  if not Exec('sc.exe', 'start SebWatchHelper', '', SW_HIDE, ewWaitUntilTerminated, Code) or ((Code <> 0) and (Code <> 1056)) then
  begin
    Log('sc.exe start SebWatchHelper failed: ' + IntToStr(Code));
    FailCode := 1;
    Tell(FmtMessage(CustomMessage('HelperFailed'), [IntToStr(Code)]), mbError);
    Exit;
  end;

  if not Exec('powershell.exe',
    '-NoProfile -NonInteractive -Command "$s = Get-Service -Name ''SebWatchHelper'' -ErrorAction Stop; $s.WaitForStatus(''Running'', [TimeSpan]::FromSeconds(15))"',
    '', SW_HIDE, ewWaitUntilTerminated, Code) or (Code <> 0) then
  begin
    Log('SebWatchHelper did not reach Running: ' + IntToStr(Code));
    FailCode := 1;
    Tell(FmtMessage(CustomMessage('HelperFailed'), [IntToStr(Code)]), mbError);
  end;
end;

procedure RemoveHelperService;
var
  Code: Integer;
begin
  Exec('powershell.exe',
    '-NoProfile -NonInteractive -Command "' +
    '$s = Get-Service -Name ''SebWatchHelper'' -ErrorAction SilentlyContinue; ' +
    'if ($s) { ' +
    '  if ($s.Status -ne ''Stopped'') { ' +
    '    Stop-Service -Name ''SebWatchHelper'' -Force -ErrorAction SilentlyContinue; ' +
    '    try { $s.WaitForStatus(''Stopped'', [TimeSpan]::FromSeconds(15)) } catch {} ' +
    '  }; ' +
    '  & sc.exe delete SebWatchHelper | Out-Null; ' +
    '  $end = (Get-Date).AddSeconds(10); ' +
    '  while ((Get-Date) -lt $end) { ' +
    '    & sc.exe query SebWatchHelper | Out-Null; ' +
    '    if ($LASTEXITCODE -eq 1060) { break }; ' +
    '    Start-Sleep -Milliseconds 250 ' +
    '  } ' +
    '}; ' +
    'Stop-Process -Name ''sebwatch-net'' -Force -ErrorAction SilentlyContinue"',
    '', SW_HIDE, ewWaitUntilTerminated, Code);
  Log('RemoveHelperService: ' + IntToStr(Code));
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep <> ssPostInstall then
    Exit;
  WizardForm.StatusLabel.Caption := CustomMessage('StartingHelper');
  InstallHelperService;
end;

function GetCustomSetupExitCode: Integer;
begin
  Result := FailCode;
end;

procedure DeinitializeSetup;
begin
  UnloadFonts;
end;

procedure InitializeUninstallProgressForm;
var
  Look: String;
  Cloth: TBitmapImage;
begin
  Look := ExpandConstant('{app}\look');
  if FileExists(Look + '\small-' + Scale + '.png') then
    UninstallProgressForm.WizardSmallBitmapImage.PngImage.LoadFromFile(Look + '\small-' + Scale + '.png');
  if FileExists(Look + '\cloth.png') then
  begin
    Cloth := TBitmapImage.Create(UninstallProgressForm);
    Cloth.PngImage.LoadFromFile(Look + '\cloth.png');
    WizardSetBackImage([Cloth.PngImage], True, True, 255);
  end;
  if FileExists(Look + '\Jersey10-Regular.ttf') then
    FileCopy(Look + '\Jersey10-Regular.ttf', ExpandConstant('{tmp}\Jersey10-Regular.ttf'), False);
  if FileExists(Look + '\Nunito-Bold.ttf') then
    FileCopy(Look + '\Nunito-Bold.ttf', ExpandConstant('{tmp}\Nunito-Bold.ttf'), False);
  LoadFonts;
  Heading(UninstallProgressForm.PageNameLabel, 16);
  UninstallProgressForm.PageNameLabel.Top := UninstallProgressForm.PageNameLabel.Top - ScaleY(6);
  UninstallProgressForm.PageNameLabel.Height := UninstallProgressForm.PageNameLabel.Height + ScaleY(8);
  Body(UninstallProgressForm.PageDescriptionLabel);
  Restyle(UninstallProgressForm.StatusLabel, '', 0, Ink);
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then
  begin
    UninstallProgressForm.StatusLabel.Caption := CustomMessage('RemovingHelper');
    StopSebWatch;
    RemoveHelperService;
  end;
end;

procedure DeinitializeUninstall;
begin
  UnloadFonts;
end;
