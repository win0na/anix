#Requires -Version 5.1
# Windows side of the anix install; the CLI stages this to %LOCALAPPDATA%\anix and drives one -Action (elevated via gsudo).
param(
  [ValidateSet('Install', 'Import', 'Firewall', 'KeepAlive', 'Tssh', 'Interop')]
  [string]$Action = 'Install',
  [switch]$Yes,
  [switch]$Migrate,
  [switch]$NoMac,
  [string]$Distro = 'NixOS',
  [string]$Destination = "$env:LOCALAPPDATA\anix\$Distro",
  [string]$ImageUrl = 'https://github.com/nix-community/NixOS-WSL/releases/download/2605.7.2/nixos.wsl',
  [string]$ImageSha256 = 'e7180ad555fdcb8e1e057e2ef056de467603a5e502ff8531053738371be3f6b9',
  [string]$User = $env:USERNAME,
  [string]$SelfUrl = 'https://raw.githubusercontent.com/win0na/anix/main/install.ps1'
)
# WSL interop can pass a Linux PSModulePath; restore the built-in modules.
if ($env:PSModulePath -notmatch 'WindowsPowerShell') {
  $env:PSModulePath = [IO.Path]::Combine($PSHOME, 'Modules')
}
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$env:WSL_UTF8 = '1'
function Say([string]$Message) { Write-Host "==> $Message" }
function Fail([string]$Message) { Write-Host "error: $Message" -ForegroundColor Red; exit 1 }
function Test-Admin {
  $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
  (New-Object Security.Principal.WindowsPrincipal -ArgumentList $identity).IsInRole(
    [Security.Principal.WindowsBuiltInRole]::Administrator)
}
# WSL_UTF8=1 makes wsl.exe UTF-8; the NUL strip also covers an old WSL that ignores it.
function Get-Distros {
  $saved = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
  [Console]::OutputEncoding = [Text.Encoding]::UTF8
  $names = & wsl.exe -l -q 2>$null
  $ErrorActionPreference = $saved
  @($names | ForEach-Object { ($_ -replace "[\uFEFF\uFFFD`0]", '').Trim() } | Where-Object { $_ })
}
function Clear-AnixDir([string]$Path) {
  for ($i = 0; $i -lt 10; $i++) {
    if (-not (Test-Path -LiteralPath $Path)) { return $true }
    Remove-Item -LiteralPath $Path -Recurse -Force -ErrorAction SilentlyContinue; Start-Sleep -Milliseconds 500
  }
  -not (Test-Path -LiteralPath $Path)
}
function Test-AnixDiskDir([string]$Path) {
  if (-not (Test-Path -LiteralPath $Path)) { return $true }
  if (-not (Test-Path -LiteralPath $Path -PathType Container)) { return $false }
  foreach ($item in @(Get-ChildItem -LiteralPath $Path -Force)) {
    if ($item.PSIsContainer -or $item.Name -notin @('ext4.vhdx', 'disk') -or $item.Length -lt 1MB) { return $false }
  }
  $true
}
function ConvertTo-AnixName([string]$Name) {
  $n = $Name
  if ($n.Contains('\')) { $n = $n.Split('\')[-1] }
  $n = ($n -replace '@.*$', '').ToLower() -replace '[^a-z0-9._-]', '-'
  $n = ($n -replace '\.', '-' -replace '-+', '-').Trim('-')
  if (-not $n) { $n = 'anix' }
  if ($n -match '^[0-9]') { $n = "u$n" }
  if ($n.Length -gt 32) { $n = $n.Substring(0, 32).TrimEnd('-') }
  $n
}
function Get-Gsudo {
  $cmd = Get-Command gsudo -ErrorAction SilentlyContinue
  if ($cmd) { return $cmd.Source }
  $exe = Join-Path $env:ProgramFiles 'gsudo\Current\gsudo.exe'; if (Test-Path -LiteralPath $exe) { return $exe }
  $null
}
function Invoke-Elevated {
  $gsudo = Get-Gsudo
  if (-not $gsudo -and (Get-Command winget.exe -ErrorAction SilentlyContinue)) {
    Say 'installing gsudo'
    & winget.exe install --id gerardog.gsudo -e --silent --accept-package-agreements --accept-source-agreements | Out-Host
    $gsudo = Get-Gsudo
  }
  if (-not $gsudo) {
    Fail "Windows administrator rights are required. Run once at the machine from an elevated PowerShell:
  powershell.exe -NoProfile -ExecutionPolicy Bypass -File `"$PSCommandPath`" -Action $Action
or install gsudo, cache one elevation with 'gsudo cache on', and rerun from SSH."
  }
  $scriptPath = $PSCommandPath
  if ([string]::IsNullOrWhiteSpace($scriptPath)) {
    # `irm ... | iex` has no script path. Save the published copy so the
    # elevated child can run a real file; the piped text is not recoverable.
    $scriptPath = Join-Path $env:TEMP 'anix-install.ps1'
    Say "saving install.ps1 to $scriptPath for elevation"
    try {
      $text = Invoke-RestMethod -Uri $SelfUrl
      Set-Content -LiteralPath $scriptPath -Value $text -Encoding UTF8
    } catch {
      Fail "could not save install.ps1 for elevation: $($_.Exception.Message)"
    }
  }
  $forward = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $scriptPath,
    '-Action', $Action, '-Distro', $Distro, '-Destination', $Destination,
    '-ImageUrl', $ImageUrl, '-ImageSha256', $ImageSha256, '-User', $User)
  if ($Yes) { $forward += '-Yes' }
  if ($Migrate) { $forward += '-Migrate' }
  if ($NoMac) { $forward += '-NoMac' }
  Say 'restarting elevated with gsudo'
  & $gsudo -- powershell.exe @forward
  $code = $LASTEXITCODE
  if ($null -eq $code) { $code = 1 }
  exit $code
}
function Set-Interop {
  $path = Join-Path $env:USERPROFILE '.wslconfig'
  $lines = @(); if (Test-Path -LiteralPath $path) { $lines = @(Get-Content -LiteralPath $path) }
  $kept = New-Object System.Collections.Generic.List[string]; $skip = $false
  foreach ($line in $lines) {
    if ($line -match '^\s*\[interop\]\s*$') { $skip = $true; continue }
    if ($skip -and $line -match '^\s*\[') { $skip = $false }
    if (-not $skip) { $kept.Add($line) }
  }
  while ($kept.Count -gt 0 -and [string]::IsNullOrWhiteSpace($kept[$kept.Count - 1])) { $kept.RemoveAt($kept.Count - 1) }
  if ($kept.Count -gt 0) { $kept.Add('') }
  $kept.Add('[interop]'); $kept.Add('enabled=true'); $kept.Add('appendWindowsPath=false')
  $text = ($kept -join [Environment]::NewLine) + [Environment]::NewLine
  if ((Test-Path -LiteralPath $path) -and ([IO.File]::ReadAllText($path) -ceq $text)) { Say 'interop already set'; return }
  [IO.File]::WriteAllLines($path, [string[]]$kept, (New-Object Text.UTF8Encoding($false)))
  Say "wrote [interop] to $path"
}
function Get-Image {
  $dir = Join-Path $env:TEMP 'anix'; New-Item -ItemType Directory -Force -Path $dir | Out-Null
  $image = Join-Path $dir 'nixos.wsl'; $expected = $ImageSha256.ToLower()
  if ((Test-Path -LiteralPath $image) -and
    ((Get-FileHash -LiteralPath $image -Algorithm SHA256).Hash.ToLower() -eq $expected)) { return $image }
  Say "downloading $ImageUrl"
  $part = "$image.part"; Remove-Item -LiteralPath $part -Force -ErrorAction SilentlyContinue
  $curl = Join-Path $env:SystemRoot 'System32\curl.exe'
  if (Test-Path -LiteralPath $curl) {
    & $curl -fL --retry 3 -o $part $ImageUrl
    $ok = ($LASTEXITCODE -eq 0)
  } else {
    Invoke-WebRequest -Uri $ImageUrl -OutFile $part -UseBasicParsing
    $ok = (Test-Path -LiteralPath $part)
  }
  if (-not $ok) {
    Remove-Item -LiteralPath $part -Force -ErrorAction SilentlyContinue
    Fail 'the image download failed; rerun install.ps1'
  }
  $actual = (Get-FileHash -LiteralPath $part -Algorithm SHA256).Hash.ToLower()
  if ($actual -ne $expected) {
    Remove-Item -LiteralPath $part -Force
    Fail "image checksum mismatch: $actual"
  }
  Move-Item -LiteralPath $part -Destination $image -Force
  $image
}
# CLI-called from inside a running distro: never wsl --shutdown or terminate here.
function Invoke-Import {
  $dest = [IO.Path]::GetFullPath($Destination)
  $base = [IO.Path]::GetFullPath((Join-Path $env:LOCALAPPDATA 'anix')).TrimEnd('\')
  if (-not $dest.StartsWith($base + '\', [StringComparison]::OrdinalIgnoreCase)) {
    Fail "Destination must be under $base"
  }
  if ((Split-Path -Leaf $dest) -ne $Distro) { throw "destination $dest must end with the distro name $Distro" }
  if ((Get-Distros) -contains $Distro) {
    if ($Yes) { Say "reusing $Distro"; return }
    Fail "$Distro is already registered; unregister it or choose another -Distro"
  }
  $created = -not (Test-Path -LiteralPath $dest)
  if (-not $created) {
    if (Test-AnixDiskDir $dest) {
      if (-not (Clear-AnixDir $dest)) { throw "could not remove $dest; close anything using it and rerun" }
      $created = $true
    } else {
      throw "destination $dest is not empty and is not a WSL disk; move it aside, then rerun"
    }
  }
  $image = Get-Image; [IO.Directory]::CreateDirectory($dest) | Out-Null
  Say "importing $Distro"
  & wsl.exe --install --from-file $image --name $Distro --no-launch --location $dest | Out-Host
  if ($LASTEXITCODE -ne 0) {
    if ((Get-Distros) -contains $Distro) { & wsl.exe --unregister $Distro | Out-Null }
    if ($created -and -not (Clear-AnixDir $dest)) { throw "could not remove $dest; close anything using it and rerun" }
    & wsl.exe --import $Distro $dest $image --version 2 | Out-Host
  }
  if ($LASTEXITCODE -ne 0) {
    if ((Get-Distros) -contains $Distro) { & wsl.exe --unregister $Distro | Out-Null }
    if ($created -and -not (Clear-AnixDir $dest)) { throw "could not remove $dest; close anything using it and rerun" }
    Fail "could not import $Distro"
  }
  Say "imported $Distro"
}
function Set-Firewall {
  if (-not (Get-Command New-NetFirewallHyperVRule -ErrorAction SilentlyContinue)) {
    Write-Warning 'New-NetFirewallHyperVRule is unavailable; skipping the TCP 2049 rule'
    return
  }
  $rule = 'WSL-nfsd-2049'; try {
    if (Get-NetFirewallHyperVRule -Name $rule -ErrorAction SilentlyContinue) { Remove-NetFirewallHyperVRule -Name $rule }
    New-NetFirewallHyperVRule -Name $rule -DisplayName 'WSL nfsd TCP 2049' `
      -Direction Inbound -Action Allow -VMCreatorId '{40E0AC32-46A5-438A-A0B2-2B479E8F2E90}' `
      -Protocol TCP -LocalPorts 2049 -RemoteAddresses '100.64.0.0/10' | Out-Null
    Say 'opened TCP 2049 for the WSL VM'
  } catch {
    Write-Warning "could not set the firewall rule: $($_.Exception.Message)"
  }
}
function Set-KeepAlive {
  $name = ConvertTo-AnixName $User
  try {
    $taskAction = New-ScheduledTaskAction -Execute 'wsl.exe' `
      -Argument "-d `"$Distro`" -u `"$name`" --exec /run/current-system/sw/bin/sleep infinity"
    $trigger = New-ScheduledTaskTrigger -AtLogOn
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-ScheduledTaskPrincipal -UserId $identity.User.Value -LogonType Interactive
    $settings = New-ScheduledTaskSettingsSet -ExecutionTimeLimit ([TimeSpan]::Zero) `
      -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
    Register-ScheduledTask -TaskName 'anix-wsl' -Action $taskAction -Trigger $trigger `
      -Principal $principal -Settings $settings -Force | Out-Null
    try { Start-ScheduledTask -TaskName 'anix-wsl' }
    catch { Write-Warning "could not start anix-wsl: $($_.Exception.Message)" }
    Say 'registered the anix-wsl logon task'
  } catch {
    Write-Warning "could not register anix-wsl: $($_.Exception.Message)"
  }
}
function Install-Tssh {
  if (-not (Get-Command winget.exe -ErrorAction SilentlyContinue)) {
    Write-Warning 'winget not found; install tssh from https://github.com/trzsz/trzsz-ssh/releases'
    return
  }
  try {
    $saved = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
    $listed = (& winget.exe list --id trzsz.tssh --exact --accept-source-agreements 2>&1 | Out-String)
    $ErrorActionPreference = $saved
    Write-Host $listed
    if ($listed -match 'trzsz\.tssh') { Say 'tssh is installed'; return }
    & winget.exe install --id trzsz.tssh --exact --silent --accept-package-agreements --accept-source-agreements | Out-Host
    if ($LASTEXITCODE -ne 0) { Write-Warning 'could not install tssh; run: winget install trzsz.tssh' }
  } catch {
    Write-Warning "could not install tssh: $($_.Exception.Message)"
  }
}
function Ensure-SshKey {
  $dir = Join-Path $env:USERPROFILE '.ssh'; $key = Join-Path $dir 'id_ed25519'
  New-Item -ItemType Directory -Force -Path $dir | Out-Null
  if (-not (Test-Path -LiteralPath $key)) {
    $sshKeygen = Join-Path $env:SystemRoot 'System32\OpenSSH\ssh-keygen.exe'
    if (-not (Test-Path -LiteralPath $sshKeygen)) { $sshKeygen = 'ssh-keygen.exe' }
    # ArgumentList is joined without PowerShell escaping, so the CRT sees -N "".
    $keygen = Start-Process -FilePath $sshKeygen -Wait -NoNewWindow -PassThru -ArgumentList @(
      '-q', '-t', 'ed25519', '-N', '""', '-C', "`"anix@$env:COMPUTERNAME`"", '-f', "`"$key`"")
    if ($keygen.ExitCode -ne 0) { Fail "could not create $key" }
  }
  $owner = [Security.Principal.WindowsIdentity]::GetCurrent().Name
  & icacls.exe $key /inheritance:r /grant:r "${owner}:(R,W)" | Out-Null
  Say "SSH key: $key.pub"
}
function Test-Wsl {
  if (-not (Get-Command wsl.exe -ErrorAction SilentlyContinue)) { return $false }
  $saved = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
  & wsl.exe --status *> $null
  $ready = ($LASTEXITCODE -eq 0); $ErrorActionPreference = $saved; $ready
}
function Find-Ubuntu {
  foreach ($candidate in Get-Distros) {
    $saved = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
    $release = & wsl.exe -d $candidate -u root -- cat /etc/os-release 2>$null; $ErrorActionPreference = $saved
    if ($LASTEXITCODE -eq 0 -and ($release -join "`n") -match 'ID=ubuntu') { return $candidate }
  }
}
function Invoke-Install {
  $saved = $ErrorActionPreference; $ErrorActionPreference = 'Continue'; & wsl.exe --update | Out-Host
  if ($LASTEXITCODE -ne 0) { Write-Warning 'wsl --update failed; continuing with the installed WSL' }
  $ErrorActionPreference = $saved
  if (-not (Test-Wsl)) {
    Say 'installing WSL'
    & wsl.exe --install --no-distribution | Out-Host
    if ($LASTEXITCODE -eq 3010) {
      Write-Host 'Windows needs a reboot; rerun install.ps1 after it restarts.'
      exit 3010
    }
    if ($LASTEXITCODE -ne 0) { Fail "wsl --install failed with exit code $LASTEXITCODE" }
  }
  Ensure-SshKey; Set-Interop
  if ($Migrate) {
    $ubuntu = Find-Ubuntu
    if ($ubuntu) {
      $flags = '--migrate'
      if ($Yes) { $flags += ' --yes' }
      if ($NoMac) { $flags += ' --no-mac' }
      Say "migrating from $ubuntu"
      & wsl.exe -d $ubuntu -- bash -lc "curl -fsSL https://raw.githubusercontent.com/win0na/anix/main/install.sh | bash -s -- $flags"
      exit $LASTEXITCODE
    }
    Write-Warning 'no Ubuntu WSL distro to migrate; installing fresh'
  }
  if ((Get-Distros) -contains $Distro) {
    if (-not $Yes) {
      if ([Console]::IsInputRedirected) { Fail "$Distro exists; rerun with -Yes to reuse it" }
      $answer = Read-Host "Reuse the existing $Distro distro? [Y/n]"
      if ($answer -and $answer -notmatch '^[Yy]') {
        Write-Host "wsl --unregister $Distro"
        exit 1
      }
    }
  } else {
    Invoke-Import
  }
  $anixUser = ConvertTo-AnixName $User
  Say "provisioning $anixUser in $Distro"
  $provision = @('-d', $Distro, '-u', 'root', '--', '/run/current-system/sw/bin/nix',
    '--extra-experimental-features', 'nix-command flakes', 'run',
    'github:win0na/anix#anix', '--', 'install', '--provision-user', $anixUser, '--yes')
  $lines = New-Object System.Collections.Generic.List[string]
  $saved = $ErrorActionPreference; $ErrorActionPreference = 'Continue'; & wsl.exe @provision 2>&1 | ForEach-Object { $lines.Add([string]$_); Write-Host $_ }; $ErrorActionPreference = $saved
  if ($LASTEXITCODE -ne 0) {
    Write-Host ''
    $lines | Select-Object -Last 15 | ForEach-Object { Write-Host $_ }
    Fail "provisioning $anixUser failed; see the output above"
  }
  & wsl.exe --terminate $Distro | Out-Null
  Say "running anix install as $anixUser"
  $install = @('-d', $Distro, '-u', $anixUser, '--', '/run/current-system/sw/bin/nix',
    '--extra-experimental-features', 'nix-command flakes', 'run',
    'github:win0na/anix#anix', '--', 'install')
  if ($Yes) { $install += '--yes' }
  if ($NoMac) { $install += '--no-mac' }
  & wsl.exe @install | Out-Host
  if ($LASTEXITCODE -ne 0) { Fail 'anix install failed; rerun it inside the distro' }
  Say 'done'; Write-Host 'anix install adds the firewall rule, the keep-alive task, and tssh through the helper.'
}

if (-not (Test-Admin)) {
  if ($Action -eq 'Import') { Fail 'Import needs an elevated PowerShell; the anix CLI stages it through gsudo' }
  if ($Action -in @('Install', 'Firewall', 'KeepAlive')) { Invoke-Elevated }
}
switch ($Action) {
  'Import' { Invoke-Import }
  'Firewall' { Set-Firewall }
  'KeepAlive' { Set-KeepAlive }
  'Tssh' { Install-Tssh }
  'Interop' { Set-Interop }
  'Install' { Invoke-Install }
}
exit 0
