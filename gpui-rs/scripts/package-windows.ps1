<#
.SYNOPSIS
    Package the native Rust GPUI Zinc app for Windows (win-x64).
.DESCRIPTION
    1. Runs bundle-standalone.ps1 -Release to produce a 100% Bun-free/Node-free gpui-rs/dist/zinc/.
    2. Writes build version metadata (version.txt).
    3. Optionally signs zinc-gpui.exe using signtool when $env:ZN_SIGN_CERT is set.
    4. Creates portable archive Zinc-<version>-win-x64.zip + .sha256 + .version.
    5. Generates a per-user Inno Setup .iss script (%LOCALAPPDATA%\Programs\Zinc, no admin required,
       keeps user library & unreadable library.json / root storage on uninstall matching commit 7c4cb63b).
    6. Compiles Zinc-<version>-win-x64-setup.exe with ISCC.exe if installed (and optionally signs it)
       + writes .sha256 + .version metadata.
#>
[CmdletBinding()]
param(
    [string]$Version = "",
    [switch]$Offline,
    [switch]$SkipBuild,
    [string]$OutDir = ""
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$GpuiRsRoot = Split-Path -Parent $ScriptDir
$RepoRoot = Split-Path -Parent $GpuiRsRoot
$BundleScript = Join-Path $ScriptDir "bundle-standalone.ps1"
$BundleDir = Join-Path $GpuiRsRoot "dist\zinc"

if (-not $OutDir) {
    $OutDir = Join-Path $GpuiRsRoot "dist\release"
}

# 1. Resolve version and build stamp (<version>+<short-sha>-<yyyymmdd>)
if (-not $Version) {
    if ($env:ZN_RELEASE) {
        $Version = $env:ZN_RELEASE.Trim()
    } else {
        $cargoToml = Get-Content -LiteralPath (Join-Path $GpuiRsRoot "Cargo.toml") -Raw
        if ($cargoToml -match '(?m)^version\s*=\s*"([^"]+)"') {
            $Version = $Matches[1]
        } else {
            $Version = "0.1.0"
        }
    }
}
$Version = $Version.TrimStart("v")

$GitSha = "00000000"
try {
    $shaOut = & git -C $RepoRoot rev-parse --short=8 HEAD 2>$null
    if ($LASTEXITCODE -eq 0 -and $shaOut) {
        $GitSha = $shaOut.Trim()
    }
} catch {
    # git unavailable in source tarball; keep default sha
}
$BuildDate = (Get-Date).ToUniversalTime().ToString("yyyyMMdd")
$BuildStamp = "$Version+$GitSha-$BuildDate"

$NumParts = @($Version -split '[^0-9]+' | Where-Object { $_ -ne "" })
while ($NumParts.Count -lt 4) { $NumParts += "0" }
$NumVersion = ($NumParts[0..3] -join ".")

Write-Host "[package-windows] Version: $Version (stamp: $BuildStamp)" -ForegroundColor Cyan

# 2. Stage standalone distribution via bundle-standalone.ps1 -Release
$bundleParams = @{ Release = $true }
if ($Offline) { $bundleParams["Offline"] = $true }
if ($SkipBuild) { $bundleParams["SkipBuild"] = $true }
& $BundleScript @bundleParams

$ExePath = Join-Path $BundleDir "zinc-gpui.exe"
if (-not (Test-Path -LiteralPath $ExePath -PathType Leaf)) {
    throw "Expected zinc-gpui.exe not found at: $ExePath"
}

# Write version stamp into staged bundle
Set-Content -LiteralPath (Join-Path $BundleDir "version.txt") -Value $BuildStamp -Encoding UTF8 -NoNewline

# Helper: optional Authenticode signing via signtool
function Invoke-OptionalCodeSign {
    param([Parameter(Mandatory = $true)][string]$TargetFile)

    if (-not $env:ZN_SIGN_CERT) {
        return
    }
    $signtool = Get-Command "signtool.exe" -ErrorAction SilentlyContinue
    if (-not $signtool) {
        $kitCandidates = @(
            Get-ChildItem -Path "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\signtool.exe" -ErrorAction SilentlyContinue |
            Sort-Object FullName -Descending
        )
        if ($kitCandidates.Count -gt 0) {
            $signtool = $kitCandidates[0].FullName
        }
    } else {
        $signtool = $signtool.Source
    }
    if (-not $signtool) {
        throw "ZN_SIGN_CERT is set, but signtool.exe was not found on PATH or in Windows Kits."
    }

    $timestampUrl = if ($env:ZN_SIGN_TIMESTAMP) { $env:ZN_SIGN_TIMESTAMP } else { "http://timestamp.digicert.com" }
    $signArgs = @("sign", "/fd", "SHA256", "/tr", $timestampUrl, "/td", "SHA256")
    if (Test-Path -LiteralPath $env:ZN_SIGN_CERT -PathType Leaf) {
        $signArgs += @("/f", $env:ZN_SIGN_CERT)
        if ($env:ZN_SIGN_PASSWORD) {
            $signArgs += @("/p", $env:ZN_SIGN_PASSWORD)
        }
    } else {
        # Certificate thumbprint / subject from Windows certificate store
        $signArgs += @("/sha1", $env:ZN_SIGN_CERT)
    }
    $signArgs += $TargetFile

    Write-Host "[package-windows] Signing $(Split-Path -Leaf $TargetFile) with signtool..."
    & $signtool @signArgs
    if ($LASTEXITCODE -ne 0) {
        throw "signtool failed with exit code $LASTEXITCODE for $TargetFile"
    }
}

function Write-ArtifactMetadata {
    param(
        [Parameter(Mandatory = $true)][string]$ArtifactPath,
        [Parameter(Mandatory = $true)][string]$Stamp
    )
    $hash = (Get-FileHash -LiteralPath $ArtifactPath -Algorithm SHA256).Hash.ToLowerInvariant()
    $leaf = Split-Path -Leaf $ArtifactPath
    Set-Content -LiteralPath "$ArtifactPath.sha256" -Value "$hash  $leaf" -Encoding Ascii
    Set-Content -LiteralPath "$ArtifactPath.version" -Value $Stamp -Encoding Ascii
    Write-Host "[package-windows] SHA-256 ($leaf): $hash"
}

Invoke-OptionalCodeSign -TargetFile $ExePath

# 3. Prepare output directory & create portable ZIP
New-Item -ItemType Directory -Path $OutDir -Force | Out-Null
$ZipName = "Zinc-$Version-win-x64.zip"
$ZipPath = Join-Path $OutDir $ZipName
if (Test-Path -LiteralPath $ZipPath) {
    Remove-Item -LiteralPath $ZipPath -Force
}

Write-Host "[package-windows] Creating portable archive: $ZipPath"
Compress-Archive -Path (Join-Path $BundleDir "*") -DestinationPath $ZipPath -CompressionLevel Optimal
Write-ArtifactMetadata -ArtifactPath $ZipPath -Stamp $BuildStamp

# 4. Generate Inno Setup (.iss) script (per-user %LOCALAPPDATA%\Programs\Zinc, no admin, preserves user data)
$IconPath = Join-Path $BundleDir "vendor\icon.ico"
if (-not (Test-Path -LiteralPath $IconPath -PathType Leaf)) {
    $IconPath = Join-Path $RepoRoot "gpui-ui\assets\icon.ico"
}
$SetupBaseName = "Zinc-$Version-win-x64-setup"
$IssPath = Join-Path $OutDir "Zinc-$Version-win-x64.iss"
$SetupIconLine = if (Test-Path -LiteralPath $IconPath -PathType Leaf) { "SetupIconFile=$IconPath" } else { "; SetupIconFile omitted (icon.ico not found)" }

$IssContent = @"
; Auto-generated by gpui-rs/scripts/package-windows.ps1
; Per-user installer (%LOCALAPPDATA%\Programs\Zinc), no admin privileges required.
; Uninstall NEVER deletes user libraries (*.sqlite*, *.db), keeps unreadable library.json
; and its folders, and protects root storage\ attachments (matching commit 7c4cb63b).

[Setup]
AppId={{C4D2B7A0-5E31-4F68-9A1B-3D8E6F20A5C7}
AppName=Zinc
AppVersion=$BuildStamp
AppPublisher=Zinc
VersionInfoVersion=$NumVersion
VersionInfoProductName=Zinc
VersionInfoDescription=Zinc Reference Manager Setup
DefaultDirName={userpf}\Zinc
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
SetupArchitecture=x64
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
WizardStyle=modern
$SetupIconLine
UninstallDisplayIcon={app}\vendor\icon.ico
UninstallDisplayName=Zinc
OutputDir=$OutDir
OutputBaseFilename=$SetupBaseName
Compression=lzma2/max
SolidCompression=yes
CloseApplications=no
RestartIfNeededByRun=no

[Tasks]
Name: "desktopicon"; Description: "Create a &desktop shortcut"; Flags: unchecked

[InstallDelete]
; Drop previous program folders and legacy Bun AOT binaries when upgrading in place
Type: filesandordirs; Name: "{app}\vendor"
Type: filesandordirs; Name: "{app}\reader-host"
Type: filesandordirs; Name: "{app}\note-host"
Type: filesandordirs; Name: "{app}\pdfium-licenses"
Type: files; Name: "{app}\zotero-next-gpui.exe"
Type: files; Name: "{app}\zhw.exe"
Type: files; Name: "{app}\zn_pdf.dll"

[Files]
Source: "$BundleDir\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{userprograms}\Zinc"; Filename: "{app}\zinc-gpui.exe"; WorkingDir: "{app}"; IconFilename: "{app}\vendor\icon.ico"; Comment: "Your reference library"
Name: "{userdesktop}\Zinc"; Filename: "{app}\zinc-gpui.exe"; WorkingDir: "{app}"; IconFilename: "{app}\vendor\icon.ico"; Tasks: desktopicon

[Run]
Filename: "{app}\zinc-gpui.exe"; Description: "Launch Zinc"; WorkingDir: "{app}"; Flags: nowait postinstall skipifsilent
Filename: "{app}\zinc-gpui.exe"; WorkingDir: "{app}"; Flags: nowait; Check: CmdLineParamExists('/ZNRELAUNCH')

[Code]
type
  TIntArray = array of Integer;

var
  RemoveSettings: Boolean;
  ProtectedLibDir: string;
  ProtectAllFolders: Boolean;
  RootStorageDir: string;

function GetParam(const Name: string): string;
var
  i: Integer;
  S, P: string;
begin
  Result := '';
  P := '/' + Uppercase(Name);
  for i := 1 to ParamCount do
  begin
    S := ParamStr(i);
    if CompareText(Copy(S, 1, Length(P) + 1), P + '=') = 0 then begin Result := Copy(S, Length(P) + 2, MaxInt); Exit; end;
    if CompareText(S, P) = 0 then begin Result := '1'; Exit; end;
  end;
end;

function CmdLineParamExists(const Name: string): Boolean;
begin
  Result := GetParam(Copy(Name, 2, MaxInt)) <> '';
end;

function IsSilentRun: Boolean;
begin
  if IsUninstaller then Result := UninstallSilent else Result := WizardSilent;
end;

function FindProcesses(const ExeName, UnderDir: string): TIntArray;
var
  Loc, Svc, Res, Obj, Pth: Variant;
  i, n, k: Integer;
  Path: string;
begin
  SetArrayLength(Result, 0);
  try
    Loc := CreateOleObject('WbemScripting.SWbemLocator');
    Svc := Loc.ConnectServer('.', 'root\cimv2');
    Res := Svc.ExecQuery('SELECT ProcessId, ExecutablePath FROM Win32_Process WHERE Name = ''' + ExeName + '''');
    n := Res.Count;
    for i := 0 to n - 1 do
    begin
      Obj := Res.ItemIndex(i);
      Pth := Obj.ExecutablePath;
      if VarIsNull(Pth) or VarIsEmpty(Pth) then Path := '' else Path := Pth;
      if (UnderDir = '') or (Pos(Lowercase(UnderDir) + '\', Lowercase(Path)) = 1) then
      begin
        k := GetArrayLength(Result);
        SetArrayLength(Result, k + 1);
        Result[k] := Obj.ProcessId;
      end;
    end;
  except
    Log('process query failed: ' + GetExceptionMessage);
  end;
end;

function AppRunning(const Dir: string): Boolean;
begin
  Result := (GetArrayLength(FindProcesses('zinc-gpui.exe', Dir)) > 0) or
            (GetArrayLength(FindProcesses('zotero-next-gpui.exe', Dir)) > 0) or
            (GetArrayLength(FindProcesses('zhw.exe', Dir)) > 0);
end;

procedure CloseAppGracefully(const Dir: string);
var
  Pids: TIntArray;
  Names: array[0..2] of string;
  nIdx, i, rc, waited: Integer;
begin
  Names[0] := 'zinc-gpui.exe';
  Names[1] := 'zotero-next-gpui.exe';
  Names[2] := 'zhw.exe';
  for nIdx := 0 to 2 do
  begin
    Pids := FindProcesses(Names[nIdx], Dir);
    for i := 0 to GetArrayLength(Pids) - 1 do
      Exec(ExpandConstant('{sys}\taskkill.exe'), '/PID ' + IntToStr(Pids[i]), '', SW_HIDE, ewWaitUntilTerminated, rc);
  end;
  waited := 0;
  while AppRunning(Dir) and (waited < 15000) do begin Sleep(500); waited := waited + 500; end;
end;

function EnsureAppClosed(const Dir: string): string;
begin
  Result := '';
  while AppRunning(Dir) do
  begin
    if IsSilentRun then
    begin
      CloseAppGracefully(Dir);
      if AppRunning(Dir) then Result := 'Zinc is running and did not close. Close it and run this again.';
      Exit;
    end;
    if MsgBox('Zinc is running.' + #13#10#13#10 + 'Click OK to close it now, or Cancel to stop.', mbConfirmation, MB_OKCANCEL) <> IDOK then
    begin
      Result := 'Zinc is running. Close it and run this again.';
      Exit;
    end;
    CloseAppGracefully(Dir);
  end;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  Result := EnsureAppClosed(ExpandConstant('{app}'));
end;

function InitializeUninstall(): Boolean;
var
  Msg: string;
begin
  Result := False;
  Msg := EnsureAppClosed(ExpandConstant('{app}'));
  if Msg <> '' then begin if not UninstallSilent then MsgBox(Msg, mbError, MB_OK); Exit; end;
  if UninstallSilent then
    RemoveSettings := GetParam('REMOVEDATA') <> ''
  else
    RemoveSettings := MsgBox('Also remove your Zinc settings and logs?' + #13#10#13#10 +
                             'Your library and PDF attachments are never removed. Choose No to keep everything.',
                             mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES;
  Result := True;
end;

function ReadLibraryJsonPath(const Json: string; var Path: string): Boolean;
var
  I, N: Integer;
  C: Char;
begin
  Result := False;
  Path := '';
  I := Pos('"path"', Json);
  if I = 0 then Exit;
  I := I + 6;
  N := Length(Json);
  while (I <= N) and (Json[I] <> '"') and (Json[I] <> 'n') and (Json[I] <> '{') and (Json[I] <> '}') do I := I + 1;
  if (I > N) or (Json[I] <> '"') then Exit;
  I := I + 1;
  while I <= N do
  begin
    C := Json[I];
    if C = '"' then begin Result := Path <> ''; Exit; end;
    if C = '\' then
    begin
      I := I + 1;
      if I > N then Exit;
      C := Json[I];
      if C = 'u' then begin Path := ''; Exit; end;
    end;
    Path := Path + C;
    I := I + 1;
  end;
  Path := '';
end;

procedure LoadLibraryProtection(const SettingsDir: string);
var
  Json, Path: string;
  Lines: TArrayOfString;
  K: Integer;
  Loaded: Boolean;
begin
  ProtectedLibDir := '';
  ProtectAllFolders := False;
  if not FileExists(SettingsDir + '\library.json') then Exit;
  Loaded := LoadStringsFromFile(SettingsDir + '\library.json', Lines);
  Json := '';
  if Loaded then
    for K := 0 to GetArrayLength(Lines) - 1 do Json := Json + Lines[K] + #10;
  if (not Loaded) or (not ReadLibraryJsonPath(Json, Path)) then
  begin
    ProtectAllFolders := True;
    Exit;
  end;
  StringChangeEx(Path, '/', '\', True);
  ProtectedLibDir := Lowercase(RemoveBackslashUnlessRoot(ExtractFileDir(Path)));
end;

function HoldsLibraryDatabase(const Dir: string): Boolean;
var
  FR: TFindRec;
begin
  Result := False;
  if FindFirst(Dir + '\*', FR) then
  begin
    try
      repeat
        if (FR.Attributes and FILE_ATTRIBUTE_DIRECTORY) = 0 then
          if (Pos('.sqlite', Lowercase(FR.Name)) > 0) or (Lowercase(ExtractFileExt(FR.Name)) = '.db') then begin Result := True; Break; end;
      until not FindNext(FR);
    finally
      FindClose(FR);
    end;
  end;
end;

function IsProtectedFolder(const Dir: string): Boolean;
var
  L: string;
begin
  L := Lowercase(Dir);
  Result := False;
  if ProtectAllFolders then Result := ExtractFileName(L) <> 'logs'
  else if (ProtectedLibDir <> '') and ((L = ProtectedLibDir) or (Pos(ProtectedLibDir + '\', L) = 1)) then Result := True
  else if (RootStorageDir <> '') and ((L = RootStorageDir) or (Pos(RootStorageDir + '\', L) = 1)) then Result := True
  else if HoldsLibraryDatabase(Dir) then Result := True;
end;

procedure DeleteSettingsTree(const Dir: string);
var
  FR: TFindRec;
  P, L: string;
begin
  if not DirExists(Dir) then Exit;
  if FindFirst(Dir + '\*', FR) then
  begin
    try
      repeat
        if (FR.Name = '.') or (FR.Name = '..') then Continue;
        P := Dir + '\' + FR.Name;
        if (FR.Attributes and FILE_ATTRIBUTE_DIRECTORY) <> 0 then
        begin
          if ((FR.Attributes and FILE_ATTRIBUTE_REPARSE_POINT) = 0) and (not IsProtectedFolder(P)) then DeleteSettingsTree(P);
        end else
        begin
          L := Lowercase(FR.Name);
          if (Pos('.sqlite', L) = 0) and (Pos('.db', L) = 0) and not ((L = 'library.json') and ((ProtectedLibDir <> '') or ProtectAllFolders)) then DeleteFile(P);
        end;
      until not FindNext(FR);
    finally
      FindClose(FR);
    end;
  end;
  RemoveDir(Dir);
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Base: string;
begin
  if (CurUninstallStep = usPostUninstall) and RemoveSettings then
  begin
    Base := GetParam('ZNAPPDATA');
    if Base = '' then Base := ExpandConstant('{userappdata}');
    LoadLibraryProtection(Base + '\zotero-next-gpui');
    RootStorageDir := '';
    if HoldsLibraryDatabase(Base + '\zotero-next-gpui') then RootStorageDir := Lowercase(Base + '\zotero-next-gpui\storage');
    DeleteSettingsTree(Base + '\zotero-next-gpui');
  end;
end;
"@

Set-Content -LiteralPath $IssPath -Value $IssContent -Encoding UTF8
Write-Host "[package-windows] Generated Inno Setup script: $IssPath"

# 5. Compile Inno Setup installer if ISCC.exe is installed
$Iscc = Get-Command "ISCC.exe" -ErrorAction SilentlyContinue
$IsccPath = if ($Iscc) { $Iscc.Source } else { $null }
if (-not $IsccPath) {
    foreach ($candidate in @(
        "${env:ProgramFiles(x86)}\Inno Setup 7\ISCC.exe",
        "${env:ProgramFiles}\Inno Setup 7\ISCC.exe",
        "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
        "${env:ProgramFiles}\Inno Setup 6\ISCC.exe"
    )) {
        if (Test-Path -LiteralPath $candidate -PathType Leaf) {
            $IsccPath = $candidate
            break
        }
    }
}

if ($IsccPath) {
    Write-Host "[package-windows] Compiling Inno Setup installer via $IsccPath..."
    & $IsccPath "/Q" $IssPath
    if ($LASTEXITCODE -ne 0) {
        throw "ISCC.exe failed with exit code $LASTEXITCODE"
    }
    $SetupExe = Join-Path $OutDir "$SetupBaseName.exe"
    if (Test-Path -LiteralPath $SetupExe -PathType Leaf) {
        Invoke-OptionalCodeSign -TargetFile $SetupExe
        Write-ArtifactMetadata -ArtifactPath $SetupExe -Stamp $BuildStamp
    }
} else {
    Write-Host "[package-windows] ISCC.exe not installed; skipping .exe compilation (.iss script ready at $IssPath)." -ForegroundColor Yellow
}

Write-Host ""
Write-Host "[package-windows] SUCCESS: Windows release artifacts written to $OutDir" -ForegroundColor Green
