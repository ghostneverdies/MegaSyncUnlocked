; Inno Setup script for MegaSyncUnlocked.
;
; Normally built by .github/workflows/release.yml. To build by hand:
;   dotnet publish -c Release -r win-x64 --self-contained false -o artifacts\publish
;   iscc /DAppVersion=1.0.0 /DPublishDir=%CD%\artifacts\publish packaging\MegaSyncUnlocked.iss
;
; The installer writes install.mutex into the install directory. UpdateService uses
; that file to tell an installed copy (update in place) from a portable copy
; (download the release ZIP and replace its own files). Portable ZIPs must not contain install.mutex.

#define AppName "MegaSyncUnlocked"
#define AppExe "MegaSyncUnlocked.exe"
#define AppPublisher "GHO5T"
#define AppUrl "https://github.com/ghostneverdies/MegaSyncUnlocked"
#ifndef AppVersion
  #define AppVersion "1.0.0"
#endif
#ifndef PublishDir
  #define PublishDir "..\artifacts\publish"
#endif

[Setup]
AppId={{5C1D7E42-9A3B-4F86-8E5D-2B7C4A1D9F63}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher={#AppPublisher}
AppPublisherURL={#AppUrl}
AppSupportURL={#AppUrl}/issues
AppUpdatesURL={#AppUrl}/releases
VersionInfoVersion={#AppVersion}
VersionInfoCompanyName={#AppPublisher}
VersionInfoProductName={#AppName}
VersionInfoDescription={#AppName} Setup
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
OutputDir=..\dist
; Fixed file name so releases/latest/download/MegaSyncUnlocked-Setup.exe always works.
OutputBaseFilename=MegaSyncUnlocked-Setup
SetupIconFile=..\Frontend\Assets\app.ico
UninstallDisplayIcon={app}\{#AppExe}
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
CloseApplications=yes
RestartApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "startup"; Description: "Start {#AppName} when I sign in to Windows"
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#PublishDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{group}\{#AppName}"; Filename: "{app}\{#AppExe}"
Name: "{group}\{cm:UninstallProgram,{#AppName}}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Tasks: desktopicon

[Registry]
; Added on a fresh install, and on interactive upgrades. Silent upgrades (the in-app updater)
; leave the entry alone so a user who turned startup off in Settings is not overridden.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "{#AppName}"; ValueData: """{app}\{#AppExe}"""; Flags: uninsdeletevalue; Tasks: startup; Check: ShouldSetStartup

[Run]
Filename: "{app}\{#AppExe}"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: nowait postinstall skipifsilent

[UninstallDelete]
Type: files; Name: "{app}\install.mutex"

[Code]
function ShouldSetStartup: Boolean;
begin
  Result := (not WizardSilent) or (not FileExists(ExpandConstant('{app}\install.mutex')));
end;

function HasDesktopRuntime8: Boolean;
var
  Names: TArrayOfString;
  I: Integer;
begin
  Result := False;
  if RegGetValueNames(HKLM64, 'SOFTWARE\dotnet\Setup\InstalledVersions\x64\sharedfx\Microsoft.WindowsDesktop.App', Names) then
    for I := 0 to GetArrayLength(Names) - 1 do
      if Pos('8.', Names[I]) = 1 then
      begin
        Result := True;
        Exit;
      end;
end;

function InitializeSetup: Boolean;
var
  ErrorCode: Integer;
begin
  Result := True;
  if (not WizardSilent) and (not HasDesktopRuntime8) then
  begin
    if MsgBox('{#AppName} needs the .NET 8 Desktop Runtime (x64), which was not found on this PC.' + #13#10#13#10 +
              'Open the download page now? You can finish this setup first and install the runtime afterwards.',
              mbConfirmation, MB_YESNO) = IDYES then
      ShellExec('open', 'https://dotnet.microsoft.com/download/dotnet/8.0', '', '', SW_SHOWNORMAL, ewNoWait, ErrorCode);
  end;
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  Marker: TStringList;
begin
  if CurStep = ssPostInstall then
  begin
    Marker := TStringList.Create;
    try
      Marker.Text := 'installed';
      Marker.SaveToFile(ExpandConstant('{app}\install.mutex'));
    finally
      Marker.Free;
    end;
  end;
end;
