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
  [string]$Flake = $env:ANIX_FLAKE,
  [string]$SelfUrl = 'https://raw.githubusercontent.com/win0na/anix/main/install.ps1',
  # Set by Invoke-Elevated: the Windows account that asked for elevation.
  [string]$ExpectedSid = ''
)
# WSL interop passes a Linux PSModulePath, which Windows PowerShell 5.1 cannot
# use. Keep the built-ins first and only existing Windows entries, so
# Get-FileHash, Get-NetFirewallRule, and Get-ScheduledTask resolve.
$builtin = @(
    (Join-Path $PSHOME 'Modules'),
    (Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\Modules'))
$existing = @($env:PSModulePath -split ';' | Where-Object {
    $_ -and -not $_.StartsWith('/') -and (Test-Path -LiteralPath $_)
})
$env:PSModulePath = (@($builtin) + $existing | Select-Object -Unique) -join ';'
if (-not $Flake) { $Flake = 'github:win0na/anix' }
$Flake = $Flake -replace '#.*$', ''
# Elevation re-downloads install.ps1 when there is no script path, so a pinned
# -Flake with the default -SelfUrl must fetch that ref, not main. A custom
# -SelfUrl still wins.
$defaultSelf = 'https://raw.githubusercontent.com/win0na/anix/main/install.ps1'
if ($SelfUrl -eq $defaultSelf) {
  $pinned = [regex]::Match($Flake, '^github:([^/]+)/([^/]+)(?:/(.+))?$')
  if ($pinned.Success) {
    $ref = if ($pinned.Groups[3].Success) { $pinned.Groups[3].Value.Trim('/') } else { 'main' }
    if ($ref) {
      $SelfUrl = "https://raw.githubusercontent.com/$($pinned.Groups[1].Value)/$($pinned.Groups[2].Value)/$ref/install.ps1"
    }
  }
}
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$env:WSL_UTF8 = '1'
function Say([string]$Message) { Write-Host "==> $Message" }
function Fail([string]$Message) { Write-Host "error: $Message" -ForegroundColor Red; exit 1 }
# UAC can run the elevated copy as another administrator. Stop before touching
# that account's profile, keys, or distro.
if ($ExpectedSid -and
  [Security.Principal.WindowsIdentity]::GetCurrent().User.Value -ne $ExpectedSid) {
  Fail 'elevation changed the Windows account; sign in as an administrator of the same account'
}
function Test-Admin {
  $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
  (New-Object Security.Principal.WindowsPrincipal -ArgumentList $identity).IsInRole(
    [Security.Principal.WindowsBuiltInRole]::Administrator)
}
# WSL_UTF8=1 makes wsl.exe UTF-8; the NUL strip also covers an old WSL that ignores it.
function Get-Distros {
  $saved = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
  [Console]::OutputEncoding = [Text.Encoding]::UTF8
  # A shutdown can make wsl -l -q briefly print nothing; an empty list is not
  # proof that a distro is absent. Probe again before believing it.
  $names = @()
  for ($i = 0; $i -lt 3; $i++) {
    $names = @(& wsl.exe -l -q 2>$null |
      ForEach-Object { ($_ -replace "[\uFEFF\uFFFD`0]", '').Trim() } |
      Where-Object { $_ })
    if ($names.Count -gt 0) { break }
    if ($i -lt 2) { Start-Sleep -Seconds 1 }
  }
  $ErrorActionPreference = $saved
  $names
}
function Clear-AnixDir([string]$Path) {
  for ($i = 0; $i -lt 10; $i++) {
    if (-not (Test-Path -LiteralPath $Path)) { return $true }
    Remove-Item -LiteralPath $Path -Recurse -Force -ErrorAction SilentlyContinue; Start-Sleep -Milliseconds 500
  }
  -not (Test-Path -LiteralPath $Path)
}
function Test-AnixDisk([string]$Path) {
  if (-not (Test-Path -LiteralPath $Path -PathType Container)) { return $false }
  # A qualifying disk file wins even if stray files sit beside it: a real disk
  # is never "safe to clear". Only a directory with no such file is false.
  foreach ($item in @(Get-ChildItem -LiteralPath $Path -Force)) {
    if ($item.PSIsContainer) { continue }
    if ($item.Name -in @('ext4.vhdx', 'disk') -and $item.Length -ge 1MB) { return $true }
  }
  $false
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
  $sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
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
  $tempScript = $null
  if ([string]::IsNullOrWhiteSpace($scriptPath)) {
    # `irm ... | iex` has no script path. Save the published copy to a unique
    # temp .ps1 file so a concurrent run cannot overwrite it, and pass -File.
    $stem = [IO.Path]::GetTempFileName()
    $tempScript = [IO.Path]::ChangeExtension($stem, '.ps1')
    Remove-Item -LiteralPath $stem -Force -ErrorAction SilentlyContinue
    $scriptPath = $tempScript
    Say "saving install.ps1 to $scriptPath for elevation"
    try {
      $text = Invoke-RestMethod -Uri $SelfUrl
      Set-Content -LiteralPath $scriptPath -Value $text -Encoding UTF8
    } catch {
      Remove-Item -LiteralPath $tempScript -Force -ErrorAction SilentlyContinue
      Fail "could not save install.ps1 for elevation: $($_.Exception.Message)"
    }
  }
  $forward = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $scriptPath,
    '-Action', $Action, '-Distro', $Distro, '-Destination', $Destination,
    '-ImageUrl', $ImageUrl, '-ImageSha256', $ImageSha256, '-User', $User, '-Flake', $Flake,
    '-SelfUrl', $SelfUrl, '-ExpectedSid', $sid)
  if ($Yes) { $forward += '-Yes' }
  if ($Migrate) { $forward += '-Migrate' }
  if ($NoMac) { $forward += '-NoMac' }
  Say 'restarting elevated with gsudo'
  & $gsudo -- powershell.exe @forward
  $code = $LASTEXITCODE
  if ($tempScript) { Remove-Item -LiteralPath $tempScript -Force -ErrorAction SilentlyContinue }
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
  $tmp = "$path.tmp"
  try {
    # Write beside the target, then rename: an interrupted write never leaves a
    # truncated .wslconfig that WSL would fail to parse.
    [IO.File]::WriteAllLines($tmp, [string[]]$kept, (New-Object Text.UTF8Encoding($false)))
    Move-Item -LiteralPath $tmp -Destination $path -Force
  } catch {
    Remove-Item -LiteralPath $tmp -Force -ErrorAction SilentlyContinue
    throw
  }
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
    if (Test-AnixDisk $dest) {
      Fail "a WSL disk already exists at $dest; run wsl --unregister $Distro (if registered) or move it aside"
    }
    if (-not (Clear-AnixDir $dest)) { throw "could not remove $dest; close anything using it and rerun" }
    $created = $true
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
  # -User is the Linux login the CLI resolved; use it verbatim.
  try {
    $taskAction = New-ScheduledTaskAction -Execute 'wsl.exe' `
      -Argument "-d `"$Distro`" -u `"$User`" --exec /run/current-system/sw/bin/sleep infinity"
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
  Get-Content -LiteralPath "$key.pub" | Write-Host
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
    # A 0 here can still mean the feature is enabled but pending a reboot;
    # fail before the 1.5 GB image download, not after it.
    if (-not (Test-Wsl)) {
      Fail 'Windows needs a restart; rerun install.ps1 after it restarts'
    }
  }
  Ensure-SshKey; Set-Interop
  # [interop] and the rest of .wslconfig only apply to a fresh WSL VM, so shut
  # down once here, before any import or install starts.
  Say 'shutting down WSL so the interop settings apply'
  $saved = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
  & wsl.exe --shutdown | Out-Null
  $ErrorActionPreference = $saved
  if ($Migrate) {
    $ubuntu = Find-Ubuntu
    if ($ubuntu) {
      $flags = '--migrate'
      if ($Yes) { $flags += ' --yes' }
      if ($NoMac) { $flags += ' --no-mac' }
      # --exec without -u runs the distro default, which is root on a fresh
      # Ubuntu; the inner install refuses root. Probe the Windows login first,
      # then fail rather than migrate as the wrong user. root's PATH has no id,
      # hence the absolute paths.
      $runAs = $User
      $saved = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
      & wsl.exe -d $ubuntu -u $runAs -- /run/current-system/sw/bin/id -u $runAs 2>$null | Out-Null
      if ($LASTEXITCODE -ne 0) {
        & wsl.exe -d $ubuntu -u $runAs -- /usr/bin/id -u $runAs 2>$null | Out-Null
      }
      $ErrorActionPreference = $saved
      if ($LASTEXITCODE -ne 0) {
        Fail "the Ubuntu distro has no $runAs login; start it once as that user or pass -User"
      }
      Say "migrating from $ubuntu as $runAs"
      # A running distro cannot export itself through wsl.exe, so stop it and
      # export from Windows here; the inner CLI only encrypts the tar. The next
      # `wsl -d $ubuntu` command starts the distro again.
      $tar = Join-Path $env:TEMP 'anix-ubuntu-backup.tar'
      Remove-Item -LiteralPath $tar -Force -ErrorAction SilentlyContinue
      Say "exporting $ubuntu to $tar"
      & wsl.exe --terminate $ubuntu | Out-Null
      & wsl.exe --export $ubuntu $tar | Out-Host
      if ($LASTEXITCODE -ne 0) {
        Remove-Item -LiteralPath $tar -Force -ErrorAction SilentlyContinue
        Fail "wsl --export $ubuntu failed with $LASTEXITCODE"
      }
      # The inner install.sh must import the same image as this script.
      $imageEnv = "ANIX_IMAGE_URL='$ImageUrl' ANIX_IMAGE_SHA='$ImageSha256' ANIX_BACKUP_TAR='$tar'"
      # Prefer the install.sh staged next to this script (or the repo root), so
      # the inner run uses the same revision as the CLI. base64 keeps the shell
      # bytes intact; the argument must avoid double quotes because PowerShell
      # 5.1 splits them before wsl.exe sees them.
      $staged = if ($PSScriptRoot) { Join-Path $PSScriptRoot 'install.sh' } else { '' }
      $b64 = ''
      if ($staged -and (Test-Path -LiteralPath $staged)) {
        $b64 = [Convert]::ToBase64String([IO.File]::ReadAllBytes($staged))
      }
      if ($b64) {
        $inner = "printf '%s' '$b64' | base64 -d > /tmp/anix-install.sh && " +
          "$imageEnv ANIX_FLAKE='$Flake' bash /tmp/anix-install.sh $flags"
      } else {
        # `irm | iex` has no script path; fetch the same revision as this
        # script instead of hard-coding main.
        $url = $SelfUrl -replace 'install\.ps1$', 'install.sh'
        $inner = "f=`$(mktemp); trap 'rm -f `$f' EXIT; curl -fsSL '$url' -o `$f && " +
          "$imageEnv ANIX_FLAKE='$Flake' bash `$f $flags"
      }
      # --exec keeps stdin on the console, so an interactive inner install can
      # still prompt.
      & wsl.exe -d $ubuntu -u $runAs --exec bash -lc $inner
      $code = $LASTEXITCODE
      Remove-Item -LiteralPath $tar -Force -ErrorAction SilentlyContinue
      exit $code
    }
    Write-Warning 'no Ubuntu WSL distro to migrate; installing fresh'
  }
  $anixUser = ConvertTo-AnixName $User
  $needsProvision = $true
  if ((Get-Distros) -contains $Distro) {
    if (-not $Yes) {
      if ([Console]::IsInputRedirected) { Fail "$Distro exists; rerun with -Yes to reuse it" }
      $answer = Read-Host "Reuse the existing $Distro distro? [Y/n]"
      if ($answer -and $answer -notmatch '^[Yy]') {
        Write-Host "wsl --unregister $Distro"
        exit 1
      }
    }
    # A failed first provision, or Import followed by Install, leaves the
    # distro without the login; probe instead of assuming reuse is done. root's
    # PATH from wsl --exec has no id, hence the absolute path.
    $saved = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
    & wsl.exe -d $Distro -u root -- /run/current-system/sw/bin/id -u $anixUser 2>$null | Out-Null
    $hasUser = ($LASTEXITCODE -eq 0)
    $ErrorActionPreference = $saved
    if ($hasUser) {
      $needsProvision = $false
      Say "skipping root provisioning; $Distro already has $anixUser"
    } else {
      Say "$Distro is missing the $anixUser login; provisioning it"
    }
  } else {
    Invoke-Import
  }
  $runAs = $User
  if ($needsProvision) {
    Say "provisioning $anixUser in $Distro"
    $provision = @('-d', $Distro, '-u', 'root', '--', '/run/current-system/sw/bin/env', "ANIX_FLAKE=$Flake",
      '/run/current-system/sw/bin/nix',
      '--extra-experimental-features', 'nix-command flakes', 'run',
      "$Flake#anix", '--', 'install', '--provision-user', $anixUser, '--yes')
    $lines = New-Object System.Collections.Generic.List[string]
    $saved = $ErrorActionPreference; $ErrorActionPreference = 'Continue'; & wsl.exe @provision 2>&1 | ForEach-Object { $lines.Add([string]$_); Write-Host $_ }; $ErrorActionPreference = $saved
    if ($LASTEXITCODE -ne 0) {
      Write-Host ''
      $lines | Select-Object -Last 15 | ForEach-Object { Write-Host $_ }
      Fail "provisioning $anixUser failed; see the output above"
    }
    # The root provision builds /root/.config/anix; a second Windows user on
    # this distro would inherit that checkout. Remove only that path.
    $saved = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
    & wsl.exe -d $Distro -u root -- /run/current-system/sw/bin/rm -rf /root/.config/anix 2>$null | Out-Null
    $ErrorActionPreference = $saved
    & wsl.exe --terminate $Distro | Out-Null
    $runAs = $anixUser
  } else {
    # A reused distro keeps the account it already has; prefer -User, else the
    # sanitized name a previous provision created.
    & wsl.exe -d $Distro -u root -- /run/current-system/sw/bin/id -u $runAs *> $null
    if ($LASTEXITCODE -ne 0) { $runAs = $anixUser }
  }
  Say "running anix install as $runAs"
  $install = @('-d', $Distro, '-u', $runAs, '--', '/run/current-system/sw/bin/env', "ANIX_FLAKE=$Flake",
    '/run/current-system/sw/bin/nix',
    '--extra-experimental-features', 'nix-command flakes', 'run',
    "$Flake#anix", '--', 'install')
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
