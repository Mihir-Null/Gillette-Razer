<#
.SYNOPSIS
  Builds the Gillette-Razer x64 Windows MSI installer using WiX Toolset v3 (candle.exe / light.exe).
.DESCRIPTION
  Outputs target\wix\Gillette-Razer-<version>-x64.msi.
  If -SkipCargoBuild is omitted, builds release binaries first (using MSVC vcvars64.bat if present).
#>
param(
    [string]$Version = "0.1.0",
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

# Locate WiX v3 binaries
$candle = (Get-Command candle.exe -ErrorAction SilentlyContinue).Source
$light = (Get-Command light.exe -ErrorAction SilentlyContinue).Source
if (-not $candle -or -not $light) {
    $candidates = @(
        "$env:WIX\bin",
        "$env:WIX",
        "C:\Program Files (x86)\WiX Toolset v3.14\bin",
        "C:\Program Files (x86)\WiX Toolset v3.11\bin"
    )
    foreach ($dir in $candidates) {
        if ($dir -and (Test-Path (Join-Path $dir "candle.exe")) -and (Test-Path (Join-Path $dir "light.exe"))) {
            $candle = Join-Path $dir "candle.exe"
            $light = Join-Path $dir "light.exe"
            break
        }
    }
}
if (-not $candle -or -not $light) {
    throw "WiX Toolset v3 (candle.exe / light.exe) not found. Install it via: winget install --id WiXToolset.WiXToolset -e"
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

foreach ($exe in @("gillette-daemon.exe", "gillette-gui.exe", "gillette-cli.exe")) {
    $p = Join-Path $BinDir $exe
    if (-not (Test-Path $p)) {
        throw "Missing release binary: $p"
    }
}

$wxs = Join-Path $RepoRoot "wix\main.wxs"
$wixobj = Join-Path $OutDir "main.wixobj"
$msi = Join-Path $OutDir "Gillette-Razer-$Version-x64.msi"

& $candle -arch x64 "-dProductVersion=$Version" "-dRepoRoot=$RepoRoot" "-dBinDir=$BinDir" -o $wixobj $wxs
if ($LASTEXITCODE -ne 0) { throw "candle.exe failed ($LASTEXITCODE)" }

& $light -ext WixUIExtension -cultures:en-US -o $msi $wixobj
if ($LASTEXITCODE -ne 0) { throw "light.exe failed ($LASTEXITCODE)" }

Write-Host "Built MSI installer: $msi" -ForegroundColor Green
