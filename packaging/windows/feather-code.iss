; Inno Setup script. Run it through package.ps1, which passes the defines:
;   AppVersion, NumericVersion (digits and dots only), StageDir, OutDir

[Setup]
; Never change AppId: it is how upgrades find the previous install.
AppId={{495B28A3-981A-42AC-9C1E-6BB6C72F0E72}
AppName=feather-code
AppVersion={#AppVersion}
AppPublisher=feather-code contributors
AppPublisherURL=https://github.com/MasonEG/feather-code
VersionInfoVersion={#NumericVersion}
; Per user by default; "setup.exe /ALLUSERS" installs for everyone.
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=commandline
DefaultDirName={autopf}\feather-code
DisableProgramGroupPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir={#OutDir}
OutputBaseFilename=feather-code-{#AppVersion}-windows-x86_64-setup
SetupIconFile=feather-code.ico
UninstallDisplayIcon={app}\feather-code.ico
Compression=lzma2
SolidCompression=yes
WizardStyle=modern

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#StageDir}\feather-code.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\LICENSE.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\README.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "feather-code.ico"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\feather-code"; Filename: "{app}\feather-code.exe"; IconFilename: "{app}\feather-code.ico"
Name: "{autodesktop}\feather-code"; Filename: "{app}\feather-code.exe"; IconFilename: "{app}\feather-code.ico"; Tasks: desktopicon
