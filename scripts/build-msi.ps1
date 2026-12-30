<#
.SYNOPSIS
  Builds the GilletteCtl x64 Windows MSI installer using WiX Toolset v7 (wix.exe).
.DESCRIPTION
  Outputs <TargetDir>\wix\GilletteCtl-<version>-x64.msi.
  If -SkipCargoBuild is omitted, builds release binaries first (using MSVC vcvars64.bat if present).
#>
param(
    [string]$Version = "0.2.1",
    [string]$TargetDir = "",
    [switch]$SkipCargoBuild
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot
if ([string]::IsNullOrWhiteSpace($TargetDir)) {
    $TargetDir = Join-Path $RepoRoot "target"
}
$BinDir = Join-Path $TargetDir "release"
$OutDir = Join-Path $TargetDir "wix"
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

# Locate WiX v4+/v7 CLI (`wix.exe`)
$wix = (Get-Command wix.exe -ErrorAction SilentlyContinue).Source
if (-not $wix) {
    $candidates = @(
        "C:\Program Files\WiX Toolset v7.0\bin\wix.exe",
        "C:\Program Files\WiX Toolset v6.0\bin\wix.exe",
        "C:\Program Files\WiX Toolset v5.0\bin\wix.exe",
        "C:\Program Files\WiX Toolset v4.0\bin\wix.exe"
    )
    foreach ($p in $candidates) {
        if (Test-Path $p) {
            $wix = $p
            break
        }
    }
}
if (-not $wix) {
    throw "WiX Toolset v7 (wix.exe) not found. Install via: winget install --id WiXToolset.WiXCLI -e"
}

if (-not $SkipCargoBuild) {
    Push-Location $RepoRoot
    try {
        $vsPath = "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat"
        if (Test-Path $vsPath) {
            cmd /c "`"$vsPath`" && cargo build --release --offline --target-dir `"$TargetDir`""
        } else {
            cargo build --release --offline --target-dir "$TargetDir"
        }
        if ($LASTEXITCODE -ne 0) {
            throw "cargo build --release failed with exit code $LASTEXITCODE"
        }
    } finally {
        Pop-Location
    }
}

foreach ($exe in @("gillettectl-daemon.exe", "gillettectl-gui.exe", "gillettectl.exe", "gillettectl-helper.exe")) {
    $p = Join-Path $BinDir $exe
    if (-not (Test-Path $p)) {
        throw "Missing release binary: $p"
    }
}

$wxs = Join-Path $RepoRoot "wix\main.wxs"
$msi = Join-Path $OutDir "GilletteCtl-$Version-x64.msi"

& $wix build -arch x64 -ext WixToolset.UI.wixext -culture en-US -d "ProductVersion=$Version" -d "RepoRoot=$RepoRoot" -d "BinDir=$BinDir" -o $msi $wxs
if ($LASTEXITCODE -ne 0) { throw "wix build failed ($LASTEXITCODE)" }

Write-Host "Built MSI installer: $msi" -ForegroundColor Green
