<#
.SYNOPSIS
    [PREVIOUS METHOD — Inno Setup] Package the native Rust GPUI Zinc app for Windows (win-x64).
    Kept for side-by-side comparison while migrating to cargo-packager (see gpui-rs/scripts/package.ps1
    and gpui-rs/scripts/PACKAGING.md).
.DESCRIPTION
    1. Runs bundle-standalone.ps1 -Release to produce a 100% Bun-free/Node-free gpui-rs/dist/zinc/.
    2. Writes build version metadata (version.txt).
    3. Optionally signs zinc-gpui.exe (and optional add-in / connector binaries) using signtool when $env:ZN_SIGN_CERT is set.
    4. Creates portable archive Zinc-<version>-win-x64.zip + .sha256 + .version.
    5. Optionally stages the Word COM add-in (-IncludeWord) and/or the pure-Rust browser connector native messaging host (-IncludeConnector).
    6. Generates a per-user Inno Setup .iss script (%LOCALAPPDATA%\Programs\Zinc, no admin required,
       registers the zinc:// URL protocol under HKCU\Software\Classes\zinc, and keeps user library &
       unreadable library.json / root storage on uninstall matching commit 7c4cb63b).
    7. Compiles Zinc-<version>-win-x64-setup.exe with ISCC.exe if installed (and optionally signs it)
       + writes .sha256 + .version metadata.
#>
[CmdletBinding()]
param(
    [string]$Version = "",
    [switch]$Offline,
    [switch]$SkipBuild,
    [switch]$IncludeWord,
    [switch]$IncludeConnector,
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

# 4. Optional components: Word COM add-in (-IncludeWord) and Browser Connector (-IncludeConnector)
$WordStageDir = $null
$WordScriptsDir = Join-Path $RepoRoot "word"
if ($IncludeWord) {
    $WordStageDir = Join-Path $OutDir "word-stage"
    $WordDllPath = Join-Path $WordStageDir "addin\ZoteroNextWord.dll"
    $WordSidebarPath = Join-Path $WordStageDir "addin\sidebar\index.html"
    $WordBuildScript = Join-Path $WordScriptsDir "build.ps1"
    if (-not ($SkipBuild -and (Test-Path -LiteralPath $WordDllPath -PathType Leaf) -and (Test-Path -LiteralPath $WordSidebarPath -PathType Leaf))) {
        if (-not (Test-Path -LiteralPath $WordBuildScript -PathType Leaf)) {
            throw "Word add-in build script not found at: $WordBuildScript"
        }
        if (Test-Path -LiteralPath $WordStageDir) {
            Remove-Item -LiteralPath $WordStageDir -Recurse -Force
        }
        Write-Host "[package-windows] Building Word COM add-in into $WordStageDir..." -ForegroundColor Cyan
        & pwsh -NoProfile -File $WordBuildScript -OutDir $WordStageDir
        if ($LASTEXITCODE -ne 0) {
            throw "word/build.ps1 failed with exit code $LASTEXITCODE"
        }
    }
    if (-not (Test-Path -LiteralPath $WordDllPath -PathType Leaf) -or -not (Test-Path -LiteralPath $WordSidebarPath -PathType Leaf)) {
        throw "Word add-in staging incomplete in $WordStageDir (missing ZoteroNextWord.dll or sidebar/index.html)"
    }
    Invoke-OptionalCodeSign -TargetFile $WordDllPath
    Write-Host "[package-windows] Staged Word COM add-in from $WordStageDir"
}

$ConnStageDir = $null
$ConnHasHowto = $false
$ConnHasExtension = $false
if ($IncludeConnector) {
    $ConnStageDir = Join-Path $OutDir "connector-stage"
    $ConnHostDst = Join-Path $ConnStageDir "zotero-next-host.exe"
    $ConnScriptsSrc = Join-Path $RepoRoot "connector-host"
    $NativeManifest = Join-Path $RepoRoot "core\native\Cargo.toml"
    $NativeTargetDir = Join-Path $RepoRoot "core\native\target"
    $BuiltHostExe = Join-Path $NativeTargetDir "release\zotero-next-host.exe"

    New-Item -ItemType Directory -Path $ConnStageDir -Force | Out-Null
    if (-not ($SkipBuild -and (Test-Path -LiteralPath $ConnHostDst -PathType Leaf))) {
        $hostCargoArgs = @(
            "build",
            "--release",
            "-p", "zn-connector-host",
            "--bin", "zotero-next-host",
            "--manifest-path", $NativeManifest,
            "--target-dir", $NativeTargetDir
        )
        if ($Offline) { $hostCargoArgs += "--offline" }
        Write-Host "[package-windows] Building pure-Rust connector host: cargo $($hostCargoArgs -join ' ')" -ForegroundColor Cyan
        & cargo @hostCargoArgs
        if ($LASTEXITCODE -ne 0) {
            throw "cargo build zn-connector-host failed with exit code $LASTEXITCODE"
        }
        if (-not (Test-Path -LiteralPath $BuiltHostExe -PathType Leaf)) {
            throw "Expected built connector host not found at: $BuiltHostExe"
        }
        Copy-Item -LiteralPath $BuiltHostExe -Destination $ConnHostDst -Force
    }
    if (-not (Test-Path -LiteralPath $ConnHostDst -PathType Leaf)) {
        throw "Connector host not found at: $ConnHostDst"
    }
    Invoke-OptionalCodeSign -TargetFile $ConnHostDst

    foreach ($scriptName in @("install.ps1", "uninstall.ps1")) {
        $srcScript = Join-Path $ConnScriptsSrc $scriptName
        if (-not (Test-Path -LiteralPath $srcScript -PathType Leaf)) {
            throw "Connector script not found at: $srcScript"
        }
        Copy-Item -LiteralPath $srcScript -Destination (Join-Path $ConnStageDir $scriptName) -Force
    }

    $HowtoSrc = @(
        (Join-Path $GpuiRsRoot "assets\connector-howto.html")
    ) | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
    if ($HowtoSrc) {
        Copy-Item -LiteralPath $HowtoSrc -Destination (Join-Path $ConnStageDir "connector-howto.html") -Force
        $ConnHasHowto = $true
    }

    # Optionally bundle the unpacked Chrome/Edge MV3 extension if a built sibling checkout exists.
    $ExtRepo = if ($env:ZN_CONNECTOR_DIR) { $env:ZN_CONNECTOR_DIR } else { Join-Path (Split-Path -Parent $RepoRoot) "zotero-next-connector" }
    $ExtBuildSrc = Join-Path $ExtRepo "build\manifestv3"
    $ExtDst = Join-Path $ConnStageDir "extension"
    if (Test-Path -LiteralPath (Join-Path $ExtBuildSrc "manifest.json") -PathType Leaf) {
        if (Test-Path -LiteralPath $ExtDst) {
            Remove-Item -LiteralPath $ExtDst -Recurse -Force
        }
        New-Item -ItemType Directory -Path $ExtDst -Force | Out-Null
        foreach ($entry in (Get-ChildItem -LiteralPath $ExtBuildSrc -Force | Where-Object { $_.Name -ne "_metadata" })) {
            Copy-Item -LiteralPath $entry.FullName -Destination (Join-Path $ExtDst $entry.Name) -Recurse -Force
        }
    }
    if (Test-Path -LiteralPath (Join-Path $ExtDst "manifest.json") -PathType Leaf) {
        $ConnHasExtension = $true
    }
    Write-Host "[package-windows] Staged browser connector host in $ConnStageDir (extension bundled: $ConnHasExtension)"
}

# 5. Generate Inno Setup (.iss) script (per-user %LOCALAPPDATA%\Programs\Zinc, no admin, preserves user data)
$IconPath = @(
    (Join-Path $BundleDir "vendor\icon.ico"),
    (Join-Path $GpuiRsRoot "assets\icon.ico")
) | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
if (-not $IconPath) {
    $IconPath = Join-Path $GpuiRsRoot "assets\icon.ico"
}
$SetupBaseName = "Zinc-$Version-win-x64-setup"
$IssPath = Join-Path $OutDir "Zinc-$Version-win-x64.iss"
$SetupIconLine = if (Test-Path -LiteralPath $IconPath -PathType Leaf) { "SetupIconFile=$IconPath" } else { "; SetupIconFile omitted (icon.ico not found)" }

$ComponentsLines = [System.Collections.Generic.List[string]]::new()
$InstallDeleteLines = [System.Collections.Generic.List[string]]::new()
$FilesLines = [System.Collections.Generic.List[string]]::new()
$RegistryLines = [System.Collections.Generic.List[string]]::new()
$IconsLines = [System.Collections.Generic.List[string]]::new()
$RunLines = [System.Collections.Generic.List[string]]::new()

if ($IncludeWord) {
    $ComponentsLines.Add('Name: "word"; Description: "Microsoft Word add-in (cite from your library inside Word)"; Types: full custom')
    $InstallDeleteLines.Add('Type: filesandordirs; Name: "{app}\word"; Components: word; Check: AddinFilesAllowed')
    $FilesLines.Add("Source: `"$WordStageDir\addin\*`"; DestDir: `"{app}\word\addin`"; Components: word; Check: AddinFilesAllowed; Flags: ignoreversion recursesubdirs createallsubdirs")
    $FilesLines.Add("Source: `"$WordScriptsDir\install.ps1`"; DestDir: `"{app}\word`"; Components: word; Check: AddinFilesAllowed; Flags: ignoreversion")
    $FilesLines.Add("Source: `"$WordScriptsDir\uninstall.ps1`"; DestDir: `"{app}\word`"; Components: word; Check: AddinFilesAllowed; Flags: ignoreversion")
    $RegistryLines.Add('Root: HKCU; Subkey: "Software\ZoteroNextWord"; ValueType: string; ValueName: "Launcher"; ValueData: "{app}\zinc-gpui.exe"; Components: word; Check: AddinLauncherRegAllowed; Flags: uninsdeletevalue')
}

if ($IncludeConnector) {
    $ComponentsLines.Add('Name: "connector"; Description: "Browser connector (save from Chrome/Edge without the app open)"; Types: full custom')
    $FilesLines.Add("Source: `"$ConnStageDir\zotero-next-host.exe`"; DestDir: `"{app}\connector`"; Components: connector; Flags: ignoreversion")
    $FilesLines.Add("Source: `"$ConnStageDir\install.ps1`"; DestDir: `"{app}\connector`"; Components: connector; Flags: ignoreversion")
    $FilesLines.Add("Source: `"$ConnStageDir\uninstall.ps1`"; DestDir: `"{app}\connector`"; Components: connector; Flags: ignoreversion")
    if ($ConnHasHowto) {
        $FilesLines.Add("Source: `"$ConnStageDir\connector-howto.html`"; DestDir: `"{app}\connector`"; Components: connector; Flags: ignoreversion")
        $IconsLines.Add('Name: "{userprograms}\Zinc Connector - how to install"; Filename: "{app}\connector\connector-howto.html"; IconFilename: "{app}\vendor\icon.ico"; Comment: "Add the browser extension to Chrome or Edge"; Components: connector')
        $RunLines.Add('Filename: "{app}\connector\connector-howto.html"; Description: "Show how to add the browser extension to Chrome or Edge"; Components: connector; Flags: shellexec nowait postinstall skipifsilent')
    }
    if ($ConnHasExtension) {
        $InstallDeleteLines.Add('Type: filesandordirs; Name: "{app}\connector\extension"; Components: connector')
        $FilesLines.Add("Source: `"$ConnStageDir\extension\*`"; DestDir: `"{app}\connector\extension`"; Components: connector; Flags: ignoreversion recursesubdirs createallsubdirs")
    }
}

$ComponentsExtra = ($ComponentsLines -join "`r`n")
$InstallDeleteExtra = ($InstallDeleteLines -join "`r`n")
$FilesExtra = ($FilesLines -join "`r`n")
$RegistryExtra = ($RegistryLines -join "`r`n")
$IconsExtra = ($IconsLines -join "`r`n")
$RunExtra = ($RunLines -join "`r`n")

$WordSelectedExpr = if ($IncludeWord) { "WizardIsComponentSelected('word')" } else { "False" }
$ConnSelectedExpr = if ($IncludeConnector) { "WizardIsComponentSelected('connector')" } else { "False" }

$IssContent = @"
; Auto-generated by gpui-rs/scripts/package-windows.ps1
; Per-user installer (%LOCALAPPDATA%\Programs\Zinc), no admin privileges required.
; Registers zinc:// custom URL protocol (HKCU\Software\Classes\zinc).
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

[Types]
Name: "full"; Description: "Full installation"
Name: "app"; Description: "Application only"
Name: "custom"; Description: "Custom installation"; Flags: iscustom

[Components]
Name: "app"; Description: "Zinc"; Types: full app custom; Flags: fixed
$ComponentsExtra

[Tasks]
Name: "desktopicon"; Description: "Create a &desktop shortcut"; Flags: unchecked

[InstallDelete]
; Drop previous program folders and legacy Bun AOT binaries when upgrading in place
Type: filesandordirs; Name: "{app}\vendor"; Components: app
Type: filesandordirs; Name: "{app}\reader-host"; Components: app
Type: filesandordirs; Name: "{app}\note-host"; Components: app
Type: filesandordirs; Name: "{app}\pdfium-licenses"; Components: app
Type: files; Name: "{app}\zotero-next-gpui.exe"; Components: app
Type: files; Name: "{app}\zhw.exe"; Components: app
Type: files; Name: "{app}\zn_pdf.dll"; Components: app
$InstallDeleteExtra

[Files]
Source: "$BundleDir\*"; DestDir: "{app}"; Components: app; Flags: ignoreversion recursesubdirs createallsubdirs
$FilesExtra

[UninstallDelete]
; Generated connector host manifest and any Chrome-written extension metadata (_metadata)
Type: filesandordirs; Name: "{app}\connector"

[Registry]
; Register zinc:// custom URL protocol (per-user HKCU\Software\Classes\zinc)
Root: HKCU; Subkey: "Software\Classes\zinc"; ValueType: string; ValueName: ""; ValueData: "URL:Zinc Protocol"; Components: app; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\zinc"; ValueType: string; ValueName: "URL Protocol"; ValueData: ""; Components: app
Root: HKCU; Subkey: "Software\Classes\zinc\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: """{app}\zinc-gpui.exe"",0"; Components: app
Root: HKCU; Subkey: "Software\Classes\zinc\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\zinc-gpui.exe"" ""%1"""; Components: app
$RegistryExtra

[Icons]
Name: "{userprograms}\Zinc"; Filename: "{app}\zinc-gpui.exe"; WorkingDir: "{app}"; IconFilename: "{app}\vendor\icon.ico"; Comment: "Your reference library"
Name: "{userdesktop}\Zinc"; Filename: "{app}\zinc-gpui.exe"; WorkingDir: "{app}"; IconFilename: "{app}\vendor\icon.ico"; Tasks: desktopicon
$IconsExtra

[Run]
Filename: "{app}\zinc-gpui.exe"; Description: "Launch Zinc"; WorkingDir: "{app}"; Flags: nowait postinstall skipifsilent
$RunExtra
Filename: "{app}\zinc-gpui.exe"; WorkingDir: "{app}"; Flags: nowait; Check: CmdLineParamExists('/ZNRELAUNCH')

[Code]
type
  TIntArray = array of Integer;

var
  WordSkipped: Boolean;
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

function WordRunning: Boolean;
begin
  Result := GetArrayLength(FindProcesses('WINWORD.EXE', '')) > 0;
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

function TestHive: string;
begin
  Result := GetParam('ZNTESTHIVE');
end;

function PowerShell: string;
var Native: string;
begin
  Native := ExpandConstant('{win}\Sysnative\WindowsPowerShell\v1.0\powershell.exe');
  if FileExists(Native) then
    Result := Native
  else
    Result := ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe');
end;

function RunAddinScript(const Script, ExtraArgs: string): Integer;
var
  Args: string;
begin
  Args := '-NoProfile -NonInteractive -ExecutionPolicy Bypass -File "' + ExpandConstant('{app}\word\') + Script + '" -AddinDir "' + ExpandConstant('{app}\word\addin') + '"';
  if TestHive <> '' then Args := Args + ' -TestHive "' + TestHive + '"';
  if ExtraArgs <> '' then Args := Args + ' ' + ExtraArgs;
  Log('running powershell ' + Args);
  if not Exec(PowerShell, Args, ExpandConstant('{app}\word'), SW_HIDE, ewWaitUntilTerminated, Result) then Result := -1;
  Log('exit code ' + IntToStr(Result));
end;

function AddinFilesAllowed: Boolean;
begin
  Result := not WordSkipped;
end;

function AddinLauncherRegAllowed: Boolean;
begin
  Result := (not WordSkipped) and (TestHive = '');
end;

{ A browser with the Zinc extension open starts the connector host again within a second of it being ended, so the
  host file can still be in use when setup copies the new one (Access is denied, and the whole install rolls back).
  Windows lets a running program's file be renamed, so it is moved aside and the new file goes in under the real name;
  the browser picks up the new host on its next call. Copies moved aside by earlier updates are deleted when free. }
procedure MoveAsideRunningHost(const ConnDir: string);
var
  Host, Aside: string;
  FR: TFindRec;
begin
  if FindFirst(ConnDir + '\zotero-next-host.exe.old-*', FR) then
  begin
    try
      repeat
        if DeleteFile(ConnDir + '\' + FR.Name) then Log('deleted an earlier connector host: ' + FR.Name);
      until not FindNext(FR);
    finally
      FindClose(FR);
    end;
  end;
  Host := ConnDir + '\zotero-next-host.exe';
  if not FileExists(Host) then Exit;
  if DeleteFile(Host) then Exit;
  Aside := Host + '.old-' + GetDateTimeString('yyyymmddhhnnss', #0, #0);
  if RenameFile(Host, Aside) then Log('connector host in use: moved aside to ' + Aside)
  else Log('connector host in use and could not be moved aside');
end;

procedure StopConnectorHosts(const Dir: string);
var
  Pids: TIntArray;
  i, rc: Integer;
begin
  Pids := FindProcesses('zotero-next-host.exe', Dir + '\connector');
  for i := 0 to GetArrayLength(Pids) - 1 do
  begin
    Log('ending connector host process ' + IntToStr(Pids[i]));
    Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /PID ' + IntToStr(Pids[i]), '', SW_HIDE, ewWaitUntilTerminated, rc);
  end;
  if GetArrayLength(Pids) > 0 then Sleep(500);
  MoveAsideRunningHost(Dir + '\connector');
end;

function RunConnectorScript(const Script: string): Integer;
var
  Dir, Args: string;
begin
  Dir := ExpandConstant('{app}\connector');
  Args := '-NoProfile -NonInteractive -ExecutionPolicy Bypass -File "' + Dir + '\' + Script + '" -ManifestDir "' + Dir + '" -HostName "com.zotero_next.connector_host"';
  if Script = 'install.ps1' then Args := Args + ' -HostExe "' + Dir + '\zotero-next-host.exe"';
  Log('running powershell ' + Args);
  if not Exec(PowerShell, Args, Dir, SW_HIDE, ewWaitUntilTerminated, Result) then Result := -1;
  Log('exit code ' + IntToStr(Result));
end;

function EnsureWordClosed(const Dir: string): Boolean;
var
  r: Integer;
begin
  Result := True;
  if TestHive <> '' then Exit;
  while WordRunning do
  begin
    if IsSilentRun then begin WordSkipped := True; Log('Word is running: the Word add-in is left as it is'); Exit; end;
    r := MsgBox('Microsoft Word is running, and the Word add-in cannot be changed while it is open.' + #13#10#13#10 +
                'Close Word, then click Yes to continue.' + #13#10 + 'Click No to leave the Word add-in as it is this time, or Cancel to stop.', mbConfirmation, MB_YESNOCANCEL);
    if r = IDCANCEL then begin Result := False; Exit; end;
    if r = IDNO then begin WordSkipped := True; Exit; end;
  end;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Dir: string;
  AddinInvolved: Boolean;
begin
  Dir := ExpandConstant('{app}');
  Result := EnsureAppClosed(Dir);
  if Result <> '' then Exit;
  StopConnectorHosts(Dir);
  AddinInvolved := FileExists(Dir + '\word\uninstall.ps1') or $WordSelectedExpr;
  if AddinInvolved and (not EnsureWordClosed(Dir)) then Result := 'Setup stopped: Microsoft Word is open.';
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  rc: Integer;
  Selected, ConnSelected: Boolean;
begin
  Selected := $WordSelectedExpr;
  ConnSelected := $ConnSelectedExpr;
  if CurStep = ssInstall then
  begin
    if (not ConnSelected) and FileExists(ExpandConstant('{app}\connector\uninstall.ps1')) then
    begin
      WizardForm.StatusLabel.Caption := 'Removing the browser connector...';
      RunConnectorScript('uninstall.ps1');
      DelTree(ExpandConstant('{app}\connector'), True, True, True);
    end;
    if (not Selected) and (not WordSkipped) and FileExists(ExpandConstant('{app}\word\uninstall.ps1')) then
    begin
      WizardForm.StatusLabel.Caption := 'Removing the Word add-in...';
      RunAddinScript('uninstall.ps1', '');
      DelTree(ExpandConstant('{app}\word'), True, True, True);
    end;
  end;
  if (CurStep = ssPostInstall) and ConnSelected then
  begin
    WizardForm.StatusLabel.Caption := 'Registering the browser connector...';
    rc := RunConnectorScript('install.ps1');
    if rc <> 0 then
    begin
      Log('browser connector registration failed (' + IntToStr(rc) + ')');
      if not WizardSilent then
        MsgBox('Zinc is installed, but the browser connector could not be registered (exit code ' + IntToStr(rc) + ').' + #13#10 +
               'You can try again with: powershell -ExecutionPolicy Bypass -File "' + ExpandConstant('{app}\connector\install.ps1') + '" -ManifestDir "' + ExpandConstant('{app}\connector') + '"', mbError, MB_OK);
    end;
  end;
  if (CurStep = ssPostInstall) and Selected and (not WordSkipped) then
  begin
    WizardForm.StatusLabel.Caption := 'Registering the Word add-in...';
    rc := RunAddinScript('install.ps1', '');
    if rc <> 0 then
    begin
      Log('Word add-in registration failed (' + IntToStr(rc) + ')');
      if not WizardSilent then
        MsgBox('Zinc is installed, but the Word add-in could not be registered (exit code ' + IntToStr(rc) + ').' + #13#10 +
               'You can try again with: powershell -ExecutionPolicy Bypass -File "' + ExpandConstant('{app}\word\install.ps1') + '" -AddinDir "' + ExpandConstant('{app}\word\addin') + '"', mbError, MB_OK);
    end;
  end;
end;

function InitializeUninstall(): Boolean;
var
  Msg: string;
begin
  Result := False;
  Msg := EnsureAppClosed(ExpandConstant('{app}'));
  if Msg <> '' then begin if not UninstallSilent then MsgBox(Msg, mbError, MB_OK); Exit; end;
  StopConnectorHosts(ExpandConstant('{app}'));
  if FileExists(ExpandConstant('{app}\word\uninstall.ps1')) and (not EnsureWordClosed(ExpandConstant('{app}'))) then Exit;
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
  Base, Extra: string;
  rc: Integer;
begin
  if CurUninstallStep = usUninstall then
  begin
    if FileExists(ExpandConstant('{app}\connector\uninstall.ps1')) then
    begin
      rc := RunConnectorScript('uninstall.ps1');
      if rc <> 0 then Log('browser connector unregistration failed (' + IntToStr(rc) + ')');
    end;
    if FileExists(ExpandConstant('{app}\word\uninstall.ps1')) and (not WordSkipped) then
    begin
      Extra := '';
      if RemoveSettings and (GetParam('ZNAPPDATA') = '') then Extra := '-RemoveData';
      rc := RunAddinScript('uninstall.ps1', Extra);
      if rc <> 0 then Log('Word add-in unregistration failed (' + IntToStr(rc) + ')');
    end;
  end;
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

# 6. Compile Inno Setup installer if ISCC.exe is installed
$Iscc = Get-Command "ISCC.exe" -ErrorAction SilentlyContinue
$IsccPath = if ($Iscc) { $Iscc.Source } else { $null }
if (-not $IsccPath) {
    foreach ($candidate in @(
        "${env:ProgramFiles(x86)}\Inno Setup 7\ISCC.exe",
        "${env:ProgramFiles}\Inno Setup 7\ISCC.exe",
        "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
        "${env:ProgramFiles}\Inno Setup 6\ISCC.exe",
        # a per-user Inno Setup install (winget's default for a non-admin user)
        "${env:LOCALAPPDATA}\Programs\Inno Setup 7\ISCC.exe",
        "${env:LOCALAPPDATA}\Programs\Inno Setup 6\ISCC.exe"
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
