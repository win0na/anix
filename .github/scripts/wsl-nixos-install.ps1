$ErrorActionPreference = 'Stop'
$admin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $admin) { throw "the runner is not elevated; the console job needs an administrator token" }
$flake = "github:win0na/anix/$env:GITHUB_SHA#anix"
# Reuse the imported distro: it has no user yet, so the install must
# provision anix instead of assuming a previous run did.
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$env:GITHUB_WORKSPACE\installer\windows\bootstrap.ps1" -Action Install -Distro NixOS -User anix -Yes -NoMac -NoTailscale -Flake $flake
if ($LASTEXITCODE -ne 0) { throw "the console install failed with $LASTEXITCODE" }
