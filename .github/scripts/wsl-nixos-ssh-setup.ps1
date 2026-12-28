$ErrorActionPreference = 'Stop'
choco install gsudo -y --no-progress
if ($LASTEXITCODE -ne 0) { throw "choco install gsudo failed" }

# gsudo cannot show UAC from an SSH session. Cache one elevation here,
# in the elevated runner, so the SSH child reuses it.
gsudo config CacheDuration 03:00:00
gsudo cache on
if ($LASTEXITCODE -ne 0) { throw "gsudo cache on failed with $LASTEXITCODE" }

Add-WindowsCapability -Online -Name OpenSSH.Server~~~~0.0.1.0 | Out-Null
Set-Service sshd -StartupType Automatic
Start-Service sshd

$key = Join-Path $env:USERPROFILE '.ssh\anix_ci'
New-Item -ItemType Directory -Force -Path (Split-Path $key) | Out-Null
$keygen = Start-Process -FilePath 'ssh-keygen.exe' -ArgumentList @('-q', '-t', 'ed25519', '-N', '""', '-f', $key) -Wait -NoNewWindow -PassThru
if ($keygen.ExitCode -ne 0) { throw "ssh-keygen failed with $($keygen.ExitCode)" }

$adminKeys = Join-Path $env:ProgramData 'ssh\administrators_authorized_keys'
New-Item -ItemType Directory -Force -Path (Split-Path $adminKeys) | Out-Null
Get-Content "$key.pub" | Add-Content $adminKeys
icacls $adminKeys /inheritance:r /grant 'Administrators:F' /grant 'SYSTEM:F' | Out-Null
Add-Content -Path $env:GITHUB_ENV -Value "ANIX_CI_KEY=$key"
