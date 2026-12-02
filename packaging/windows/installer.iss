#define AppName "ImageResizerJ"
#define AppVersion "0.4.0"
#ifndef StageDir
  #define StageDir "C:\RustTarget\stage"
#endif
#define Clsid "{7D4B3C9E-5A1F-4E82-9B6A-3C8D1F2E4A50}"
#define ClsidPdfCompress "{7D4B3C9E-5A1F-4E82-9B6A-3C8D1F2E4A51}"

[Setup]
AppId={{7D4B3C9E-5A1F-4E82-9B6A-3C8D1F2E4A50}
AppName={#AppName}
AppVersion={#AppVersion}
AppPublisher={#AppName}
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=admin
OutputDir=..\..\dist
OutputBaseFilename=ImageResizerJ_Setup_{#AppVersion}
SetupIconFile=..\..\assets\icon.ico
UninstallDisplayIcon={app}\imageresizej.exe
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
ShowLanguageDialog=auto
ChangesAssociations=yes

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "russian"; MessagesFile: "compiler:Languages\Russian.isl"

[CustomMessages]
english.ShortcutComment=Image and PDF compression settings
russian.ShortcutComment=Настройки сжатия изображений и PDF
english.InstallCertMsg=Installing Explorer extension certificate...
russian.InstallCertMsg=Установка сертификата расширения Проводника...
english.RegisterMenuMsg=Registering Windows 11 context menu...
russian.RegisterMenuMsg=Регистрация контекстного меню Windows 11...
english.InstallCertFailMsg=Failed to install the Explorer extension certificate (code %1). The Windows 11 context menu may not appear.
russian.InstallCertFailMsg=Не удалось установить сертификат расширения Проводника (код %1). Пункт меню в Windows 11 может не появиться.
english.RegisterMenuFailMsg=Failed to register the Windows 11 context menu (code %1).
russian.RegisterMenuFailMsg=Не удалось зарегистрировать контекстное меню Windows 11 (код %1).
english.LaunchSettings=Open ImageResizerJ settings
russian.LaunchSettings=Открыть настройки ImageResizerJ

[Files]
Source: "{#StageDir}\imageresizej.exe"; DestDir: "{app}"; Flags: ignoreversion restartreplace
Source: "{#StageDir}\resizer-worker.exe"; DestDir: "{app}"; Flags: ignoreversion restartreplace
Source: "{#StageDir}\resizer_win_shell.dll"; DestDir: "{app}"; Flags: ignoreversion restartreplace uninsrestartdelete
Source: "{#StageDir}\pdfium.dll"; DestDir: "{app}"; Flags: ignoreversion restartreplace
Source: "{#StageDir}\icon-pdf.ico"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\icon-pdf-menu.ico"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\ImageResizerJ.msix"; DestDir: "{app}"; Flags: ignoreversion; Check: IsWindows11
Source: "{#StageDir}\ImageResizerJ.cer"; DestDir: "{app}"; Flags: ignoreversion; Check: IsWindows11

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\imageresizej.exe"; Comment: "{cm:ShortcutComment}"

[Registry]
Root: HKLM; Subkey: "SOFTWARE\Classes\CLSID\{{#Clsid}"; ValueType: string; ValueData: "ImageResizerJ Shell Extension"; Flags: uninsdeletekey; Check: IsWindows10OrOlder
Root: HKLM; Subkey: "SOFTWARE\Classes\CLSID\{{#Clsid}\InprocServer32"; ValueType: string; ValueData: "{app}\resizer_win_shell.dll"; Flags: uninsdeletekey; Check: IsWindows10OrOlder
Root: HKLM; Subkey: "SOFTWARE\Classes\CLSID\{{#Clsid}\InprocServer32"; ValueType: string; ValueName: "ThreadingModel"; ValueData: "Apartment"; Check: IsWindows10OrOlder

Root: HKLM; Subkey: "SOFTWARE\Classes\CLSID\{{#ClsidPdfCompress}"; ValueType: string; ValueData: "ImageResizerJ PDF Compress Extension"; Flags: uninsdeletekey; Check: IsWindows10OrOlder
Root: HKLM; Subkey: "SOFTWARE\Classes\CLSID\{{#ClsidPdfCompress}\InprocServer32"; ValueType: string; ValueData: "{app}\resizer_win_shell.dll"; Flags: uninsdeletekey; Check: IsWindows10OrOlder
Root: HKLM; Subkey: "SOFTWARE\Classes\CLSID\{{#ClsidPdfCompress}\InprocServer32"; ValueType: string; ValueName: "ThreadingModel"; ValueData: "Apartment"; Check: IsWindows10OrOlder

Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.jpg\shell\ImageResizerJ"; ValueType: string; ValueName: "ExplorerCommandHandler"; ValueData: "{{#Clsid}"; Flags: uninsdeletekey; Check: IsWindows10OrOlder
Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.jpg\shell\ImageResizerJ"; ValueType: string; ValueName: "MultiSelectModel"; ValueData: "Player"; Check: IsWindows10OrOlder
Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.jpg\shell\ImageResizerJ"; ValueType: string; ValueName: "CommandStateSync"; ValueData: ""; Check: IsWindows10OrOlder

Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.jpeg\shell\ImageResizerJ"; ValueType: string; ValueName: "ExplorerCommandHandler"; ValueData: "{{#Clsid}"; Flags: uninsdeletekey; Check: IsWindows10OrOlder
Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.jpeg\shell\ImageResizerJ"; ValueType: string; ValueName: "MultiSelectModel"; ValueData: "Player"; Check: IsWindows10OrOlder
Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.jpeg\shell\ImageResizerJ"; ValueType: string; ValueName: "CommandStateSync"; ValueData: ""; Check: IsWindows10OrOlder

Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.jpe\shell\ImageResizerJ"; ValueType: string; ValueName: "ExplorerCommandHandler"; ValueData: "{{#Clsid}"; Flags: uninsdeletekey; Check: IsWindows10OrOlder
Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.jpe\shell\ImageResizerJ"; ValueType: string; ValueName: "MultiSelectModel"; ValueData: "Player"; Check: IsWindows10OrOlder
Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.jpe\shell\ImageResizerJ"; ValueType: string; ValueName: "CommandStateSync"; ValueData: ""; Check: IsWindows10OrOlder

Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.jfif\shell\ImageResizerJ"; ValueType: string; ValueName: "ExplorerCommandHandler"; ValueData: "{{#Clsid}"; Flags: uninsdeletekey; Check: IsWindows10OrOlder
Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.jfif\shell\ImageResizerJ"; ValueType: string; ValueName: "MultiSelectModel"; ValueData: "Player"; Check: IsWindows10OrOlder
Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.jfif\shell\ImageResizerJ"; ValueType: string; ValueName: "CommandStateSync"; ValueData: ""; Check: IsWindows10OrOlder

Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.png\shell\ImageResizerJ"; ValueType: string; ValueName: "ExplorerCommandHandler"; ValueData: "{{#Clsid}"; Flags: uninsdeletekey; Check: IsWindows10OrOlder
Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.png\shell\ImageResizerJ"; ValueType: string; ValueName: "MultiSelectModel"; ValueData: "Player"; Check: IsWindows10OrOlder
Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.png\shell\ImageResizerJ"; ValueType: string; ValueName: "CommandStateSync"; ValueData: ""; Check: IsWindows10OrOlder

Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.webp\shell\ImageResizerJ"; ValueType: string; ValueName: "ExplorerCommandHandler"; ValueData: "{{#Clsid}"; Flags: uninsdeletekey; Check: IsWindows10OrOlder
Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.webp\shell\ImageResizerJ"; ValueType: string; ValueName: "MultiSelectModel"; ValueData: "Player"; Check: IsWindows10OrOlder
Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.webp\shell\ImageResizerJ"; ValueType: string; ValueName: "CommandStateSync"; ValueData: ""; Check: IsWindows10OrOlder

Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.heic\shell\ImageResizerJ"; ValueType: string; ValueName: "ExplorerCommandHandler"; ValueData: "{{#Clsid}"; Flags: uninsdeletekey; Check: IsWindows10OrOlder
Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.heic\shell\ImageResizerJ"; ValueType: string; ValueName: "MultiSelectModel"; ValueData: "Player"; Check: IsWindows10OrOlder
Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.heic\shell\ImageResizerJ"; ValueType: string; ValueName: "CommandStateSync"; ValueData: ""; Check: IsWindows10OrOlder

Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.heif\shell\ImageResizerJ"; ValueType: string; ValueName: "ExplorerCommandHandler"; ValueData: "{{#Clsid}"; Flags: uninsdeletekey; Check: IsWindows10OrOlder
Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.heif\shell\ImageResizerJ"; ValueType: string; ValueName: "MultiSelectModel"; ValueData: "Player"; Check: IsWindows10OrOlder
Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.heif\shell\ImageResizerJ"; ValueType: string; ValueName: "CommandStateSync"; ValueData: ""; Check: IsWindows10OrOlder

Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.hif\shell\ImageResizerJ"; ValueType: string; ValueName: "ExplorerCommandHandler"; ValueData: "{{#Clsid}"; Flags: uninsdeletekey; Check: IsWindows10OrOlder
Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.hif\shell\ImageResizerJ"; ValueType: string; ValueName: "MultiSelectModel"; ValueData: "Player"; Check: IsWindows10OrOlder
Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.hif\shell\ImageResizerJ"; ValueType: string; ValueName: "CommandStateSync"; ValueData: ""; Check: IsWindows10OrOlder

Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.avif\shell\ImageResizerJ"; ValueType: string; ValueName: "ExplorerCommandHandler"; ValueData: "{{#Clsid}"; Flags: uninsdeletekey; Check: IsWindows10OrOlder
Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.avif\shell\ImageResizerJ"; ValueType: string; ValueName: "MultiSelectModel"; ValueData: "Player"; Check: IsWindows10OrOlder
Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.avif\shell\ImageResizerJ"; ValueType: string; ValueName: "CommandStateSync"; ValueData: ""; Check: IsWindows10OrOlder

Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.bmp\shell\ImageResizerJ"; ValueType: string; ValueName: "ExplorerCommandHandler"; ValueData: "{{#Clsid}"; Flags: uninsdeletekey; Check: IsWindows10OrOlder
Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.bmp\shell\ImageResizerJ"; ValueType: string; ValueName: "MultiSelectModel"; ValueData: "Player"; Check: IsWindows10OrOlder
Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.bmp\shell\ImageResizerJ"; ValueType: string; ValueName: "CommandStateSync"; ValueData: ""; Check: IsWindows10OrOlder

Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.tif\shell\ImageResizerJ"; ValueType: string; ValueName: "ExplorerCommandHandler"; ValueData: "{{#Clsid}"; Flags: uninsdeletekey; Check: IsWindows10OrOlder
Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.tif\shell\ImageResizerJ"; ValueType: string; ValueName: "MultiSelectModel"; ValueData: "Player"; Check: IsWindows10OrOlder
Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.tif\shell\ImageResizerJ"; ValueType: string; ValueName: "CommandStateSync"; ValueData: ""; Check: IsWindows10OrOlder

Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.tiff\shell\ImageResizerJ"; ValueType: string; ValueName: "ExplorerCommandHandler"; ValueData: "{{#Clsid}"; Flags: uninsdeletekey; Check: IsWindows10OrOlder
Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.tiff\shell\ImageResizerJ"; ValueType: string; ValueName: "MultiSelectModel"; ValueData: "Player"; Check: IsWindows10OrOlder
Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.tiff\shell\ImageResizerJ"; ValueType: string; ValueName: "CommandStateSync"; ValueData: ""; Check: IsWindows10OrOlder

Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.pdf\shell\ImageResizerJ"; ValueType: string; ValueName: "ExplorerCommandHandler"; ValueData: "{{#Clsid}"; Flags: uninsdeletekey; Check: IsWindows10OrOlder
Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.pdf\shell\ImageResizerJ"; ValueType: string; ValueName: "MultiSelectModel"; ValueData: "Player"; Check: IsWindows10OrOlder
Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.pdf\shell\ImageResizerJ"; ValueType: string; ValueName: "CommandStateSync"; ValueData: ""; Check: IsWindows10OrOlder

Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.pdf\shell\ImageResizerJPdfCompress"; ValueType: string; ValueName: "ExplorerCommandHandler"; ValueData: "{{#ClsidPdfCompress}"; Flags: uninsdeletekey; Check: IsWindows10OrOlder
Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.pdf\shell\ImageResizerJPdfCompress"; ValueType: string; ValueName: "MultiSelectModel"; ValueData: "Player"; Check: IsWindows10OrOlder
Root: HKLM; Subkey: "SOFTWARE\Classes\SystemFileAssociations\.pdf\shell\ImageResizerJPdfCompress"; ValueType: string; ValueName: "CommandStateSync"; ValueData: ""; Check: IsWindows10OrOlder

[Run]
Filename: "{app}\imageresizej.exe"; Description: "{cm:LaunchSettings}"; Flags: nowait postinstall skipifsilent runasoriginaluser

[UninstallRun]
Filename: "{sys}\WindowsPowerShell\v1.0\powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -Command ""Get-AppxPackage -AllUsers -Name ImageResizerJ -ErrorAction SilentlyContinue | ForEach-Object {{ Remove-AppxPackage -Package $_.PackageFullName -AllUsers -ErrorAction SilentlyContinue; Remove-AppxPackage -Package $_.PackageFullName -ErrorAction SilentlyContinue }; Get-AppxPackage -Name ImageResizerJ -ErrorAction SilentlyContinue | Remove-AppxPackage -ErrorAction SilentlyContinue"""; RunOnceId: "RemoveAppx"; Flags: runhidden waituntilterminated; Check: IsWindows11
Filename: "{sys}\WindowsPowerShell\v1.0\powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -Command ""Get-ChildItem Cert:\LocalMachine\Root | Where-Object {{ $_.Subject -eq 'CN=ImageResizerJ' } | Remove-Item -ErrorAction SilentlyContinue"""; RunOnceId: "RemoveCert"; Flags: runhidden waituntilterminated; Check: IsWindows11
Filename: "{sys}\WindowsPowerShell\v1.0\powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -Command ""Get-ChildItem -Path ($env:SystemDrive + '\Users\*\AppData\Local\ImageResizerJ\data\webview*') -Directory -ErrorAction SilentlyContinue | Remove-Item -Recurse -Force -ErrorAction SilentlyContinue"""; RunOnceId: "RemoveWebViewCache"; Flags: runhidden waituntilterminated

[Code]
function IsWindows11: Boolean;
var
  Version: TWindowsVersion;
begin
  GetWindowsVersionEx(Version);
  Result := (Version.Major > 10) or ((Version.Major = 10) and (Version.Build >= 22000));
end;

function IsWindows10OrOlder: Boolean;
begin
  Result := not IsWindows11;
end;

function GetPsAppPath: String;
begin
  Result := ExpandConstant('{app}');
  StringChangeEx(Result, '''', '''''', True);
end;

procedure DeleteLegacyExt(const Ext: String);
begin
  RegDeleteKeyIncludingSubkeys(HKLM, 'SOFTWARE\Classes\SystemFileAssociations\' + Ext + '\shell\ImageResizerJ');
end;

procedure CleanupLegacyWin10Registry;
begin
  RegDeleteKeyIncludingSubkeys(HKLM, 'SOFTWARE\Classes\CLSID\{#Clsid}');
  RegDeleteKeyIncludingSubkeys(HKLM, 'SOFTWARE\Classes\CLSID\{#ClsidPdfCompress}');
  RegDeleteKeyIncludingSubkeys(HKLM, 'SOFTWARE\Classes\SystemFileAssociations\.pdf\shell\ImageResizerJPdfCompress');
  DeleteLegacyExt('.jpg');
  DeleteLegacyExt('.jpeg');
  DeleteLegacyExt('.jpe');
  DeleteLegacyExt('.jfif');
  DeleteLegacyExt('.png');
  DeleteLegacyExt('.webp');
  DeleteLegacyExt('.heic');
  DeleteLegacyExt('.heif');
  DeleteLegacyExt('.hif');
  DeleteLegacyExt('.avif');
  DeleteLegacyExt('.bmp');
  DeleteLegacyExt('.tif');
  DeleteLegacyExt('.tiff');
  DeleteLegacyExt('.pdf');
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  PsExe, PsAppPath, Params: String;
  ResultCode: Integer;
  Ok: Boolean;
begin
  if (CurStep = ssPostInstall) and IsWindows11 then
  begin
    CleanupLegacyWin10Registry;

    PsExe := ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe');
    PsAppPath := GetPsAppPath;

    WizardForm.StatusLabel.Caption := CustomMessage('InstallCertMsg');
    Params := '-NoProfile -ExecutionPolicy Bypass -Command "$ErrorActionPreference = ''Stop''; Import-Certificate -FilePath ''' + PsAppPath + '\ImageResizerJ.cer'' -CertStoreLocation ''Cert:\LocalMachine\Root'' | Out-Null"';
    Ok := Exec(PsExe, Params, '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    if (not Ok) or (ResultCode <> 0) then
    begin
      if not Ok then ResultCode := -1;
      SuppressibleMsgBox(
        FmtMessage(CustomMessage('InstallCertFailMsg'), [IntToStr(ResultCode)]),
        mbError, MB_OK, IDOK);
    end;

    WizardForm.StatusLabel.Caption := CustomMessage('RegisterMenuMsg');
    Params := '-NoProfile -ExecutionPolicy Bypass -Command "$ErrorActionPreference = ''Stop''; Get-AppxPackage -Name ImageResizerJ -ErrorAction SilentlyContinue | Remove-AppxPackage -ErrorAction SilentlyContinue; Add-AppxPackage -Path ''' + PsAppPath + '\ImageResizerJ.msix'' -ExternalLocation ''' + PsAppPath + '''"';
    Ok := ExecAsOriginalUser(PsExe, Params, '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    if (not Ok) or (ResultCode <> 0) then
    begin
      if not Ok then ResultCode := -1;
      SuppressibleMsgBox(
        FmtMessage(CustomMessage('RegisterMenuFailMsg'), [IntToStr(ResultCode)]),
        mbError, MB_OK, IDOK);
    end;
  end;
end;