<#
.SYNOPSIS
  Installs or removes the optional GilletteCtl SYSTEM Scheduled Tasks:
    - GilletteCtlGpuBlock  (gillettectl-helper.exe --block)  : zero-wake NVIDIA UMD DLL exclusive lock
    - GilletteCtlHdmiAudio (gillettectl-helper.exe --hdmi)   : disables NVIDIA HDMI audio on battery + cold-boot parent HDA settle

  Both tasks are strictly opt-in and keep the main gillettectl-daemon.exe 100% unprivileged user-mode.
  Must be run from an elevated (Administrator) PowerShell prompt.

.EXAMPLE
  .\scripts\install-system-helpers.ps1
  .\scripts\install-system-helpers.ps1 -NoHdmi
  .\scripts\install-system-helpers.ps1 -Uninstall
#>
param(
    [switch]$NoBlock,
    [switch]$NoHdmi,
    [switch]$Uninstall
)

$ErrorActionPreference = "Stop"

$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
    [Security.Principal.WindowsBuiltInRole]::Administrator
)
if (-not $isAdmin) {
    throw "Please run this script from an elevated (Administrator) PowerShell prompt."
}

$RepoRoot = Split-Path -Parent $PSScriptRoot
$InstallDir = Join-Path $env:ProgramData "GilletteCtl\bin"
$HelperDst = Join-Path $InstallDir "gillettectl-helper.exe"

if ($Uninstall) {
    foreach ($taskName in @("GilletteCtlGpuBlock", "GilletteCtlHdmiAudio")) {
        if (Get-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue) {
            Stop-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue
            Unregister-ScheduledTask -TaskName $taskName -Confirm:$false
            Write-Host "Removed Scheduled Task '$taskName'." -ForegroundColor Yellow
        }
    }
    if (Test-Path $HelperDst) {
        & $HelperDst --hdmi-restore | Out-Null
    }
    Write-Host "GilletteCtl SYSTEM helpers uninstalled and NVIDIA HDMI audio restored." -ForegroundColor Green
    exit 0
}

# Locate compiled gillettectl-helper.exe
$HelperSrc = Join-Path $RepoRoot "target\release\gillettectl-helper.exe"
if (-not (Test-Path $HelperSrc)) {
    $Fallbacks = @(
        (Join-Path $env:ProgramFiles "GilletteCtl\gillettectl-helper.exe"),
        (Join-Path $env:LOCALAPPDATA "GilletteCtl\gillettectl-helper.exe")
    )
    $Found = $Fallbacks | Where-Object { Test-Path $_ } | Select-Object -First 1
    if ($Found) {
        $HelperSrc = $Found
    } else {
        throw "Missing gillettectl-helper.exe — run 'cargo build --release --workspace' first."
    }
}

New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null

# Stop running helpers before replacing binary
foreach ($taskName in @("GilletteCtlGpuBlock", "GilletteCtlHdmiAudio")) {
    Stop-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue
}
Start-Sleep -Milliseconds 300
Copy-Item -Force $HelperSrc $HelperDst

$Principal = New-ScheduledTaskPrincipal -UserId "NT AUTHORITY\SYSTEM" -LogonType ServiceAccount -RunLevel Highest
$Trigger = New-ScheduledTaskTrigger -AtStartup
$Settings = New-ScheduledTaskSettingsSet `
    -AllowStartIfOnBatteries `
    -DontStopIfGoingOnBatteries `
    -ExecutionTimeLimit ([TimeSpan]::Zero) `
    -RestartCount 3 `
    -RestartInterval (New-TimeSpan -Minutes 1)

if (-not $NoBlock) {
    $ActionBlock = New-ScheduledTaskAction -Execute $HelperDst -Argument "--block"
    Register-ScheduledTask -TaskName "GilletteCtlGpuBlock" `
        -Action $ActionBlock -Trigger $Trigger -Settings $Settings -Principal $Principal -Force | Out-Null
    Start-ScheduledTask -TaskName "GilletteCtlGpuBlock"
    Write-Host "Installed & started SYSTEM task 'GilletteCtlGpuBlock' (--block)." -ForegroundColor Green
}

if (-not $NoHdmi) {
    $ActionHdmi = New-ScheduledTaskAction -Execute $HelperDst -Argument "--hdmi"
    Register-ScheduledTask -TaskName "GilletteCtlHdmiAudio" `
        -Action $ActionHdmi -Trigger $Trigger -Settings $Settings -Principal $Principal -Force | Out-Null
    Start-ScheduledTask -TaskName "GilletteCtlHdmiAudio"
    Write-Host "Installed & started SYSTEM task 'GilletteCtlHdmiAudio' (--hdmi)." -ForegroundColor Green
}
