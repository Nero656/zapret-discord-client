#ifndef AppVersion
  #error AppVersion must be supplied by package.ps1
#endif
#ifndef StageDir
  #error StageDir must be supplied by package.ps1
#endif

[Setup]
AppId={{1C2A34E5-7B69-4252-9A2D-E51CDFF4A3A6}
AppName=Zapret Manager
AppVersion={#AppVersion}
AppPublisher=Zapret Manager project
VersionInfoVersion={#AppVersion}
VersionInfoDescription=Zapret Manager for Windows
VersionInfoProductName=Zapret Manager
DefaultDirName={localappdata}\Programs\Zapret Manager
DefaultGroupName=Zapret Manager
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
OutputDir=..\target\packages
OutputBaseFilename=zapret-manager-{#AppVersion}-windows-x64-setup
SetupIconFile=..\assets\zapret-manager.ico
UninstallDisplayIcon={app}\zapret-manager.exe
LicenseFile=..\LICENSE
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
RestartApplications=no

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"
Name: "ru"; MessagesFile: "compiler:Languages\Russian.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#StageDir}\zapret-manager.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\CHANGELOG.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\TASKS.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\WINDOWS-VERIFICATION.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\THIRD-PARTY-NOTICES.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\licenses\*"; DestDir: "{app}\licenses"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\Zapret Manager"; Filename: "{app}\zapret-manager.exe"
Name: "{autodesktop}\Zapret Manager"; Filename: "{app}\zapret-manager.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\zapret-manager.exe"; Description: "{cm:LaunchProgram,Zapret Manager}"; Flags: nowait postinstall skipifsilent

[Code]
procedure CurUninstallStepChanged(Step: TUninstallStep);
var
  Existing, ManagerCommand: String;
begin
  if Step = usUninstall then begin
    ManagerCommand := '"' + ExpandConstant('{app}\zapret-manager.exe') + '" ';
    if RegQueryStringValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run',
      'Zapret Manager', Existing) then begin
      if CompareText(Copy(Existing, 1, Length(ManagerCommand)), ManagerCommand) = 0 then
        RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', 'Zapret Manager');
    end;
  end;
end;
