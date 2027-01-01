$ErrorActionPreference = 'Stop'
$file = Join-Path $env:GITHUB_WORKSPACE 'installer\windows\bootstrap.ps1'
# The SSH child starts with a fresh environment, so pass the tested
# revision explicitly instead of relying on ANIX_FLAKE inheritance.
$flake = "github:win0na/anix/$env:GITHUB_SHA#anix"
$command = "powershell.exe -NoProfile -ExecutionPolicy Bypass -File `"$file`" " +
  "-Action Install -Distro NixOS -User anix -Yes -NoMac -NoTailscale -Flake `"$flake`""
# No pty, no administrator token: installer/windows/bootstrap.ps1 must restart under gsudo.
ssh -i $env:ANIX_CI_KEY -o StrictHostKeyChecking=no -o BatchMode=yes runneradmin@localhost $command
if ($LASTEXITCODE -ne 0) { throw "the SSH install failed with $LASTEXITCODE" }
