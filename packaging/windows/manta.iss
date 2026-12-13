#ifndef MyAppVersion
  #define MyAppVersion "0.1.0"
#endif
#ifndef BinDir
  #define BinDir "..\..\target\x86_64-pc-windows-msvc\release"
#endif
#ifndef OutputDir
  #define OutputDir "..\..\dist"
#endif
#ifndef IconPath
  #define IconPath "..\..\dist\manta.ico"
#endif

[Setup]
AppId={{8C73F2E4-4F6D-4B79-9E5F-3B2E7D8B6A91}
AppName=Manta
AppVersion={#MyAppVersion}
AppPublisher=Manta
AppPublisherURL=https://github.com/manta-db/manta
AppSupportURL=https://github.com/manta-db/manta/issues
DefaultDirName={autopf}\Manta
DefaultGroupName=Manta
AllowNoIcons=yes
LicenseFile=..\..\LICENSE
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=commandline dialog
OutputDir={#OutputDir}
OutputBaseFilename=manta-{#MyAppVersion}-windows-x86_64-setup
SetupIconFile={#IconPath}
UninstallDisplayIcon={app}\manta.ico
Compression=lzma2/ultra64
SolidCompression=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
WizardStyle=modern

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#BinDir}\manta-app.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinDir}\manta.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#IconPath}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\TRADEMARKS.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Manta"; Filename: "{app}\manta-app.exe"; IconFilename: "{app}\manta.ico"
Name: "{autodesktop}\Manta"; Filename: "{app}\manta-app.exe"; IconFilename: "{app}\manta.ico"; Tasks: desktopicon

[Run]
Filename: "{app}\manta-app.exe"; Description: "{cm:LaunchProgram,Manta}"; Flags: nowait postinstall skipifsilent
Filename: "{app}\manta-app.exe"; Flags: nowait runasoriginaluser; Check: ShouldRelaunch

[Code]
function ShouldRelaunch: Boolean;
begin
  Result := WizardSilent and (ExpandConstant('{param:RELAUNCH|0}') = '1');
end;
