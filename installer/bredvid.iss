; Bredvid for Windows: the installer (Inno Setup 6).
;
; Build it with build-installer.sh, which fills BuildDir (installer/build) and
; passes AppVersion. What it does and why: the "Install on Windows" section of
; README.md.
;
; One UAC prompt (PrivilegesRequired=admin), then:
;   - bredvid.exe (tray app), bredvid-host.exe (console host, for diagnostics),
;     adb.exe + AdbWinApi.dll + AdbWinUsbApi.dll next to them (the host looks
;     for adb next to its exe first), LICENSE.txt (Bredvid's own, GPL-3.0),
;     THIRD-PARTY-NOTICES.txt and licenses\.
;   - {app}\driver: Bredvid's display driver package (bredvid_display.inf/.dll/
;     .cat, unsigned), install-local.ps1 and nefconc.exe, from the zip of a
;     GitHub Actions run of .github/workflows/driver.yml that a pre-release
;     holds (installer/deps.lock).
;   - firewall: inbound allow rules (TCP and UDP, private and domain networks)
;     for both exes.
;   - an older Bredvid's Virtual Display Driver (the one it installed itself,
;     VDDPATH = C:\ProgramData\Bredvid\Display) is removed, with its publisher
;     certificate and that folder. A VDD the user installed is left alone.
;   - the driver: install-local.ps1 signs the package with a certificate made
;     on this PC (its key is deleted), trusts it and installs it, run hidden.
;     If Windows refuses it (Smart App Control, S mode, App Control) or it
;     fails, Setup says why and still finishes.
; Start with Windows belongs to the app (settings.json -> HKCU Run "Bredvid");
; the installer only removes that value on uninstall.

#ifndef AppVersion
  #define AppVersion "0.2.0"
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
; Windows 11 23H2 (build 22631): the driver needs IddCx 1.10, and without it Bredvid has
; nothing to show.
MinVersion=10.0.22631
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
OutputBaseFilename=bredvid-setup-{#AppVersion}

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"

[Messages]
SelectTasksLabel2=Setup also installs Bredvid's display driver (it makes the extra display your tablet shows) and lets Bredvid through Windows Firewall on private networks.

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[InstallDelete]
; What an older Bredvid put in {app}\driver for the Virtual Display Driver.
Type: files; Name: "{app}\driver\MttVDD.inf"
Type: files; Name: "{app}\driver\MttVDD.cat"
Type: files; Name: "{app}\driver\MttVDD.dll"
Type: files; Name: "{app}\driver\nefconw.exe"
Type: files; Name: "{app}\driver\vdd_settings.xml"
Type: files; Name: "{app}\driver\nefcon-*.log"
Type: filesandordirs; Name: "{app}\driver\certs"

[UninstallDelete]
; install-local.ps1's own leftovers, and the folder if an older Setup made it.
Type: files; Name: "{app}\driver\*.log"
Type: dirifempty; Name: "{app}\driver"
Type: dirifempty; Name: "{app}"

[Files]
Source: "{#BuildDir}\app\bredvid.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BuildDir}\app\bredvid-host.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BuildDir}\app\adb.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BuildDir}\app\AdbWinApi.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BuildDir}\app\AdbWinUsbApi.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
Source: "{#BuildDir}\THIRD-PARTY-NOTICES.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BuildDir}\licenses\*"; DestDir: "{app}\licenses"; Flags: ignoreversion
Source: "{#BuildDir}\driver\*"; DestDir: "{app}\driver"; Flags: ignoreversion recursesubdirs

[Icons]
Name: "{autoprograms}\Bredvid"; Filename: "{app}\bredvid.exe"
Name: "{autodesktop}\Bredvid"; Filename: "{app}\bredvid.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\bredvid.exe"; Description: "{cm:LaunchProgram,Bredvid}"; Flags: nowait postinstall skipifsilent runasoriginaluser

[Code]
const
  { The README section on the driver: what it needs, why it may not install. }
  DriverHelp = 'https://github.com/lindstrm/bredvid#the-display-driver';
  { What install-local.ps1 records: LocalSigner, the certificate it trusted, once an
    install worked; the key goes with -Uninstall. }
  DriverStateKey = 'SOFTWARE\Bredvid\Display';
  { An older Bredvid's Virtual Display Driver. }
  VddHardwareId = 'Root\MttVDD';
  { The Display device class; nefcon needs it to remove a device node. }
  DisplayClassGuid = '4D36E968-E325-11CE-BFC1-08002BE10318';
  VddRegKey = 'SOFTWARE\MikeTheTech\VirtualDisplayDriver';
  { Where a VDD that an older Bredvid Setup installed kept its settings and
    logs (its VDDPATH). Only such a VDD is removed. }
  BredvidVddDir = '{commonappdata}\Bredvid\Display';
  { The SignPath Foundation certificate that signed VDD 26.12.3's catalog,
    which an older Setup added to TrustedPublisher (sha1 thumbprint). }
  VddPublisher = '3CF8CF26D8BA266C3A483AB7D26D4A818E317D76';
  EnumRoot = 'SYSTEM\CurrentControlSet\Enum\ROOT';
  { What tauri-plugin-autostart writes (value name = the product name). }
  RunKey = 'SOFTWARE\Microsoft\Windows\CurrentVersion\Run';
  StartupApprovedKey = 'SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run';
  RunValue = 'Bredvid';
  FirewallRuleApp = 'Bredvid';
  FirewallRuleHost = 'Bredvid console host';

var
  RestartForDriver: Boolean;
  // Publisher certificates an older Setup left in the driver folder's certs
  // (their file names are the thumbprints), read before [InstallDelete] removes them.
  OldVddCerts: TArrayOfString;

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

{ ---------------------------------------------------------------- the driver }

{ For a PowerShell string in single quotes. }
function PsQuote(const S: String): String;
begin
  Result := S;
  StringChangeEx(Result, '''', '''''', True);
  Result := '''' + Result + '''';
end;

{ The text after Marker on the first line that has it, trimmed; '' if none. }
function AfterMarker(const Lines: TArrayOfString; const Marker: String): String;
var
  I, P: Integer;
begin
  Result := '';
  for I := 0 to GetArrayLength(Lines) - 1 do
  begin
    P := Pos(Marker, Lines[I]);
    if P > 0 then
    begin
      Result := Trim(Copy(Lines[I], P + Length(Marker), Length(Lines[I])));
      Exit;
    end;
  end;
end;

function HasLine(const Lines: TArrayOfString; const Wanted: String): Boolean;
var
  I: Integer;
begin
  Result := False;
  for I := 0 to GetArrayLength(Lines) - 1 do
    if Trim(Lines[I]) = Wanted then
    begin
      Result := True;
      Exit;
    end;
end;

{ Runs install-local.ps1 (Extra: '' to install, '-Uninstall' to remove) hidden,
  with -InstallerBestEffort, so a refusal or failure comes back as one line
  (DRIVER_UNSUPPORTED: or DRIVER_FAILED:) instead of an error: copies its
  output into the setup log ("driver: ..."), then returns why it refused
  (Unsupported) or failed (Failed), both '' when it worked. Without such a
  line, a script that didn't run to its end still counts as failed: a non-zero
  exit code, no LocalSigner in DriverStateKey after an install, or the key
  still there after an uninstall. }
function RunDriverScript(const Extra: String; var Unsupported, Failed: String): Boolean;
var
  Script, OutLog, Params: String;
  Lines: TArrayOfString;
  Code: Integer;
begin
  Unsupported := '';
  Failed := '';
  Script := ExpandConstant('{app}\driver\install-local.ps1');
  OutLog := ExpandConstant('{tmp}\install-driver.log');
  DeleteFile(OutLog);
  { Every stream into one UTF-8 file that Setup can read; wide lines unwrapped. }
  Params := '-NoProfile -NonInteractive -ExecutionPolicy Bypass -Command "& ' + PsQuote(Script) +
    ' ' + Extra + ' -InstallerBestEffort *>&1 | Out-File -LiteralPath ' + PsQuote(OutLog) +
    ' -Encoding utf8 -Width 4096"';
  Code := RunHidden(SysTool('WindowsPowerShell\v1.0\powershell.exe'), Params);
  LogFileLines(OutLog, 'driver: ');
  if not LoadStringsFromFile(OutLog, Lines) then
    SetArrayLength(Lines, 0);
  if HasLine(Lines, 'RESTART_REQUIRED') then
    RestartForDriver := True;
  Unsupported := AfterMarker(Lines, 'DRIVER_UNSUPPORTED:');
  Failed := AfterMarker(Lines, 'DRIVER_FAILED:');
  if (Unsupported = '') and (Failed = '') then
  begin
    if Code = -1 then
      Failed := 'Windows PowerShell did not start'
    else if not FileExists(OutLog) then
      { Out-File makes the file even when the script prints nothing. }
      Failed := Format('Windows PowerShell did not run the script (exit code %d)', [Code])
    else if Code <> 0 then
      Failed := Format('the driver script ended with exit code %d', [Code])
    else if Extra = '' then
    begin
      if not RegValueExists(HKLM64, DriverStateKey, 'LocalSigner') then
        Failed := 'the install script did not finish';
    end
    else if RegKeyExists(HKLM64, DriverStateKey) then
      Failed := 'the removal script did not finish';
  end;
  Result := (Unsupported = '') and (Failed = '');
end;

{ Signs the driver package with a certificate made on this PC and installs it
  (install-local.ps1). A refusal or a failure doesn't stop Setup: Bredvid is
  installed either way, it just can't add a display until the driver is there. }
procedure InstallDriver();
var
  Unsupported, Failed: String;
begin
  WizardForm.StatusLabel.Caption := 'Installing Bredvid''s display driver...';
  if RunDriverScript('', Unsupported, Failed) then
  begin
    Log('Driver: installed');
    Exit;
  end;
  if Unsupported <> '' then
  begin
    Log('Driver: Windows refuses it here: ' + Unsupported);
    SuppressibleMsgBox('Bredvid is installed, but Windows won''t take its display driver on this PC, so Bredvid can''t add a display for your tablet yet.' + #13#10#13#10 +
      Unsupported + #13#10#13#10 + 'More about it: ' + DriverHelp,
      mbError, MB_OK, IDOK);
  end
  else
  begin
    Log('Driver: install failed: ' + Failed);
    SuppressibleMsgBox('Bredvid is installed, but its display driver could not be installed (' + Failed + ').' + #13#10#13#10 +
      'Bredvid needs it to give your tablet a display. Run Setup again; if it fails again, the details are in the setup log: ' +
      ExpandConstant('{log}') + #13#10#13#10 + 'More about it: ' + DriverHelp,
      mbError, MB_OK, IDOK);
  end;
end;

{ Uninstall: the device, every package and the certificate install-local.ps1
  trusted. }
procedure RemoveDriver();
var
  Unsupported, Failed: String;
begin
  if RunDriverScript('-Uninstall', Unsupported, Failed) then
  begin
    RegDeleteKeyIfEmpty(HKLM64, 'SOFTWARE\Bredvid');
    Log('Driver: removed');
  end
  else
  begin
    Log('Driver: removing it failed: ' + Failed + Unsupported);
    SuppressibleMsgBox('Bredvid''s display driver could not be removed (' + Failed + Unsupported + ').' + #13#10#13#10 +
      'Remove it in Device Manager: Display adapters, Bredvid Display, Uninstall device, with "Attempt to remove the driver" ticked.',
      mbError, MB_OK, IDOK);
  end;
end;

{ ---------------------------------------------------------------- an older Bredvid's VDD }

function MultiSzHas(const Data, Wanted: String): Boolean;
begin
  Result := Pos(#0 + Lowercase(Wanted) + #0, #0 + Lowercase(Data) + #0) > 0;
end;

{ True if a Virtual Display Driver device node exists, working or not. It reads
  the PnP device tree in the registry (HKLM\SYSTEM\CurrentControlSet\Enum\ROOT\
  <class>\<instance>, value HardwareID). VDD's INF lists the hardware IDs
  Root\MttVDD and MttVDD. }
function VddDevicePresent(): Boolean;
var
  Classes, Instances: TArrayOfString;
  I, J: Integer;
  Key, Ids: String;
begin
  Result := False;
  if not RegGetSubkeyNames(HKLM64, EnumRoot, Classes) then
    Exit;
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
end;

{ Whether VDD's VDDPATH points at the folder an older Bredvid Setup made: then
  that Setup installed this VDD, and it goes. Anything else is the user's own. }
function VddIsBredvids(): Boolean;
var
  Dir: String;
begin
  Result := False;
  if not RegQueryStringValue(HKLM64, VddRegKey, 'VDDPATH', Dir) then
    Exit;
  Dir := RemoveBackslashUnlessRoot(Trim(Dir));
  Result := CompareText(Dir, ExpandConstant(BredvidVddDir)) = 0;
end;

procedure RememberOldVddCerts();
var
  Rec: TFindRec;
  N: Integer;
begin
  SetArrayLength(OldVddCerts, 0);
  if FindFirst(ExpandConstant('{app}\driver\certs\*.cer'), Rec) then
  try
    repeat
      N := GetArrayLength(OldVddCerts);
      SetArrayLength(OldVddCerts, N + 1);
      OldVddCerts[N] := ChangeFileExt(Rec.Name, '');
    until not FindNext(Rec);
  finally
    FindClose(Rec);
  end;
end;

procedure UntrustVddPublisher();
var
  I: Integer;
begin
  RunHidden(SysTool('certutil.exe'), '-delstore TrustedPublisher ' + VddPublisher);
  for I := 0 to GetArrayLength(OldVddCerts) - 1 do
    if CompareText(OldVddCerts[I], VddPublisher) <> 0 then
      RunHidden(SysTool('certutil.exe'), '-delstore TrustedPublisher ' + OldVddCerts[I]);
end;

procedure RemoveBredvidVddDir();
begin
  DelTree(ExpandConstant(BredvidVddDir), True, True, True);
  RemoveDir(ExpandConstant('{commonappdata}\Bredvid'));
  RegDeleteValue(HKLM64, VddRegKey, 'VDDPATH');
  RegDeleteKeyIfEmpty(HKLM64, VddRegKey);
  RegDeleteKeyIfEmpty(HKLM64, 'SOFTWARE\MikeTheTech');
  Log('VDD: removed ' + ExpandConstant(BredvidVddDir) + ' and VDDPATH');
end;

{ Upgrade: Bredvid doesn't use the Virtual Display Driver any more. The one an
  older Setup installed goes (device, publisher certificate, its folder); one
  the user installed stays, it's theirs. A failure doesn't stop Setup. }
procedure RemoveOldVdd();
var
  NefconLog: String;
  Code: Integer;
begin
  if not VddIsBredvids() then
  begin
    if VddDevicePresent() then
      Log('VDD: installed by someone else (VDDPATH is not Bredvid''s folder), left alone');
    Exit;
  end;
  if VddDevicePresent() then
  begin
    WizardForm.StatusLabel.Caption := 'Removing the virtual display an older Bredvid installed...';
    NefconLog := ExpandConstant('{tmp}\nefcon-remove-vdd.log');
    Code := RunHidden(ExpandConstant('{app}\driver\nefconc.exe'),
      '--remove-device-node --hardware-id ' + VddHardwareId + ' --class-guid ' + DisplayClassGuid +
      ' --default-log-file="' + NefconLog + '"');
    LogFileLines(NefconLog, '  nefcon: ');
    if Code = 3010 then
      RestartForDriver := True;
    if (Code <> 0) and (Code <> 3010) then
    begin
      Log(Format('VDD: could not remove it (exit code %d); kept its settings folder', [Code]));
      SuppressibleMsgBox(Format('The Virtual Display Driver that an older Bredvid installed could not be removed (error %d). Bredvid doesn''t need it any more.', [Code]) + #13#10#13#10 +
        'Remove it in Device Manager: Display adapters, Virtual Display Driver, Uninstall device.',
        mbError, MB_OK, IDOK);
      Exit;
    end;
    Log('VDD: removed the device an older Bredvid installed');
  end;
  UntrustVddPublisher();
  RemoveBredvidVddDir();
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
  install folder (adb keeps running after Bredvid exits and would lock adb.exe).
  A running Bredvid also holds its displays, which the driver step changes. }
procedure StopBredvid();
var
  Adb: String;
begin
  RunHidden(SysTool('taskkill.exe'), '/F /IM bredvid.exe');
  RunHidden(SysTool('taskkill.exe'), '/F /IM bredvid-host.exe');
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
  if CurStep = ssInstall then
    RememberOldVddCerts()
  else if CurStep = ssPostInstall then
  begin
    WizardForm.StatusLabel.Caption := 'Letting Bredvid through Windows Firewall...';
    AddFirewallRule(FirewallRuleApp, ExpandConstant('{app}\bredvid.exe'));
    AddFirewallRule(FirewallRuleHost, ExpandConstant('{app}\bredvid-host.exe'));
    RemoveOldVdd();
    InstallDriver();
  end;
end;

function NeedRestart(): Boolean;
begin
  Result := RestartForDriver;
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
    RemoveDriver();
  end;
end;

function UninstallNeedRestart(): Boolean;
begin
  Result := RestartForDriver;
end;
