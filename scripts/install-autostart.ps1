<#
.SYNOPSIS
  Installs compiled GilletteCtl binaries to %LOCALAPPDATA%\GilletteCtl and registers
  a Windows Scheduled Task to start gillettectl-daemon.exe at user logon.
  Also cleans up the legacy v0.1 'GilletteRazerDaemon' task if present.
#>
param(
    [switch]$ElevatedTask
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot
$TargetDir = Join-Path $env:LOCALAPPDATA "GilletteCtl"
New-Item -ItemType Directory -Force -Path $TargetDir | Out-Null

foreach ($bin in @("gillettectl-daemon.exe", "gillettectl-gui.exe", "gillettectl.exe", "gillettectl-helper.exe")) {
    $src = Join-Path $RepoRoot "target\release\$bin"
    if (!(Test-Path $src)) {
        throw "Missing $src — run 'cargo build --release --workspace' first."
    }
    Copy-Item -Force $src (Join-Path $TargetDir $bin)
}

# Remove legacy v0.1 task if present so it doesn't fight GilletteCtl
if (Get-ScheduledTask -TaskName "GilletteRazerDaemon" -ErrorAction SilentlyContinue) {
    Stop-ScheduledTask -TaskName "GilletteRazerDaemon" -ErrorAction SilentlyContinue
    Unregister-ScheduledTask -TaskName "GilletteRazerDaemon" -Confirm:$false
    Write-Host "Removed legacy v0.1 Scheduled Task 'GilletteRazerDaemon'." -ForegroundColor Yellow
}

$DaemonPath = Join-Path $TargetDir "gillettectl-daemon.exe"
$Action = New-ScheduledTaskAction -Execute $DaemonPath
$Trigger = New-ScheduledTaskTrigger -AtLogOn -User $env:USERNAME
$Settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit ([TimeSpan]::Zero)

$RunLevel = if ($ElevatedTask) { "Highest" } else { "Limited" }
$Principal = New-ScheduledTaskPrincipal -UserId $env:USERNAME -LogonType Interactive -RunLevel $RunLevel

Register-ScheduledTask -TaskName "GilletteCtlDaemon" -Action $Action -Trigger $Trigger -Settings $Settings -Principal $Principal -Force | Out-Null
Write-Host "Installed GilletteCtl to $TargetDir and registered Scheduled Task 'GilletteCtlDaemon' (RunLevel=$RunLevel)." -ForegroundColor Green
