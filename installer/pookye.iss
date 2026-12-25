; The installer of Pookye DM. The version comes from the build:
;   iscc /DAppVersion=0.1.0 installer\pookye.iss
; It takes target\release\pookye-dm.exe and writes to target\installer.

#ifndef AppVersion
  #error Give the version, as in /DAppVersion=0.1.0
#endif
#define AppName "Pookye DM"
#define AppExe "pookye-dm.exe"
; Windows wants plain numbers in the file version: 0.1.0-alpha.2 becomes 0.1.0.
#define NumbersEnd Pos("-", AppVersion)
#define Numbers NumbersEnd == 0 ? AppVersion : Copy(AppVersion, 1, NumbersEnd - 1)

[Setup]
; Never change this: it is how a newer version finds the older one.
AppId={{2311B435-B707-43D5-941E-806B3CE741F9}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher=DesiAmbani
AppPublisherURL=https://github.com/DesiAmbani/pookye-dm
VersionInfoVersion={#Numbers}
; The mutex in src/single.rs, held for as long as the app runs.
AppMutex=PookyeDownloadManager
; Only the person closes a running copy: downloads may be under way.
CloseApplications=no
PrivilegesRequired=lowest
DefaultDirName={localappdata}\Programs\Pookye DM
DisableProgramGroupPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
SetupIconFile=..\assets\pookye.ico
UninstallDisplayIcon={app}\{#AppExe}
WizardStyle=modern
SolidCompression=yes
OutputDir=..\target\installer
OutputBaseFilename=PookyeDM-setup-{#AppVersion}

[Messages]
SetupAppRunningError=Pookye DM is running.%n%nClose it first. If its icon is beside the clock, right-click that and choose Quit Pookye DM. Then click OK to continue, or Cancel to exit.%n%nUnfinished downloads carry on when the app opens again.
UninstallAppRunningError=Pookye DM is running.%n%nClose it first. If its icon is beside the clock, right-click that and choose Quit Pookye DM. Then click OK to continue, or Cancel to exit.

[Tasks]
Name: desktopicon; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "..\target\release\{#AppExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\extension\*"; DestDir: "{app}\extension"; Flags: ignoreversion recursesubdirs
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExe}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Tasks: desktopicon

[Run]
Filename: "{app}\{#AppExe}"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: nowait postinstall skipifsilent
; An update runs silently and was started from the app, so the app comes back.
Filename: "{app}\{#AppExe}"; Flags: nowait skipifnotsilent

; Written by the switch in the app's settings, not by this installer.
[Registry]
Root: HKCU; Subkey: "Software\Classes\Pookye.Torrent"; Flags: dontcreatekey uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Pookye.Magnet"; Flags: dontcreatekey uninsdeletekey
Root: HKCU; Subkey: "Software\Pookye Download Manager"; Flags: dontcreatekey uninsdeletekey
Root: HKCU; Subkey: "Software\RegisteredApplications"; ValueType: none; ValueName: "Pookye Download Manager"; Flags: dontcreatekey uninsdeletevalue
Root: HKCU; Subkey: "Software\Classes\.torrent\OpenWithProgids"; ValueType: none; ValueName: "Pookye.Torrent"; Flags: dontcreatekey uninsdeletevalue

[UninstallDelete]
Type: filesandordirs; Name: "{localappdata}\PookyeDM\tools"
Type: filesandordirs; Name: "{localappdata}\PookyeDM\update"
Type: dirifempty; Name: "{localappdata}\PookyeDM"

[Code]
{ An update starts this installer as the app closes, so it gets a moment to end
  before the question about a running copy comes up. }
function InitializeSetup(): Boolean;
var
  Tries: Integer;
begin
  Tries := 0;
  while WizardSilent and (Tries < 60) and CheckForMutexes('PookyeDownloadManager') do
  begin
    Sleep(250);
    Tries := Tries + 1;
  end;
  Result := True;
end;

{ Settings and history stay unless the person says otherwise. A silent uninstall keeps them. }
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Folder, Command: String;
begin
  if CurUninstallStep <> usPostUninstall then
    Exit;
  { Magnet links may belong to another program by now. }
  if RegQueryStringValue(HKCU, 'Software\Classes\magnet\shell\open\command', '', Command)
    and (Pos(Lowercase(ExpandConstant('{app}\pookye-dm.exe')), Lowercase(Command)) > 0) then
    RegDeleteKeyIncludingSubkeys(HKCU, 'Software\Classes\magnet');
  Folder := ExpandConstant('{userappdata}\PookyeDM');
  if DirExists(Folder) and (SuppressibleMsgBox('Remove your Pookye DM settings, download history and unfinished queue too?'
    + #13#10#13#10 + 'The files you downloaded stay either way.',
    mbConfirmation, MB_YESNO or MB_DEFBUTTON2, IDNO) = IDYES) then
    DelTree(Folder, True, True, True);
end;
