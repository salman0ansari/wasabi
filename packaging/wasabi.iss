; The Windows setup program: for one person, without administrator rights.
; windows.ps1 gives Version, Stage and Icon.

[Setup]
AppId={{6F0C2D9E-8B3A-4F57-9C1E-2A7D5B4E90F3}
AppName=wasabi
AppVersion={#Version}
AppVerName=wasabi {#Version}
AppPublisher=wasabi (unofficial)
PrivilegesRequired=lowest
DefaultDirName={localappdata}\Programs\wasabi
DisableDirPage=yes
DisableProgramGroupPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
SetupIconFile={#Icon}
UninstallDisplayIcon={app}\wasabi.exe
UninstallDisplayName=wasabi
CloseApplications=yes
WizardStyle=modern

[Messages]
ConfirmUninstall=Remove %1? Your chats are kept, and are there if you install it again.

[Files]
Source: "{#Stage}\*"; DestDir: "{app}"; Flags: recursesubdirs ignoreversion

[Icons]
Name: "{userprograms}\wasabi"; Filename: "{app}\wasabi.exe"

[Registry]
; wasabi notes itself here so Windows shows its notifications; forget it again.
Root: HKCU; Subkey: "Software\Classes\AppUserModelId\wasabi"; Flags: dontcreatekey uninsdeletekey

[Run]
Filename: "{app}\wasabi.exe"; Description: "Start wasabi"; Flags: nowait postinstall skipifsilent
