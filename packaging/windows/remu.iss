; Remu's installer for Windows, compiled by packaging/windows/installer.ps1.
;
; Inno Setup and not NSIS or WiX, because the parts that are easy to get wrong
; are its own and not ours: asking for an administrator only when installing for
; everyone, running something as the person who double-clicked it and not as the
; administrator who typed a password, replacing a program that is running, an
; entry in Installed apps, and a log of all of it for whoever has to find out
; what went wrong on somebody else's computer. NSIS needs plug-ins for half of
; that and is no longer on GitHub's Windows image; an MSI cannot offer "only for
; me" and "for everyone" in one file without fighting Windows Installer.
;
; For administrators. Everything Inno Setup takes works; these matter most:
;
;   /SILENT or /VERYSILENT   no questions, with or without a progress window
;   /SUPPRESSMSGBOXES        no error windows either; read the exit code
;   /ALLUSERS                into Program Files; needs an administrator
;   /CURRENTUSER             into the user's own folder; needs none
;   /MERGETASKS="desktopicon,!startup"
;                            a desktop shortcut, and no starting at sign-in
;   /DIR="D:\Remu"           somewhere else
;   /LOG="C:\remu.log"       what was done, step by step
;   /FORCEDOWNGRADE          put an older version over a newer one
;
; Exit code 0 is success, 1 a newer version already there (or a start that
; failed), 2 and 5 cancelled, 7 not able to go on. The uninstaller,
; unins000.exe, takes the first two as well, and
;
;   /REMOVESETTINGS          this user's settings, saved desks and ID too
;
; {tmp}, {app} and the like are explained in Inno Setup's help under
; "Constants".

#ifndef Version
  #error Compile this with packaging/windows/installer.ps1, which says which version it is.
#endif

; Ties every version of Remu together, so never change it: Windows would list
; two, and the newer one would not replace the older.
#define AppGuid "{EFB32B52-DBE5-476E-B1E2-B3EFFFC7F793}"

[Setup]
; Two braces are how a single one is written here.
AppId={{#AppGuid}
AppName=Remu
AppVersion={#Version}
AppVerName=Remu {#Version}
AppPublisher=The Remu contributors
AppPublisherURL=https://github.com/ahmedawachi/remu
AppSupportURL=https://github.com/ahmedawachi/remu/issues
AppUpdatesURL=https://remu.guardyn.dev/
VersionInfoVersion={#Version}
VersionInfoDescription=Remu installer
VersionInfoCopyright=Copyright (c) 2026 The Remu contributors

; For everyone unless told otherwise, on the first page or the command line.
; An upgrade stays where the version before it is.
PrivilegesRequired=admin
PrivilegesRequiredOverridesAllowed=commandline dialog

; 2004, the first Windows whose screen capture Remu can use.
MinVersion=10.0.19041
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible

DefaultDirName={autopf}\Remu
DisableProgramGroupPage=yes
UninstallDisplayName=Remu
UninstallDisplayIcon={app}\remu.exe

; Remu is asked to quit first, in PrepareToInstall. This is for a copy that
; does not listen, or that runs in another user's session.
CloseApplications=force
RestartApplications=no
SetupMutex=RemuSetup,Global\RemuSetup

SourceDir={#Source}
OutputDir={#Output}
OutputBaseFilename=Remu-Setup-{#Label}
Compression=lzma2/max
SolidCompression=yes
SetupIconFile={#Art}\remu.ico
WizardStyle=modern dynamic
WizardImageFile={#Art}\wizard.png
WizardSmallImageFile={#Art}\..\..\docs\media\mark.png
SetupLogging=yes
#ifdef Sign
SignTool=remu
SignedUninstaller=yes
#endif

[Files]
; First, so that PrepareToInstall can take it out without unpacking the rest.
Source: "remu.exe"; DestDir: "{app}"; Flags: ignoreversion
; For whom this was installed. crates/remu-update/src/windows.rs reads it to
; update the same way, and to tell this copy from one out of the zip.
Source: "all-users"; DestDir: "{app}"; DestName: "installed-by-setup"; Flags: ignoreversion; Check: IsAdminInstallMode
Source: "current-user"; DestDir: "{app}"; DestName: "installed-by-setup"; Flags: ignoreversion; Check: not IsAdminInstallMode
Source: "LICENSE-MIT"; DestDir: "{app}"; Flags: ignoreversion
Source: "LICENSE-APACHE"; DestDir: "{app}"; Flags: ignoreversion
Source: "THIRD-PARTY-NOTICES.md"; DestDir: "{app}"; Flags: ignoreversion

[Tasks]
; Only the first time. Afterwards both are the user's, who may have deleted the
; one and switched off the other in Remu's settings.
Name: startup; Description: "&Start Remu when I sign in to this computer, so that it can be reached"; Check: not Upgrading
Name: desktopicon; Description: "Put Remu on the &desktop"; Flags: unchecked; Check: not Upgrading

[Icons]
; Windows shows notifications only for a program whose shortcut carries its ID.
Name: "{autoprograms}\Remu"; Filename: "{app}\remu.exe"; WorkingDir: "{app}"; Comment: "Remote desktop"; AppUserModelID: "dev.remu.desk"
Name: "{autodesktop}\Remu"; Filename: "{app}\remu.exe"; WorkingDir: "{app}"; Comment: "Remote desktop"; AppUserModelID: "dev.remu.desk"; Tasks: desktopicon

[Run]
; Without a rule Windows asks about the network in the middle of the first
; session, and Cancel there blocks Remu for good. Only UDP, which is all a
; session uses, and on every kind of network, because a rule for some of them
; brings the question back on the others. Deleted first, which also clears a
; block that Windows made for this path. Installed for one user there is no
; administrator to do it, and Windows asks as it does for the zip.
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""Remu"" program=""{app}\remu.exe"""; Flags: runhidden logoutput; StatusMsg: "Allowing Remu through the firewall..."; Check: IsAdminInstallMode
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall add rule name=""Remu"" dir=in action=allow protocol=udp profile=any program=""{app}\remu.exe"" enable=yes"; Flags: runhidden logoutput; StatusMsg: "Allowing Remu through the firewall..."; Check: IsAdminInstallMode
; Through Remu itself, so that there is one place that knows how this is done
; and its settings show what is true. It is kept per user, so it has to be the
; user and not the administrator who does it.
Filename: "{app}\remu.exe"; Parameters: "--start-at-sign-in on"; Flags: runasoriginaluser runhidden; StatusMsg: "Setting Remu to start when you sign in..."; Tasks: startup
Filename: "{app}\remu.exe"; Description: "Open Remu"; Flags: postinstall nowait skipifsilent
; An upgrade that asked nothing leaves things as they were: open if it was open.
Filename: "{app}\remu.exe"; Flags: nowait runasoriginaluser skipifnotsilent; Check: WasRunning

[UninstallRun]
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""Remu"" program=""{app}\remu.exe"""; Flags: runhidden; RunOnceId: "RemuFirewall"; Check: IsAdminInstallMode

[Code]
const
  UninstallKey = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\{#AppGuid}_is1';
  // The two keys crates/remu-autostart/src/run_key.rs writes.
  RunKey = 'Software\Microsoft\Windows\CurrentVersion\Run';
  ApprovedKey = 'Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run';
  // What "remu.exe --quit" answers; see crates/remu-desk/src/cli.rs.
  QuitNotRunning = 0;
  QuitDone = 10;
  QuitRefused = 11;

var
  InstalledVersion: String;
  InstalledExe: String;
  RemuWasRunning: Boolean;
  Finished: Boolean;

function Upgrading: Boolean;
begin
  Result := InstalledVersion <> '';
end;

function WasRunning: Boolean;
begin
  Result := RemuWasRunning;
end;

function HasSwitch(const Name: String): Boolean;
var
  I: Integer;
begin
  Result := False;
  for I := 1 to ParamCount do
    if CompareText(ParamStr(I), '/' + Name) = 0 then
      Result := True;
end;

// The version before, in the place this one would go to: Program Files or the
// user's own folder, whichever was chosen.
procedure FindInstalled;
var
  Folder: String;
begin
  if not RegQueryStringValue(HKEY_AUTO, UninstallKey, 'DisplayVersion', InstalledVersion) then
    InstalledVersion := '';
  if RegQueryStringValue(HKEY_AUTO, UninstallKey, 'InstallLocation', Folder) then
    InstalledExe := AddBackslash(Folder) + 'remu.exe';
  Log('Installed before: "' + InstalledVersion + '" at "' + InstalledExe + '"');
end;

function InitializeSetup: Boolean;
var
  Theirs, Ours: Int64;
begin
  Result := True;
  FindInstalled;
  if Upgrading and not HasSwitch('FORCEDOWNGRADE') then
    if StrToVersion(InstalledVersion, Theirs) and StrToVersion('{#Version}', Ours) then
      if ComparePackedVersion(Theirs, Ours) > 0 then
      begin
        Log('Refused: a newer version is installed.');
        SuppressibleMsgBox('Remu ' + InstalledVersion + ' is installed on this computer, and it is newer than Remu {#Version}.'
          + ' Nothing was changed.' + #13#10#13#10
          + 'To go back to the older version anyway, uninstall Remu first. Your ID, saved desks and settings can stay.',
          mbError, MB_OK, IDOK);
        Result := False;
      end;
end;

// Asks the Remu this user has open to quit, and waits until it has. Returns
// what it answered, or -1 if it could not be asked.
function AskToQuit(const Exe: String): Integer;
var
  Code: Integer;
  Asked: Boolean;
begin
  Result := -1;
  if not FileExists(Exe) then
    Exit;
  try
    Asked := ExecAsOriginalUser(Exe, '--quit', '', SW_HIDE, ewWaitUntilTerminated, Code);
  except
    Log(GetExceptionMessage);
    Asked := False;
  end;
  if Asked then
    Result := Code;
  Log(Format('"%s" --quit: %d', [Exe, Result]));
end;

// Ends every process running this very file, whoever started it. What is left
// after asking: a copy that hangs, or one in another user's session.
procedure StopCopiesOf(const Exe: String);
var
  Quoted: String;
  Code: Integer;
begin
  Quoted := Exe;
  StringChangeEx(Quoted, '''', '''''', True);
  if not Exec(ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe'),
    '-NoProfile -NonInteractive -ExecutionPolicy Bypass -Command "Get-Process -Name remu -ErrorAction SilentlyContinue'
      + ' | Where-Object { $_.Path -eq ''' + Quoted + ''' } | Stop-Process -Force -PassThru'
      + ' | Wait-Process -Timeout 10 -ErrorAction SilentlyContinue"',
    '', SW_HIDE, ewWaitUntilTerminated, Code) then
    Log('Could not look for running copies: ' + SysErrorMessage(Code));
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Answer: Integer;
begin
  Result := '';
  Answer := -1;
  // The copy that is being replaced, because a standard user cannot run
  // anything from the folder an administrator's installer unpacks to. On a
  // first install it is this version's, which knows how to ask a copy from the
  // zip, whichever version that is.
  if Upgrading then
    Answer := AskToQuit(InstalledExe);
  if Answer < 0 then
  begin
    ExtractTemporaryFile('remu.exe');
    Answer := AskToQuit(ExpandConstant('{tmp}\remu.exe'));
  end;
  // Only ever set: this runs again if the user goes back a page, and by then
  // it is closed.
  if (Answer = QuitDone) or (Answer = QuitRefused) then
    RemuWasRunning := True;
  if Upgrading then
    StopCopiesOf(InstalledExe);
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
    Finished := True;
end;

// Remu was closed for an upgrade that then did not happen: cancelled, or a file
// that could not be replaced. Whoever was reaching this computer through it
// must not lose it over that.
procedure DeinitializeSetup;
var
  Code: Integer;
begin
  if RemuWasRunning and not Finished and FileExists(InstalledExe) then
  begin
    Log('Not finished; opening the version from before again.');
    try
      ExecAsOriginalUser(InstalledExe, '', '', SW_SHOWNORMAL, ewNoWait, Code);
    except
      Log(GetExceptionMessage);
    end;
  end;
end;

// Leaves nothing at sign-in that points at a program that is gone. The
// administrator who uninstalls is not always the person who used Remu, so this
// looks at everyone who is signed in.
procedure RemoveStartAtSignIn(const Exe: String);
var
  Users: TArrayOfString;
  Command: String;
  I: Integer;
begin
  if not RegGetSubkeyNames(HKEY_USERS, '', Users) then
    Exit;
  for I := 0 to GetArrayLength(Users) - 1 do
    if RegQueryStringValue(HKEY_USERS, Users[I] + '\' + RunKey, 'Remu', Command) then
      if Pos(Lowercase(Exe), Lowercase(Command)) > 0 then
      begin
        RegDeleteValue(HKEY_USERS, Users[I] + '\' + RunKey, 'Remu');
        RegDeleteValue(HKEY_USERS, Users[I] + '\' + ApprovedKey, 'Remu');
      end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Exe: String;
  Code: Integer;
  Settings: Boolean;
begin
  if CurUninstallStep <> usUninstall then
    Exit;
  Exe := ExpandConstant('{app}\remu.exe');
  if FileExists(Exe) then
    Exec(Exe, '--quit', '', SW_HIDE, ewWaitUntilTerminated, Code);
  StopCopiesOf(Exe);

  Settings := HasSwitch('REMOVESETTINGS');
  if not Settings and not UninstallSilent then
    Settings := SuppressibleMsgBox('Remove the Remu settings of ' + GetUserNameString + ' as well?' + #13#10#13#10
      + 'They are this computer''s nine-digit ID, the saved desks, the password for unattended access and everything'
      + ' under Settings. Keep them if you may install Remu again: the ID cannot be had back.',
      mbConfirmation, MB_YESNO or MB_DEFBUTTON2, IDNO) = IDYES;
  if Settings and FileExists(Exe) then
    if not Exec(Exe, '--remove-settings', '', SW_HIDE, ewWaitUntilTerminated, Code) or (Code <> 0) then
      SuppressibleMsgBox('Some of the settings could not be removed.', mbError, MB_OK, IDOK);

  RemoveStartAtSignIn(Exe);
end;
