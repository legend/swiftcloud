# Packages the Slint desktop app (desktop/, swiftcloud) for Windows into build\windows\:
#   SwiftCloud-<version>-setup.exe       a per-user installer (NSIS): Start menu entry,
#                                        swiftcloud:// URL scheme, uninstall entry
#   SwiftCloud-<version>-setup<suffix>.exe   another architecture's exe with -Suffix, e.g.
#                                        -Exe desktop\target\aarch64-pc-windows-msvc\release\
#                                        swiftcloud.exe -Suffix -arm64
#
#   scripts\package-windows.ps1 [-NoBuild] [-Exe path\to\swiftcloud.exe] [-Suffix -arm64]
#                                     [-Arch arm64]
#
# Needs NSIS (makensis): `choco install nsis`, or https://nsis.sourceforge.io. The installer
# script is desktop\packaging\windows\installer.nsi (read it for what gets registered).
#
# Code signing (Authenticode): set SWIFTCLOUD_SIGN_CMD to a signtool command line without the
# file, e.g. `signtool sign /fd SHA256 /tr http://timestamp.digicert.com /td SHA256 /a` (a
# certificate in the store) or Azure Trusted Signing's `/dlib ... /dmdf metadata.json` form.
# swiftcloud.exe is signed before it is packed, then the installer and its uninstaller.
# Unset: nothing is signed (development builds). docs/UPDATES.md has the whole release.
param(
    [switch]$NoBuild,
    [string]$Exe = "",
    [string]$Suffix = "",
    [ValidateSet("", "arm64")]
    [string]$Arch = ""
)
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$version = (Select-String -Path "desktop\Cargo.toml" -Pattern '^version = "(.*)"' | Select-Object -First 1).Matches.Groups[1].Value
if (-not $version) { throw "no version in desktop\Cargo.toml" }
if ($Arch) {
    # The other architecture builds beside the host's, named for itself.
    if (-not $Suffix) { $Suffix = "-$Arch" }
    $target = "aarch64-pc-windows-msvc"
    if (-not $Exe) { $Exe = Join-Path $root "desktop\target\$target\release\swiftcloud.exe" }
} else {
    if (-not $Exe) { $Exe = Join-Path $root "desktop\target\release\swiftcloud.exe" }
}

if (-not $NoBuild) {
    Write-Host "Building release"
    Push-Location desktop
    if ($Arch) {
        # The ARM64 build: cl.exe and its libraries from the VS "C++ ARM64 build tools"
        # component, the Windows SDK's arm64 ones, and clang-cl (LLVM), which ring's arm64
        # assembly needs. (vcvarsall x64_arm64 is not used: its vsdevcmd extension loop drops
        # the MSVC include directory on some installs, so the environment is set here from the
        # tools' own folders — the same three paths any arm64 desktop build needs.)
        $vswhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio\Installer\vswhere.exe"
        $vs = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.ARM64 -property installationPath
        if (-not $vs) { throw "Visual Studio with the 'C++ ARM64 build tools' component not found" }
        $msvc = (Get-ChildItem (Join-Path $vs "VC\Tools\MSVC") | Sort-Object Name -Descending | Select-Object -First 1).FullName
        $sdk = (Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\Include" | Sort-Object Name -Descending | Select-Object -First 1).Name
        $llvm = "C:\Program Files\LLVM\bin"
        if (-not (Test-Path (Join-Path $llvm "clang-cl.exe"))) { throw "clang-cl not found: install LLVM (choco install llvm)" }
        $winsdk = "${env:ProgramFiles(x86)}\Windows Kits\10"
        $env:PATH = "$llvm;$msvc\bin\Hostx64\arm64;$env:PATH"
        $env:INCLUDE = "$msvc\include;$winsdk\Include\$sdk\ucrt;$winsdk\Include\$sdk\um;$winsdk\Include\$sdk\shared;$winsdk\Include\$sdk\winrt;$winsdk\Include\$sdk\cppwinrt"
        $env:LIB = "$msvc\lib\arm64;$winsdk\Lib\$sdk\ucrt\arm64;$winsdk\Lib\$sdk\um\arm64"
        cargo build --release --locked --target $target
    } else {
        cargo build --release --locked
    }
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }
    Pop-Location
}
if (-not (Test-Path $Exe)) { throw "$Exe missing (build first)" }

$sign = $env:SWIFTCLOUD_SIGN_CMD
if ($sign) {
    # A copy: the build folder's exe stays as cargo made it.
    $signed = Join-Path ([System.IO.Path]::GetTempPath()) "swiftcloud-signed.exe"
    Copy-Item $Exe $signed -Force
    Write-Host "Signing swiftcloud.exe"
    cmd /c "$sign `"$signed`""
    if ($LASTEXITCODE -ne 0) { throw "signing swiftcloud.exe failed" }
    $Exe = $signed
}

$makensis = (Get-Command makensis -ErrorAction SilentlyContinue).Source
if (-not $makensis) {
    foreach ($dir in @($env:ProgramFiles, ${env:ProgramFiles(x86)})) {
        $candidate = Join-Path $dir "NSIS\makensis.exe"
        if (Test-Path $candidate) { $makensis = $candidate; break }
    }
}
if (-not $makensis) { throw "makensis not found (choco install nsis)" }

$out = Join-Path $root "build\windows"
New-Item -ItemType Directory -Force -Path $out | Out-Null
$setup = Join-Path $out "SwiftCloud-$version-setup$Suffix.exe"
Write-Host "Installer"
$nsisArgs = @("/V2", "/DVERSION=$version", "/DEXE=$((Resolve-Path $Exe).Path)", "/DOUTFILE=$setup")
if ($sign) { $nsisArgs += "/DSIGN_CMD=$sign" }
& $makensis @nsisArgs "desktop\packaging\windows\installer.nsi"
if ($LASTEXITCODE -ne 0) { throw "makensis failed" }
Write-Host "OK $setup"
