$ErrorActionPreference = 'Stop'
$distro = $env:UBUNTU_WSL_DISTRO
$user = $env:UBUNTU_WSL_USER
$rootfs = Join-Path $env:RUNNER_TEMP 'ubuntu-base.tar.gz'
$location = Join-Path $env:RUNNER_TEMP "wsl\$distro"

New-Item -ItemType Directory -Force -Path $location | Out-Null
if (-not (Test-Path $rootfs)) {
  Invoke-WebRequest -Uri 'https://cdimage.ubuntu.com/ubuntu-base/releases/24.04/release/ubuntu-base-24.04.3-base-amd64.tar.gz' -OutFile $rootfs
}
$hash = (Get-FileHash $rootfs -Algorithm SHA256).Hash.ToLower()
if ($hash -ne '6bc2cde3930ad088b3bb46fa45279e96d25bc3810f209850ecbe4722711874f9') {
  throw "ubuntu base checksum mismatch: $hash"
}

# A fresh runner can hang the WSL service and return ERROR_TIMEOUT from
# the import itself; unregister, reset the service, and retry before
# failing the job.
$attempts = 3
for ($i = 1; $i -le $attempts; $i++) {
  wsl --import $distro $location $rootfs --version 2
  $code = $LASTEXITCODE
  if ($code -eq 0) { break }
  Write-Host "wsl --import $distro failed with $code (attempt $i of $attempts)"
  if ($i -eq $attempts) { throw "wsl --import $distro failed with $code after $attempts attempts" }
  wsl --unregister $distro 2>$null
  wsl --shutdown
  Start-Sleep -Seconds 10
  Remove-Item -LiteralPath $location -Recurse -Force -ErrorAction SilentlyContinue
  New-Item -ItemType Directory -Force -Path $location | Out-Null
}

$setup = @"
set -euo pipefail
id -u $user >/dev/null 2>&1 || useradd -m -s /bin/bash -G sudo $user
# The base rootfs ships no /etc/sudoers.d, so the redirect would fail.
install -d -m 755 /etc/sudoers.d
echo '$user ALL=(ALL) NOPASSWD:ALL' > /etc/sudoers.d/$user
chmod 440 /etc/sudoers.d/$user
apt-get update -qq
DEBIAN_FRONTEND=noninteractive apt-get install -y -qq sudo git curl xz-utils util-linux ca-certificates openssh-server
mkdir -p /home/$user/.ssh /run/sshd
ssh-keygen -A
ssh-keygen -q -t ed25519 -N '' -f /home/$user/.ssh/id_ed25519
cat /home/$user/.ssh/id_ed25519.pub >> /home/$user/.ssh/authorized_keys
chmod 700 /home/$user/.ssh
chmod 600 /home/$user/.ssh/authorized_keys
chown -R ${user}:${user} /home/$user/.ssh
# installer/bootstrap.sh installs Nix with the daemon and refuses to run without
# systemd; the base image ships no /etc/wsl.conf.
if [ -e /etc/wsl.conf ]; then
  grep -Eq '^[[:space:]]*systemd[[:space:]]*=[[:space:]]*true' /etc/wsl.conf ||
    printf '\n[boot]\nsystemd=true\n' >> /etc/wsl.conf
else
  printf '[boot]\nsystemd=true\n' > /etc/wsl.conf
fi
"@

# A Windows checkout writes CRLF into this script; bash rejects the CR.
$setup = $setup -replace "`r`n", "`n" -replace "`r", "`n"

$encoded = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($setup))
# Write the script to a file so the WSL process stdin stays the caller's.
wsl -d $distro -u root --exec bash -lc "echo $encoded | base64 -d > /tmp/anix-step.sh && exec bash /tmp/anix-step.sh"
if ($LASTEXITCODE -ne 0) { throw "Ubuntu setup failed with $LASTEXITCODE" }

# Boot the distro again so the new [boot] systemd=true takes effect.
wsl.exe --shutdown
if ($LASTEXITCODE -ne 0) { throw "wsl --shutdown failed with $LASTEXITCODE" }
