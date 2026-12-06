; Bredvid for Windows: the installer (Inno Setup 6).
;
; Build it with build-installer.sh, which fills BuildDir (installer/build) and
; passes AppVersion. What it does and why: the "Install on Windows" section of
; README.md.
;
; One UAC prompt (PrivilegesRequired=admin), then:
;   - bredvid.exe (tray app), bredvid-host.exe (console host, for diagnostics),
;     adb.exe + AdbWinApi.dll + AdbWinUsbApi.dll next to them (the host looks
;     for adb next to its exe first), THIRD-PARTY-NOTICES.txt and licenses\.
;   - {app}\driver: the Virtual Display Driver (MttVDD.inf/.cat/.dll), its
;     signing certificate, nefconw.exe and the vdd_settings.xml template.
;   - firewall: inbound allow rules (TCP and UDP, private and domain networks)
;     for both exes.
;   - VDD's settings file: VDD's default plus tablet/phone sizes, only if there
;     is none yet; local Users may modify it and its folder (Bredvid adds sizes
;     without admin rights). When Setup installs the driver, its settings (and
;     logs) live in C:\ProgramData\Bredvid\Display (VDDPATH), so nothing named
;     VirtualDisplayDriver shows up on C:\.
;   - the driver, only when no Root\MttVDD device exists yet.
; Start with Windows belongs to the app (settings.json -> HKCU Run "Bredvid");
; the installer only removes that value on uninstall.

#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif
#ifndef BuildDir
  #define BuildDir "build"
#endif

[Setup]
; Never change AppId: upgrades find the installed copy by it.
AppId={{6B707EED-C5E5-4FC3-99D9-03D991A06562}
AppName=Bredvid
AppVersion={#AppVersion}
AppVerName=Bredvid {#AppVersion}
AppPublisher=Joachim Lindström
AppPublisherURL=https://github.com/lindstrm/bredvid
AppSupportURL=https://github.com/lindstrm/bredvid/issues
AppUpdatesURL=https://github.com/lindstrm/bredvid/releases
AppCopyright=Copyright (c) 2026 Joachim Lindström
VersionInfoVersion={#AppVersion}
VersionInfoProductName=Bredvid
VersionInfoDescription=Bredvid Setup
DefaultDirName={autopf}\Bredvid
; Pages: additional tasks (desktop shortcut) -> installing -> finished.
DisableDirPage=yes
DisableProgramGroupPage=yes
DisableReadyPage=yes
DisableWelcomePage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
PrivilegesRequired=admin
WizardStyle=modern
SetupIconFile={#BuildDir}\bredvid.ico
UninstallDisplayIcon={app}\bredvid.exe
UninstallDisplayName=Bredvid
; The tray app hides its window on a close request, so a polite close doesn't
; end it: force. RestartApplications=no: the Finish page's checkbox starts it
; again as the user (Restart Manager would start it elevated).
CloseApplications=force
RestartApplications=no
SetupLogging=yes
UninstallLogging=yes
Compression=lzma2/max
SolidCompression=yes
OutputDir=out
OutputBaseFilename=Bredvid-Setup-{#AppVersion}

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"

[Messages]
SelectTasksLabel2=Setup also installs a virtual display driver (the extra monitor your tablet shows) if needed, and lets Bredvid through Windows Firewall on private networks.

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#BuildDir}\app\bredvid.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BuildDir}\app\bredvid-host.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BuildDir}\app\adb.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BuildDir}\app\AdbWinApi.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BuildDir}\app\AdbWinUsbApi.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BuildDir}\THIRD-PARTY-NOTICES.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BuildDir}\licenses\*"; DestDir: "{app}\licenses"; Flags: ignoreversion
Source: "{#BuildDir}\driver\*"; DestDir: "{app}\driver"; Flags: ignoreversion recursesubdirs

[Icons]
Name: "{autoprograms}\Bredvid"; Filename: "{app}\bredvid.exe"
Name: "{autodesktop}\Bredvid"; Filename: "{app}\bredvid.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\bredvid.exe"; Description: "{cm:LaunchProgram,Bredvid}"; Flags: nowait postinstall skipifsilent runasoriginaluser

[UninstallDelete]
Type: files; Name: "{app}\driver\nefcon-*.log"

[Code]
const
  VddHardwareId = 'Root\MttVDD';
  { The Display device class; nefcon needs it to remove the device node. }
  DisplayClassGuid = '4D36E968-E325-11CE-BFC1-08002BE10318';
  VddRegKey = 'SOFTWARE\MikeTheTech\VirtualDisplayDriver';
  VddDefaultDir = 'C:\VirtualDisplayDriver';
  { Where a driver Setup installs keeps its settings and logs. }
  BredvidVddDir = '{commonappdata}\Bredvid\Display';
  VddReleases = 'https://github.com/VirtualDrivers/Virtual-Display-Driver/releases';
  EnumRoot = 'SYSTEM\CurrentControlSet\Enum\ROOT';
  { What tauri-plugin-autostart writes (value name = the product name). }
  RunKey = 'SOFTWARE\Microsoft\Windows\CurrentVersion\Run';
  StartupApprovedKey = 'SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run';
  RunValue = 'Bredvid';
  FirewallRuleApp = 'Bredvid';
  FirewallRuleHost = 'Bredvid console host';

var
  RestartForDriver: Boolean;

{ Runs a console program without a window and waits for it. Returns its exit
  code, or -1 if it didn't start. Both go to the setup log. }
function RunHidden(const Exe, Params: String): Integer;
var
  Code: Integer;
begin
  Log('Running "' + Exe + '" ' + Params);
  if Exec(Exe, Params, '', SW_HIDE, ewWaitUntilTerminated, Code) then
  begin
    Log(Format('  exit code %d', [Code]));
    Result := Code;
  end
  else
  begin
    Log(Format('  could not start it: %s (%d)', [SysErrorMessage(Code), Code]));
    Result := -1;
  end;
end;

function SysTool(const Name: String): String;
begin
  Result := ExpandConstant('{sys}\' + Name);
end;

procedure LogFileLines(const Path, Prefix: String);
var
  Lines: TArrayOfString;
  I: Integer;
begin
  if LoadStringsFromFile(Path, Lines) then
  begin
    for I := 0 to GetArrayLength(Lines) - 1 do
      Log(Prefix + Lines[I]);
  end
  else
    Log(Prefix + '(no log at ' + Path + ')');
end;

{ ---------------------------------------------------------------- VDD }

function MultiSzHas(const Data, Wanted: String): Boolean;
begin
  Result := Pos(#0 + Lowercase(Wanted) + #0, #0 + Lowercase(Data) + #0) > 0;
end;

{ True if a Virtual Display Driver device node exists, working or not. It reads
  the PnP device tree in the registry (HKLM\SYSTEM\CurrentControlSet\Enum\ROOT\
  <class>\<instance>, value HardwareID) instead of running pnputil, whose
  /deviceid filter older Windows 10 builds don't have. VDD's INF lists the
  hardware IDs Root\MttVDD and MttVDD. }
function VddDevicePresent(): Boolean;
var
  Classes, Instances: TArrayOfString;
  I, J: Integer;
  Key, Ids: String;
begin
  Result := False;
  if not RegGetSubkeyNames(HKLM64, EnumRoot, Classes) then
  begin
    Log('VDD check: cannot read HKLM\' + EnumRoot);
    Exit;
  end;
  for I := 0 to GetArrayLength(Classes) - 1 do
    if RegGetSubkeyNames(HKLM64, EnumRoot + '\' + Classes[I], Instances) then
      for J := 0 to GetArrayLength(Instances) - 1 do
      begin
        Key := EnumRoot + '\' + Classes[I] + '\' + Instances[J];
        if RegQueryMultiStringValue(HKLM64, Key, 'HardwareID', Ids) and
           (MultiSzHas(Ids, VddHardwareId) or MultiSzHas(Ids, 'MttVDD')) then
        begin
          Log('VDD check: found device ROOT\' + Classes[I] + '\' + Instances[J]);
          Result := True;
          Exit;
        end;
      end;
  Log('VDD check: no ' + VddHardwareId + ' device');
end;

{ VDD reads <VDDPATH>\vdd_settings.xml; VDDPATH defaults to C:\VirtualDisplayDriver. }
function VddDir(): String;
begin
  if not RegQueryStringValue(HKLM64, VddRegKey, 'VDDPATH', Result) then
    Result := '';
  Result := Trim(Result);
  if Result = '' then
    Result := VddDefaultDir;
  Result := RemoveBackslashUnlessRoot(Result);
end;

function VddDirIsBredvids(): Boolean;
begin
  Result := CompareText(VddDir(), ExpandConstant(BredvidVddDir)) = 0;
end;

{ A driver Setup installs keeps its settings and logs in Bredvid's folder, not
  C:\VirtualDisplayDriver. VDD reads VDDPATH when it starts, so this runs before
  the driver installs. A VDD that was there before Setup keeps its place. }
procedure PointVddAtBredvid();
var
  Dir: String;
begin
  Dir := ExpandConstant(BredvidVddDir);
  if RegWriteStringValue(HKLM64, VddRegKey, 'VDDPATH', Dir) then
    Log('VDD settings: VDDPATH set to ' + Dir)
  else
    Log('VDD settings: could not set VDDPATH; the driver will use ' + VddDefaultDir);
end;

{ Uninstall: Bredvid's copy of the driver's settings goes with the driver (a
  kept driver still reads it). Leaves a VDDPATH that points anywhere else. }
procedure RemoveBredvidVddDir();
begin
  if not VddDirIsBredvids() then
    Exit;
  DelTree(ExpandConstant(BredvidVddDir), True, True, True);
  RemoveDir(ExpandConstant('{commonappdata}\Bredvid'));
  RegDeleteValue(HKLM64, VddRegKey, 'VDDPATH');
  RegDeleteKeyIfEmpty(HKLM64, VddRegKey);
  RegDeleteKeyIfEmpty(HKLM64, 'SOFTWARE\MikeTheTech');
  Log('VDD settings: removed ' + ExpandConstant(BredvidVddDir) + ' and VDDPATH');
end;

{ Writes VDD's settings file (VDD's default plus tablet and phone sizes) only
  if there is none: a user's own file is never replaced. Either way, local
  Users get modify rights on it and its folder, so Bredvid can add a device's
  size later without admin rights. Runs before the driver installs, so the
  driver's first start already offers these sizes. }
procedure PrepareVddSettings();
var
  Dir, Path: String;
begin
  Dir := VddDir();
  Path := Dir + '\vdd_settings.xml';
  if FileExists(Path) then
    Log('VDD settings: keeping the existing ' + Path)
  else
  begin
    if not ForceDirectories(Dir) then
    begin
      Log('VDD settings: could not create ' + Dir);
      Exit;
    end;
    if not CopyFile(ExpandConstant('{app}\driver\vdd_settings.xml'), Path, True) then
    begin
      Log('VDD settings: could not write ' + Path);
      Exit;
    end;
    Log('VDD settings: wrote ' + Path);
  end;
  { *S-1-5-32-545 = the local Users group, by SID so it works in any language.
    The folder too, inherited: Bredvid writes a temp file next to the settings
    and renames it over them, and the new file takes the folder's rights. }
  if RunHidden(SysTool('icacls.exe'), '"' + Dir + '" /grant *S-1-5-32-545:(OI)(CI)(M)') <> 0 then
    Log('VDD settings: could not let Users modify ' + Dir + '; Bredvid will need admin rights to add sizes');
  if RunHidden(SysTool('icacls.exe'), '"' + Path + '" /grant *S-1-5-32-545:(M)') <> 0 then
    Log('VDD settings: could not let Users modify ' + Path + '; Bredvid will need admin rights to add sizes');
end;

procedure ForEachCert(const Verb: String);
var
  CertDir: String;
  Rec: TFindRec;
begin
  CertDir := ExpandConstant('{app}\driver\certs');
  if FindFirst(CertDir + '\*.cer', Rec) then
  try
    repeat
      if Verb = 'add' then
        { Trust the driver's publisher (SignPath Foundation) so Windows installs
          it without asking "Would you like to install this device software?". }
        RunHidden(SysTool('certutil.exe'), '-f -addstore TrustedPublisher "' + CertDir + '\' + Rec.Name + '"')
      else
        { The file name is the certificate's SHA-1 thumbprint. }
        RunHidden(SysTool('certutil.exe'), '-delstore TrustedPublisher ' + ChangeFileExt(Rec.Name, ''));
    until not FindNext(Rec);
  finally
    FindClose(Rec);
  end;
end;

{ Installs VDD with nefcon, the same way VDD's own silent-install script does,
  unless a VDD device already exists (then it's left alone, whatever its
  version). A failure doesn't stop the install: Bredvid itself is fine without
  the driver, it just has nothing to show until the driver is there. }
procedure InstallVdd();
var
  DriverDir, NefconLog, Why: String;
  Code: Integer;
begin
  if VddDevicePresent() then
  begin
    Log('VDD: already installed, left as it is');
    Exit;
  end;
  WizardForm.StatusLabel.Caption := 'Installing the virtual display...';
  DriverDir := ExpandConstant('{app}\driver');
  NefconLog := DriverDir + '\nefcon-install.log';
  DeleteFile(NefconLog);
  ForEachCert('add');
  Code := RunHidden(DriverDir + '\nefconw.exe',
    'install "' + DriverDir + '\MttVDD.inf" "' + VddHardwareId + '" --no-duplicates' +
    ' --default-log-file="' + NefconLog + '"');
  LogFileLines(NefconLog, '  nefcon: ');
  if Code = 3010 then
  begin
    Log('VDD: installed; Windows wants a restart');
    RestartForDriver := True;
    Code := 0;
  end;
  if (Code = 0) and VddDevicePresent() then
  begin
    Log('VDD: installed');
    Exit;
  end;
  if Code = -1 then
    Why := 'the installer tool did not start'
  else if Code = 0 then
    Why := 'no driver device appeared'
  else
    Why := Format('error %d, 0x%.8x', [Code, Code]);
  Log('VDD: install failed: ' + Why);
  SuppressibleMsgBox('Bredvid is installed, but its virtual display driver could not be installed (' + Why + ').' + #13#10#13#10 +
    'Bredvid needs it to give your tablet a screen. Run Setup again; if it fails again, the details are in the setup log: ' +
    ExpandConstant('{log}') + #13#10#13#10 +
    'The driver is the Virtual Display Driver (' + VddReleases + '), if you want to install it by hand.',
    mbError, MB_OK, IDOK);
end;

{ Uninstall: removes the device node(s) and, when no device uses it anymore,
  the driver package from the driver store; then the publisher certificate.
  True if the device is gone. }
function RemoveVdd(): Boolean;
var
  NefconLog: String;
  Code: Integer;
begin
  NefconLog := ExpandConstant('{tmp}\nefcon-remove.log');
  Code := RunHidden(ExpandConstant('{app}\driver\nefconw.exe'),
    '--remove-device-node --hardware-id ' + VddHardwareId + ' --class-guid ' + DisplayClassGuid +
    ' --default-log-file="' + NefconLog + '"');
  LogFileLines(NefconLog, '  nefcon: ');
  Result := (Code = 0) or (Code = 3010);
  if Result then
  begin
    ForEachCert('delete');
    if Code = 3010 then
      RestartForDriver := True;
    Log('VDD: removed');
  end
  else
    SuppressibleMsgBox(Format('The virtual display driver could not be removed (error %d).', [Code]) + #13#10#13#10 +
      'Remove it in Device Manager: Display adapters, Virtual Display Driver, Uninstall device.',
      mbError, MB_OK, IDOK);
end;

{ ---------------------------------------------------------------- firewall }

procedure DeleteFirewallRule(const Name: String);
begin
  { Exit code 1 = no such rule. }
  RunHidden(SysTool('netsh.exe'), 'advfirewall firewall delete rule name="' + Name + '"');
end;

{ Inbound allow for one program, TCP (the stream, 7373) and UDP (discovery,
  7373), on private and domain networks. Public networks still get Windows'
  own prompt. Replaces an older rule of the same name. }
procedure AddFirewallRule(const Name, Exe: String);
var
  Common: String;
begin
  DeleteFirewallRule(Name);
  Common := 'advfirewall firewall add rule name="' + Name + '" dir=in action=allow program="' + Exe +
    '" enable=yes profile=private,domain description="Lets your tablet or phone find and connect to Bredvid on this network."';
  RunHidden(SysTool('netsh.exe'), Common + ' protocol=TCP');
  RunHidden(SysTool('netsh.exe'), Common + ' protocol=UDP');
end;

{ ---------------------------------------------------------------- the app }

{ Ends a running Bredvid (all users) and the adb server it started from the
  install folder (adb keeps running after Bredvid exits and would lock adb.exe). }
procedure StopBredvid();
var
  Adb: String;
begin
  RunHidden(SysTool('taskkill.exe'), '/F /IM bredvid.exe');
  Adb := ExpandConstant('{app}\adb.exe');
  if FileExists(Adb) then
    RunHidden(Adb, 'kill-server');
end;

{ ---------------------------------------------------------------- events }

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  { Before Setup's own Restart Manager check (CloseApplications), which still
    catches anything else using the files. }
  StopBredvid();
  Result := '';
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
  begin
    WizardForm.StatusLabel.Caption := 'Letting Bredvid through Windows Firewall...';
    AddFirewallRule(FirewallRuleApp, ExpandConstant('{app}\bredvid.exe'));
    AddFirewallRule(FirewallRuleHost, ExpandConstant('{app}\bredvid-host.exe'));
    WizardForm.StatusLabel.Caption := 'Preparing the virtual display''s settings...';
    if not VddDevicePresent() then
      PointVddAtBredvid();
    PrepareVddSettings();
    InstallVdd();
  end;
end;

function NeedRestart(): Boolean;
begin
  Result := RestartForDriver;
end;

{ Asks whether to remove VDD too (default No). A silent uninstall keeps it,
  unless the command line says /REMOVEVDD=yes (or =no to skip the question). }
function WantVddRemoved(): Boolean;
var
  Answer, Kept: String;
begin
  Answer := Lowercase(ExpandConstant('{param:REMOVEVDD|}'));
  if VddDirIsBredvids() then
    Kept := 'Its settings go with it.'
  else
    Kept := 'Its settings file (' + VddDir() + '\vdd_settings.xml) stays either way.';
  if Answer <> '' then
    Result := (Answer = 'yes') or (Answer = '1')
  else
    Result := SuppressibleMsgBox('Also remove the virtual display driver?' + #13#10#13#10 +
      'Choose No if other programs use the virtual display. ' + Kept,
      mbConfirmation, MB_YESNO or MB_DEFBUTTON2, IDNO) = IDYES;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then
  begin
    StopBredvid();
    DeleteFirewallRule(FirewallRuleApp);
    DeleteFirewallRule(FirewallRuleHost);
    { Start with Windows: the app writes these for the user who turned it on
      (HKLM only if it ever ran elevated). HKCU here is the user who runs the
      uninstaller. }
    RegDeleteValue(HKCU, RunKey, RunValue);
    RegDeleteValue(HKCU, StartupApprovedKey, RunValue);
    RegDeleteValue(HKLM64, RunKey, RunValue);
    RegDeleteValue(HKLM64, StartupApprovedKey, RunValue);
    Log('Removed the start-with-Windows values (Run\' + RunValue + '), if there were any');
    if VddDevicePresent() then
    begin
      if WantVddRemoved() then
      begin
        if RemoveVdd() then
          RemoveBredvidVddDir();
      end
      else
        Log('VDD: kept');
    end
    else
      RemoveBredvidVddDir();
  end;
end;

function UninstallNeedRestart(): Boolean;
begin
  Result := RestartForDriver;
end;
