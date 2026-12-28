#ifndef AppVersion
  #define AppVersion "0.1.5"
#endif

[Setup]
AppId={{8E9B3F54-4C7D-4A2E-9F11-6C5B2D90A4E1}
AppName=Rivetline
AppVersion={#AppVersion}
AppPublisher=Rivetline
DefaultDirName={autopf}\Rivetline
DefaultGroupName=Rivetline
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
OutputDir=..\target\dist
OutputBaseFilename=Rivetline-v{#AppVersion}-windows-x86_64-setup
SetupIconFile=..\assets\icon\rivetline.ico
UninstallDisplayIcon={app}\rivetline.ico

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut"; GroupDescription: "Additional icons:"; Flags: unchecked

[Files]
Source: "..\target\dist\stage\rivetline.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\dist\stage\rivetline-cli.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\assets\icon\rivetline.ico"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\dist\stage\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\dist\stage\LICENSE-MIT"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\dist\stage\LICENSE-APACHE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\Rivetline"; Filename: "{app}\rivetline.exe"; IconFilename: "{app}\rivetline.ico"
Name: "{group}\Uninstall Rivetline"; Filename: "{uninstallexe}"
Name: "{autodesktop}\Rivetline"; Filename: "{app}\rivetline.exe"; IconFilename: "{app}\rivetline.ico"; Tasks: desktopicon

[Run]
Filename: "{app}\rivetline.exe"; Description: "Launch Rivetline"; Flags: nowait postinstall skipifsilent
