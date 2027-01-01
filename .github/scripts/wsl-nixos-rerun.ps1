$ErrorActionPreference = 'Stop'
$flake = "github:win0na/anix/$env:GITHUB_SHA#anix"
$config = '/home/anix/.config/anix/local/anix.toml'
$before = (wsl -d NixOS -u anix -- sha256sum $config | Out-String).Trim()
if ($LASTEXITCODE -ne 0 -or -not $before) { throw "could not hash $config before the rerun" }
# docs/operate.md makes a rerun the update path, so the same command
# must succeed on a provisioned distro and leave the config alone.
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$env:GITHUB_WORKSPACE\installer\windows\bootstrap.ps1" -Action Install -Distro NixOS -User anix -Yes -NoMac -NoTailscale -Flake $flake
if ($LASTEXITCODE -ne 0) { throw "the install rerun failed with $LASTEXITCODE" }
$after = (wsl -d NixOS -u anix -- sha256sum $config | Out-String).Trim()
if ($LASTEXITCODE -ne 0 -or -not $after) { throw "could not hash $config after the rerun" }
if ($before -ne $after) { throw "the install rerun changed $config" }
