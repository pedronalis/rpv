; rpv for Windows: the per-user setup that rpv-setup.exe runs silently and draws itself.
; ISCC /DAppVersion=x.y.z /DStage=<folder with rpv.exe, models, rpv.conf, rpv.ico> rpv.iss

#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif
#ifndef Stage
  #define Stage "stage"
#endif

[Setup]
AppId={{6B0F2D4E-9A57-4C1B-8E3A-52D7C1A0F7E1}
AppName=rpv
AppVersion={#AppVersion}
AppVerName=rpv
AppPublisher=Pedro Guina Saltareli
VersionInfoVersion={#AppVersion}
DefaultDirName={autopf}\rpv
DisableDirPage=yes
DisableProgramGroupPage=yes
DisableWelcomePage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
ShowLanguageDialog=no
LanguageDetectionMethod=uilanguage
ChangesAssociations=yes
CloseApplications=yes
SetupIconFile={#Stage}\rpv.ico
UninstallDisplayIcon={app}\bin\rpv.exe
OutputDir=out
OutputBaseFilename=rpv-inno
Compression=lzma2/ultra64
SolidCompression=yes

[Languages]
Name: "pt"; MessagesFile: "compiler:Languages\BrazilianPortuguese.isl"
Name: "en"; MessagesFile: "compiler:Default.isl"
Name: "ja"; MessagesFile: "compiler:Languages\Japanese.isl"
Name: "zh"; MessagesFile: "compiler:Languages\ChineseSimplified.isl"

[Files]
Source: "{#Stage}\rpv.exe"; DestDir: "{app}\bin"; Flags: ignoreversion
Source: "{#Stage}\models\*"; DestDir: "{app}\share\rpv\models"; Flags: ignoreversion recursesubdirs createallsubdirs
; Refresh the packaged base on upgrade and leave the user's overrides intact.
Source: "{#Stage}\rpv.conf"; DestDir: "{app}\share\rpv"; Flags: ignoreversion
Source: "{#Stage}\rpv.conf"; DestDir: "{userappdata}\rpv"; Flags: onlyifdoesntexist uninsneveruninstall

[InstallDelete]
; Remove retired neural model files on upgrade so old weights do not linger.
Type: files; Name: "{app}\share\rpv\models\rpv-restore2x-anime-v1.rpvnn"
Type: files; Name: "{app}\share\rpv\models\camflow-v1.json"
Type: files; Name: "{app}\share\rpv\models\cam_head.rpvnn"
Type: files; Name: "{app}\share\rpv\models\cam_block0.rpvnn"
Type: files; Name: "{app}\share\rpv\models\cam_block1.rpvnn"
Type: files; Name: "{app}\share\rpv\models\cam_block2.rpvnn"
Type: files; Name: "{app}\share\rpv\models\cam_block3.rpvnn"

[Icons]
Name: "{autoprograms}\rpv"; Filename: "{app}\bin\rpv.exe"
Name: "{autodesktop}\rpv"; Filename: "{app}\bin\rpv.exe"; Check: not IsRpvUpdate

; "Open with" for the containers the player reads, and the same list under the app's
; capabilities, so Settings > Default apps has a page for rpv. The choice stays with the person.
#define Ext(e) \
  "Root: HKA; Subkey: ""Software\Classes\" + e + "\OpenWithProgids""; ValueType: string; ValueName: ""rpv.video""; ValueData: """"; Flags: uninsdeletevalue" + NewLine + \
  "Root: HKA; Subkey: ""Software\Classes\Applications\rpv.exe\SupportedTypes""; ValueType: string; ValueName: """ + e + """; ValueData: """"" + NewLine + \
  "Root: HKA; Subkey: ""Software\rpv\Capabilities\FileAssociations""; ValueType: string; ValueName: """ + e + """; ValueData: ""rpv.video""" + NewLine

[Registry]
Root: HKA; Subkey: "Software\Classes\rpv.video"; ValueType: string; ValueName: ""; ValueData: "rpv"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\rpv.video\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\bin\rpv.exe,0"
Root: HKA; Subkey: "Software\Classes\rpv.video\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\bin\rpv.exe"" ""%1"""
Root: HKA; Subkey: "Software\Classes\Applications\rpv.exe"; ValueType: string; ValueName: "FriendlyAppName"; ValueData: "rpv"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\Applications\rpv.exe\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\bin\rpv.exe"" ""%1"""
Root: HKA; Subkey: "Software\rpv"; Flags: uninsdeletekeyifempty
Root: HKA; Subkey: "Software\rpv\Capabilities"; ValueType: string; ValueName: "ApplicationName"; ValueData: "rpv"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\rpv\Capabilities"; ValueType: string; ValueName: "ApplicationDescription"; ValueData: "rpv"
Root: HKA; Subkey: "Software\rpv\Capabilities"; ValueType: string; ValueName: "ApplicationIcon"; ValueData: "{app}\bin\rpv.exe,0"
Root: HKA; Subkey: "Software\RegisteredApplications"; ValueType: string; ValueName: "rpv"; ValueData: "Software\rpv\Capabilities"; Flags: uninsdeletevalue
#emit Ext(".mkv") + Ext(".mp4") + Ext(".m4v") + Ext(".avi") + Ext(".mov") + Ext(".webm") + Ext(".ts") + Ext(".m2ts") + Ext(".mts") + Ext(".mpg") + Ext(".mpeg") + Ext(".vob") + Ext(".wmv") + Ext(".asf") + Ext(".flv") + Ext(".ogv") + Ext(".mka") + Ext(".mp3") + Ext(".flac") + Ext(".ogg") + Ext(".oga") + Ext(".opus") + Ext(".m4a") + Ext(".m4b") + Ext(".aac") + Ext(".wav") + Ext(".ape") + Ext(".wv") + Ext(".tta") + Ext(".dsf") + Ext(".dff") + Ext(".amr") + Ext(".awb") + Ext(".wma") + Ext(".aif") + Ext(".aiff") + Ext(".ac3") + Ext(".dts") + Ext(".mp2") + Ext(".3gp") + Ext(".eac3")

[Code]
var
  ProgressWnd: Integer;
  LastPercent: Integer;

function IsRpvUpdate: Boolean;
begin
  Result := ExpandConstant('{param:RPVUPDATE|0}') = '1';
end;

function InitializeSetup(): Boolean;
begin
  // rpv-setup.exe passes its window; the progress goes there as WM_APP + 1.
  ProgressWnd := StrToIntDef(ExpandConstant('{param:RPVHWND|0}'), 0);
  LastPercent := -1;
  Result := True;
end;

procedure CurInstallProgressChanged(CurProgress, MaxProgress: Integer);
var
  Percent: Integer;
begin
  if ProgressWnd <> 0 then
    PostMessage(ProgressWnd, $8001, CurProgress, MaxProgress);
  if MaxProgress > 0 then
  begin
    // The units are Inno's own (about 64 KB each here), so the product stays small.
    Percent := CurProgress * 100 div MaxProgress;
    if Percent <> LastPercent then
    begin
      LastPercent := Percent;
      Log(Format('rpv progress %d of %d', [CurProgress, MaxProgress]));
    end;
  end;
end;
