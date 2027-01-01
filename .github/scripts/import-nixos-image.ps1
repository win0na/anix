$ErrorActionPreference = 'Stop'
$flake = "github:win0na/anix/$env:GITHUB_SHA#anix"
# The same destination the CLI uses, so the Install step reuses it.
$destination = Join-Path $env:LOCALAPPDATA 'anix\NixOS'
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$env:GITHUB_WORKSPACE\installer\windows\bootstrap.ps1" -Action Import -Distro NixOS -Destination $destination -Yes -Flake $flake
if ($LASTEXITCODE -ne 0) { throw "the image import failed with $LASTEXITCODE" }
