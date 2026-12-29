<#
.SYNOPSIS
  Installs compiled Gillette-Razer binaries to %LOCALAPPDATA%\Gillette-Razer and registers
  a Windows Scheduled Task to start gillette-daemon.exe at user logon.
#>
param(
    [switch]$ElevatedTask
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot
$TargetDir = Join-Path $env:LOCALAPPDATA "Gillette-Razer"
New-Item -ItemType Directory -Force -Path $TargetDir | Out-Null

foreach ($bin in @("gillette-daemon.exe", "gillette-gui.exe", "gillette-cli.exe")) {
    $src = Join-Path $RepoRoot "target\release\$bin"
    if (!(Test-Path $src)) {
        throw "Missing $src — run 'cargo build --release' first."
    }
    Copy-Item -Force $src (Join-Path $TargetDir $bin)
}

$DaemonPath = Join-Path $TargetDir "gillette-daemon.exe"
$Action = New-ScheduledTaskAction -Execute $DaemonPath
$Trigger = New-ScheduledTaskTrigger -AtLogOn -User $env:USERNAME
$Settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit ([TimeSpan]::Zero)

$RunLevel = if ($ElevatedTask) { "Highest" } else { "Limited" }
$Principal = New-ScheduledTaskPrincipal -UserId $env:USERNAME -LogonType Interactive -RunLevel $RunLevel

Register-ScheduledTask -TaskName "GilletteRazerDaemon" -Action $Action -Trigger $Trigger -Settings $Settings -Principal $Principal -Force | Out-Null
Write-Host "Installed Gillette-Razer to $TargetDir and registered Scheduled Task 'GilletteRazerDaemon' (RunLevel=$RunLevel)." -ForegroundColor Green
