<#
.SYNOPSIS
  Creates the GitHub repository 'Gillette-Razer' under your account and pushes 'main'.
  Uses GitHub CLI (`gh`) if installed, or prints manual git remote commands.
#>
param(
    [string]$RepoName = "Gillette-Razer",
    [ValidateSet("private", "public")]
    [string]$Visibility = "private"
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot
Set-Location $RepoRoot

if (Get-Command gh -ErrorAction SilentlyContinue) {
    gh repo create $RepoName --$Visibility --source=. --remote=origin --push
    Write-Host "Published $RepoName to GitHub!" -ForegroundColor Green
} else {
    Write-Host "GitHub CLI (gh) not found. Create an empty repo named '$RepoName' on GitHub, then run:" -ForegroundColor Yellow
    Write-Host "  git remote add origin https://github.com/<your-username>/$RepoName.git"
    Write-Host "  git push -u origin main"
}
