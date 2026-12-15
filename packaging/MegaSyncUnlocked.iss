; Inno Setup script for MegaSyncUnlocked.
;
; Build the publish output first:
;   dotnet publish -c Release -r win-x64 --self-contained false
; Then compile this script with Inno Setup 6+:
;   iscc packaging\MegaSyncUnlocked.iss
;
; The installer writes install.mutex into the install directory. UpdateService uses
; that file to tell an installed copy (update in place) from a portable copy
; (download the release ZIP and replace its own files). Portable ZIPs must not contain install.mutex.

#define AppName "MegaSyncUnlocked"
#define AppExe "MegaSyncUnlocked.exe"
#ifndef AppVersion
  #define AppVersion "1.0.0"
#endif
#define PublishDir "..\bin\Release\net8.0-windows\publish"

[Setup]
; New product identity after the MegaSyncUnlocked rebrand. Installs side by side with any
; old "MegaSync Vault" build instead of silently upgrading it.
AppId={{5C1D7E42-9A3B-4F86-8E5D-2B7C4A1D9F63}
AppName={#AppName}
AppVersion={#AppVersion}
AppPublisher=MegaSyncUnlocked
DefaultDirName={autopf}\MegaSyncUnlocked
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
OutputDir=..\dist
OutputBaseFilename=MegaSyncUnlocked-Setup-{#AppVersion}
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
ArchitecturesInstallIn64BitMode=x64compatible
UninstallDisplayIcon={app}\{#AppExe}
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
CloseApplications=yes
RestartApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#PublishDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{group}\{#AppName}"; Filename: "{app}\{#AppExe}"
Name: "{group}\{cm:UninstallProgram,{#AppName}}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "{#AppName}"; ValueData: """{app}\{#AppExe}"""; Flags: uninsdeletevalue

[Run]
Filename: "{app}\{#AppExe}"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: nowait postinstall skipifsilent

[UninstallDelete]
Type: files; Name: "{app}\install.mutex"

[Code]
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
