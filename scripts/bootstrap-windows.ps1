#Requires -Version 5.1
<#
.SYNOPSIS
Prepare Windows for the anix NixOS-WSL host.

.DESCRIPTION
Updates WSL, writes .wslconfig, opens TCP 2049 for the NixOS VM, downloads
and verifies the NixOS-WSL image, installs it, runs the first switch, and
registers the logon task. It never unregisters or deletes a distribution.
If the NixOS distribution already exists, the install step is skipped and the
remaining steps run again. Unless NoBootstrap is set, the helper finishes by
running scripts/install inside the new distribution.

Administrator rights are a prerequisite. Run it from an elevated PowerShell, or
over SSH after caching one elevation with `gsudo cache on`; the script restarts
itself under gsudo when it is not elevated and a cache is live.

Over SSH, -NoShutdown is implied, prompts require -Yes or a console, and the
installer is attached in the current session instead of printed as a command.

.PARAMETER Yes
Accept the prompts. Required when there is no console.

.PARAMETER ImageUrl
NixOS-WSL image URL. Default the 2605.7.2 nixos.wsl asset.

.PARAMETER ImageSha256
Expected SHA-256 of the image. Default the published 2605.7.2 digest.

.PARAMETER RepoUrl
Git URL of the anix fork to clone. Default $env:ANIX_REPO_URL, then
https://github.com/win0na/anix.git.

.PARAMETER MacUser
macOS account short name for amac. Written to local/anix.toml before the
install runs.

.PARAMETER MacHost
Mac Tailscale/MagicDNS name for amac. Default amac. Written to
local/anix.toml.

.PARAMETER ProjectsDir
Project root. A relative name stays under the anix home; an absolute path is
used as-is. Written to local/anix.toml.

.PARAMETER NoBootstrap
Stop after the clone. Do not run scripts/install inside the new distribution.

.PARAMETER PrepareOnly
Install and configure WSL only. Implies NoFirstSwitch, NoClone, and NoBootstrap.

.PARAMETER NoMac
Do not run the Mac phase.

.PARAMETER NetworkingMode
WSL networking mode written to .wslconfig. Default mirrored. Use nat on
Windows Server or where mirrored networking is unavailable; port forwarding for
the Mac then needs a separate netsh portproxy rule.
#>
param(
  [switch]$Yes,
  [switch]$SkipWslUpdate,
  [switch]$SkipFirewall,
  [switch]$NoShutdown,
  [switch]$NoFirstSwitch,
  [switch]$NoClone,
  [switch]$NoBootstrap,
  [switch]$PrepareOnly,
  [switch]$NoMac,
  [switch]$NoTask,
  [string]$DistroName = "NixOS",
  [string]$AnixUser = "",
  [string]$MacUser = "",
  [string]$MacHost = "",
  [string]$ProjectsDir = "",
  [string]$RepoUrl = "",
  [string]$ImageUrl = "https://github.com/nix-community/NixOS-WSL/releases/download/2605.7.2/nixos.wsl",
  [string]$ImageSha256 = "e7180ad555fdcb8e1e057e2ef056de467603a5e502ff8531053738371be3f6b9",
  [string]$ImagePath = "",
  [string]$Location = "",
  [string]$Memory = "24GB",
  [ValidateSet("mirrored", "nat")]
  [string]$NetworkingMode = "mirrored"
)

$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"
# Without this, PowerShell 5.1 decodes wsl.exe output as OEM and the version
# check below silently never matches.
$env:WSL_UTF8 = "1"
$logDir = Join-Path $env:TEMP "anix"
New-Item -ItemType Directory -Force -Path $logDir | Out-Null
$logPath = Join-Path $logDir "anix-bootstrap-windows.log"
try { Start-Transcript -Path $logPath -Force | Out-Null } catch { $logPath = "" }
# The elevated window closes on exit, so print the failure first and pause; a
# trap that runs Stop-Transcript first loses the message from the console.
function Stop-Log {
  if ($logPath) { try { Stop-Transcript | Out-Null } catch { } }
}
# Printing a generated private key must not reach the transcript file. Pair
# these around the print so the log resumes on the same path.
function Suspend-Log {
  if (-not $logPath) { return $true }
  try { Stop-Transcript | Out-Null; return $true } catch { return $false }
}
function Resume-Log {
  if ($logPath) { try { Start-Transcript -Path $logPath -Append | Out-Null } catch { } }
}
function Pause-OnFailure {
  if (-not $Yes -and $HasConsole) { Read-Host "Press Enter to close" }
}
trap {
  Write-Host ""
  Write-Host "ERROR: $($_.Exception.Message)"
  if ($logPath) { Write-Host "Log: $logPath" }
  Write-Host "Fix the error above, then rerun this script."
  Stop-Log
  Pause-OnFailure
  exit 1
}
$Distro = $DistroName
if ([string]::IsNullOrWhiteSpace($Distro)) { throw "DistroName is empty" }

# A console can answer Read-Host; an SSH command, a CI step, or a pipe cannot.
$HasConsole = -not [Console]::IsInputRedirected -and $Host.Name -eq "ConsoleHost"
$Remote = -not [string]::IsNullOrEmpty($env:SSH_CONNECTION)
# The caller owns the SSH session; never shut WSL down under it.
if ($Remote) { $NoShutdown = $true }

function Ask([string]$Prompt, [string]$Default) {
  if (-not $HasConsole) {
    throw "no console for '$Prompt'; pass the value as a parameter or rerun with -Yes"
  }
  $answer = Read-Host $Prompt
  if ([string]::IsNullOrWhiteSpace($answer)) { return $Default }
  return $answer
}

function Test-Admin {
  $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
  $principal = New-Object Security.Principal.WindowsPrincipal($identity)
  return $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

# PowerShell 5.1 does not escape embedded double quotes when it builds a native
# command line, so a bash script passed through -lc arrives truncated. Encode
# the script as base64; the command line then carries no quotes at all.
function Invoke-WslScript {
  param(
    [string]$Distribution,
    [string]$User,
    [string]$Script
  )
  $bytes = [Text.Encoding]::UTF8.GetBytes($Script.Replace("`r", ""))
  $encoded = [Convert]::ToBase64String($bytes)
  # Out-Host keeps the command's stdout out of the function's return value,
  # which would otherwise be an array holding both the output and the code.
  # Do not use a login shell: the NixOS-WSL image prints its welcome banner
  # from /etc/profile, and these scripts do not need a login environment.
  $command = 'export PATH=/run/current-system/sw/bin:/nix/var/nix/profiles/default/bin${PATH:+:$PATH}; echo ' + $encoded + ' | base64 -d | bash'
  wsl.exe -d $Distribution -u $User --exec /bin/bash --noprofile --norc -c $command | Out-Host
  return [int]$LASTEXITCODE
}

if (-not (Test-Admin)) {
  $gsudo = Get-Command gsudo -ErrorAction SilentlyContinue
  if ($gsudo) {
    if ([string]::IsNullOrWhiteSpace($PSCommandPath)) {
      Stop-Log
      Write-Host ""
      Write-Host "This was piped, so it cannot restart itself elevated."
      Write-Host "Save it and run the file instead:"
      Write-Host "  irm https://raw.githubusercontent.com/win0na/anix/main/scripts/bootstrap-windows.ps1 -OutFile `$env:TEMP\anix.ps1"
      Write-Host "  gsudo -- powershell.exe -NoProfile -ExecutionPolicy Bypass -File `$env:TEMP\anix.ps1"
      exit 1
    }
    Write-Host "==> not elevated; restarting under gsudo"
    $forward = @()
    foreach ($name in $PSBoundParameters.Keys) {
      $value = $PSBoundParameters[$name]
      if ($value -is [switch]) {
        if ($value.IsPresent) { $forward += "-$name" }
      } else {
        $forward += @("-$name", [string]$value)
      }
    }
    if ($Remote -and $forward -notcontains "-NoShutdown") { $forward += "-NoShutdown" }
    Stop-Log
    # No -n: gsudo must run in this console and wait, so the exit code is real.
    & gsudo -- powershell.exe -NoProfile -ExecutionPolicy Bypass -File $PSCommandPath @forward
    exit $LASTEXITCODE
  }

  Stop-Log
  Write-Host ""
  Write-Host "This needs Windows administrator rights, and SSH cannot show the UAC prompt."
  Write-Host ""
  Write-Host "Run it once at the machine in an elevated PowerShell:"
  Write-Host "  irm https://raw.githubusercontent.com/win0na/anix/main/scripts/bootstrap-windows.ps1 | iex"
  Write-Host ""
  Write-Host "Or cache one elevation, then run it from an SSH session:"
  Write-Host "  choco install gsudo -y"
  Write-Host "  gsudo cache on"
  exit 1
}

if ($PrepareOnly) {
  $NoFirstSwitch = $true
  $NoClone = $true
  $NoBootstrap = $true
}

if ([string]::IsNullOrWhiteSpace($RepoUrl)) { $RepoUrl = $env:ANIX_REPO_URL }
if ([string]::IsNullOrWhiteSpace($RepoUrl)) { $RepoUrl = "https://github.com/win0na/anix" }
$RepoQuoted = "'" + $RepoUrl.Replace("'", "'\''") + "'"

if ([string]::IsNullOrWhiteSpace($AnixUser)) {
  if ($Yes) {
    $AnixUser = ($env:USERNAME -replace '[^A-Za-z0-9._-]', '').ToLower()
    if ($AnixUser -match '^[0-9]') { $AnixUser = "u$AnixUser" }
  } else {
    $AnixUser = Ask "Linux username for anix" ""
  }
}
if ([string]::IsNullOrWhiteSpace($AnixUser)) { throw "AnixUser is empty" }
if ($AnixUser -notmatch '^[A-Za-z0-9._-]+$') { throw "AnixUser has invalid characters: $AnixUser" }
# config.rs also rejects a leading dash and the bare dot names as login names.
if ($AnixUser.StartsWith("-") -or $AnixUser -eq "." -or $AnixUser -eq "..") {
  throw "AnixUser is not a login name: $AnixUser"
}

if ([string]::IsNullOrWhiteSpace($MacUser)) {
  if ($Yes) {
    $MacUser = "amac"
  } else {
    $MacUser = Ask "macOS short name for amac (run whoami on the Mac)" ""
  }
}
if ([string]::IsNullOrWhiteSpace($MacUser)) { throw "MacUser is empty" }
if ($MacUser -notmatch '^[A-Za-z0-9._-]+$') { throw "MacUser has invalid characters: $MacUser" }

if ([string]::IsNullOrWhiteSpace($MacHost)) {
  if ($Yes) {
    $MacHost = "amac"
  } else {
    $MacHost = Ask "Mac Tailscale/MagicDNS name [amac]" "amac"
  }
}
if ($MacHost -notmatch '^[A-Za-z0-9._-]+$') { throw "MacHost has invalid characters: $MacHost" }

if ([string]::IsNullOrWhiteSpace($ProjectsDir)) {
  if ($Yes) {
    $ProjectsDir = "src"
  } else {
    $ProjectsDir = Ask "Project directory [src]" "src"
  }
}
# Match the flake: strip one trailing slash, then validate every segment.
if ($ProjectsDir.EndsWith("/") -and $ProjectsDir.Length -gt 1) {
  $ProjectsDir = $ProjectsDir.Substring(0, $ProjectsDir.Length - 1)
}
if ($ProjectsDir -notmatch '^[A-Za-z0-9._/-]+$' -or $ProjectsDir -eq "/" -or $ProjectsDir -eq ".") {
  throw "ProjectsDir is invalid: $ProjectsDir"
}
if ($ProjectsDir.Contains("//")) {
  throw "ProjectsDir must not contain empty segments: $ProjectsDir"
}
if ($Memory -notmatch '^\d+(MB|GB)$') {
  throw "Memory must look like 24GB or 4096MB: $Memory"
}
$projectSegments = $ProjectsDir.TrimStart("/") -split "/"
$protected = @("applications","desktop","documents","downloads","library","movies","music","pictures","public","system","users")
foreach ($segment in $projectSegments) {
  if ([string]::IsNullOrEmpty($segment)) { throw "ProjectsDir must not contain empty segments: $ProjectsDir" }
  if ($segment.StartsWith(".")) {
    throw "ProjectsDir must not contain a hidden segment: $ProjectsDir"
  }
  if ($protected -contains $segment.ToLower()) {
    throw "ProjectsDir must not use a protected directory name: $ProjectsDir"
  }
}
if ($ProjectsDir.StartsWith("/")) {
  $inHome = $ProjectsDir.StartsWith("/home/$AnixUser/")
  $inMnt = $ProjectsDir.StartsWith("/mnt/") -and
    $ProjectsDir -notmatch '^/mnt/[A-Za-z](/|$)' -and
    $ProjectsDir -notmatch '^/mnt/(wsl|wslg)(/|$)'
  if (-not ($inHome -or $inMnt)) {
    throw "ProjectsDir must be under /home/$AnixUser or /mnt/<name>: $ProjectsDir"
  }
}
if ($ProjectsDir -eq "/home/$AnixUser") {
  throw "ProjectsDir must not be the anix home: $ProjectsDir"
}

function Confirm([string]$Message) {
  if ($Yes) { return $true }
  if (-not $HasConsole) { throw "no console for '$Message'; rerun with -Yes" }
  $answer = Read-Host "$Message [Y/n]"
  if ([string]::IsNullOrWhiteSpace($answer)) { return $true }
  return $answer -match '^[Yy]'
}

$savedPreference = $ErrorActionPreference
$ErrorActionPreference = "Continue"
wsl --status *> $null
$wslReady = ($LASTEXITCODE -eq 0)
$ErrorActionPreference = $savedPreference
if (-not $wslReady) {
  if (-not (Confirm "WSL is not installed. Install it now? A reboot may be required.")) {
    throw "WSL is required."
  }
  wsl --install --no-distribution
  $installExit = $LASTEXITCODE
  if ($installExit -ne 0 -and $installExit -ne 3010) { throw "wsl --install failed with exit code $installExit" }
  Write-Host "WSL is installed."
  $ErrorActionPreference = "Continue"
  wsl --status *> $null
  $wslReady = ($LASTEXITCODE -eq 0)
  $ErrorActionPreference = $savedPreference
  if (-not $wslReady) {
    Write-Host "==> reboot Windows, then run this script again:"
    if ([string]::IsNullOrWhiteSpace($PSCommandPath)) {
      Write-Host "    irm https://raw.githubusercontent.com/win0na/anix/main/scripts/bootstrap-windows.ps1 | iex"
    } else {
      Write-Host "    powershell -ExecutionPolicy Bypass -File `"$PSCommandPath`""
    }
    Write-Host "    exit code 3010: a reboot is pending"
    Stop-Log
    exit 3010
  }
  Write-Host "No reboot needed; continuing."
}

if (-not $SkipWslUpdate) {
  if (Confirm "Update WSL now?") {
    wsl --update
    if ($LASTEXITCODE -ne 0) { throw "wsl --update failed" }
  }
}

$savedPreference = $ErrorActionPreference
$ErrorActionPreference = "Continue"
$wslVersion = (wsl --version 2>$null | Select-String -Pattern 'WSL version:\s*([0-9.]+)' | ForEach-Object { $_.Matches[0].Groups[1].Value })
$ErrorActionPreference = $savedPreference
if ($wslVersion) {
  $current = [version]$wslVersion
  if ($current -lt [version]"2.4.4") {
    throw "WSL $wslVersion is older than 2.4.4 and cannot import the image. Run: wsl --update. Then rerun this script."
  }
}

$processorCount = [Math]::Min(8, [Environment]::ProcessorCount)
$wslconfig = Join-Path $env:UserProfile ".wslconfig"
$content = @"
[wsl2]
memory=$Memory
processors=$processorCount
swap=8GB
networkingMode=$NetworkingMode
dnsTunneling=true
autoProxy=true
# NixOS-WSL does not load kernel modules itself, and the 6.6 WSL kernel builds
# nfsd and the nftables helpers as modules. Without these the NFS export and
# the nftables firewall fail on the first switch.
loadKernelModules=nfsd,nft_ct,nft_fib,nft_reject

[general]
instanceIdleTimeout=-1

[experimental]
autoMemoryReclaim=gradual
sparseVhd=true
"@

if (Test-Path $wslconfig) {
  $existing = Get-Content -Raw $wslconfig
  if ($existing.Trim() -ne $content.Trim()) {
    if (Confirm "$wslconfig differs. Back it up and replace it?") {
      $backup = "$wslconfig.before-anix.$(Get-Date -Format yyyyMMddHHmmss)"
      Copy-Item $wslconfig $backup -Force
      Set-Content -Path $wslconfig -Value $content -Encoding ASCII
    } else {
      Write-Warning "$wslconfig was left unchanged."
      Write-Warning "Add 'loadKernelModules=nfsd,nft_ct,nft_fib,nft_reject' under [wsl2], then run: wsl --shutdown"
    }
  }
} else {
  Set-Content -Path $wslconfig -Value $content -Encoding ASCII
}

if (-not $SkipFirewall) {
  if (Confirm "Open TCP 2049 for the WSL VM?") {
    $ruleName = "WSL-nfsd-2049"
    $existingRule = Get-NetFirewallHyperVRule -Name $ruleName -ErrorAction SilentlyContinue
    if (-not $existingRule) {
      New-NetFirewallHyperVRule `
        -Name $ruleName `
        -DisplayName "WSL nfsd TCP 2049" `
        -Direction Inbound `
        -Action Allow `
        -VMCreatorId "{40E0AC32-46A5-438A-A0B2-2B479E8F2E90}" `
        -Protocol TCP `
        -LocalPorts 2049 `
        -RemoteAddresses "100.64.0.0/10"
    }
  }

  $staleRule = Get-NetFirewallHyperVRule -Name "WSL-code-server-8080" -ErrorAction SilentlyContinue
  if ($staleRule) {
    Write-Host "==> removing the stale WSL-code-server-8080 rule"
    Remove-NetFirewallHyperVRule -Name "WSL-code-server-8080"
  }
}

$savedPreference = $ErrorActionPreference
$ErrorActionPreference = "Continue"
wsl --list --quiet 2>$null | Out-Null
$distros = @(wsl --list --quiet 2>$null) -replace "`0", ""
$ErrorActionPreference = $savedPreference
$distroExists = $distros -contains $Distro
$needsFirstSwitch = $false
if ($distroExists) {
  $savedPreference = $ErrorActionPreference
  $ErrorActionPreference = "Continue"
  # `wsl --exec id` would search a PATH without /run/current-system/sw/bin, so
  # a configured host looks userless and the first switch reruns as `nixos`.
  wsl -d $Distro -u root --exec /run/current-system/sw/bin/id $AnixUser *> $null
  $needsFirstSwitch = ($LASTEXITCODE -ne 0)
  $ErrorActionPreference = $savedPreference
  if ($NoFirstSwitch) {
    # migrate always passes -NoFirstSwitch; it runs the switch itself, and a
    # rerun must not be blocked by the half-installed state it left behind.
    Write-Host "==> first switch skipped (NoFirstSwitch)"
    $needsFirstSwitch = $false
  } elseif ($needsFirstSwitch) {
    if (-not $Yes) {
      if (-not (Confirm "$Distro exists without $AnixUser. The first switch will replace its configuration. Continue?")) {
        throw "Install cancelled."
      }
    } else {
      Write-Warning "$Distro exists without $AnixUser; running the first switch to create it."
    }
  } elseif (-not (Confirm "$Distro already exists. Skip the install and continue?")) {
    throw "Install cancelled."
  }
} else {
  if ($ImagePath) {
    $image = $ImagePath
  } else {
    $image = Join-Path $env:TEMP "nixos.wsl"
    $expected = $ImageSha256.ToLower()
    if (Test-Path $image) {
      $actual = (Get-FileHash $image -Algorithm SHA256).Hash.ToLower()
      if ($actual -ne $expected) {
        Remove-Item $image -Force
      }
    }
    if (-not (Test-Path $image)) {
      Write-Host "==> downloading $ImageUrl"
      Write-Host "    about 550 MB; this can take a few minutes"
      $part = "$image.part"
      if (Test-Path $part) { Remove-Item $part -Force }
      # curl shows progress and retries; Invoke-WebRequest is silent here, which
      # reads as a hang on a slow link.
      $curl = Join-Path $env:SystemRoot "System32\curl.exe"
      if (Test-Path $curl) {
        & $curl -fL --retry 3 --retry-delay 2 -o $part $ImageUrl
        if ($LASTEXITCODE -ne 0) {
          Remove-Item $part -Force -ErrorAction SilentlyContinue
          throw "the image download failed (curl exit $LASTEXITCODE); rerun this script"
        }
      } else {
        Invoke-WebRequest -Uri $ImageUrl -OutFile $part -UseBasicParsing
      }
      $actual = (Get-FileHash $part -Algorithm SHA256).Hash.ToLower()
      if ($actual -ne $expected) {
        Remove-Item $part -Force
        throw "image checksum mismatch: $actual"
      }
      Move-Item $part $image -Force
    }
  }
  if ([string]::IsNullOrWhiteSpace($image)) {
    throw "no image path; pass -ImagePath with a downloaded nixos.wsl"
  }
  if (-not (Test-Path -LiteralPath $image -PathType Leaf)) {
    throw "image not found: '$image'"
  }
  Write-Host "==> image: $image"
  $shutdownNote = ""
  if (-not $NoShutdown) { $shutdownNote = " This stops any running WSL distribution." }
  if (-not (Confirm "Install $Distro from this image?$shutdownNote")) {
    throw "Install cancelled."
  }
  if (-not $NoShutdown) { wsl --shutdown }
  $installArgs = @("--install", "--from-file", $image, "--name", $Distro, "--no-launch")
  if ($Location) { $installArgs += @("--location", $Location) }
  & wsl @installArgs
  if ($LASTEXITCODE -ne 0) { throw "wsl --install failed with exit code $LASTEXITCODE" }
  $needsFirstSwitch = $true
}
if ($NoFirstSwitch -and $needsFirstSwitch) {
  Write-Host "==> first switch skipped (NoFirstSwitch)"
  $needsFirstSwitch = $false
}


if ($needsFirstSwitch) {
  Write-Host "==> first switch in $Distro"
  Write-Host "    the first build downloads packages and can take 20 minutes or more"
  $firstSwitch = @'
set -euo pipefail
rm -rf /tmp/anix
export PATH=/nix/var/nix/profiles/default/bin:$PATH
nix --extra-experimental-features 'nix-command flakes' shell nixpkgs#git -c git clone __REPO__ /tmp/anix
mkdir -p /tmp/anix/local
printf 'anix = "%s"\namac = "%s"\nmacHost = "%s"\nprojectsDir = "%s"\n' '__ANIX__' '__MAC__' '__HOST__' '__DIR__' > /tmp/anix/local/anix.toml
sudo env "PATH=$PATH" NIX_CONFIG='experimental-features = nix-command flakes' nixos-rebuild boot --flake path:/tmp/anix#anix
'@
  $firstSwitch = $firstSwitch.Replace("__REPO__", $RepoQuoted).Replace("__ANIX__", $AnixUser).Replace("__MAC__", $MacUser).Replace("__HOST__", $MacHost).Replace("__DIR__", $ProjectsDir)
  $firstCode = Invoke-WslScript -Distribution $Distro -User "root" -Script $firstSwitch
  if ($firstCode -ne 0) { throw "the first NixOS switch failed; read the error above, then rerun this script." }
  wsl --terminate $Distro
  wsl -d $Distro -u $AnixUser --exec true
  if ($LASTEXITCODE -ne 0) { throw "the new distribution did not start as $AnixUser; rerun this script." }
} elseif (-not $NoFirstSwitch) {
  Write-Host "==> $Distro is already configured; skipping the first switch"
}

if (-not $NoClone) {
  Write-Host "==> clone the repository for $AnixUser"
  $clone = "set -euo pipefail; mkdir -p ~/.config; if [ ! -d ~/.config/anix/.git ]; then git clone $RepoQuoted ~/.config/anix; fi"
  $code = Invoke-WslScript -Distribution $Distro -User $AnixUser -Script $clone
  if ($code -ne 0) { throw "git clone failed for $RepoUrl; check the URL and your access, then rerun this script." }
}

# The fresh path has no authorized_keys transfer. Authorize the Windows user's
# public keys so the advertised SSH attach works, and when there are none,
# generate a client key and hand it over once.
$sshDir = Join-Path $env:USERPROFILE ".ssh"
$pubKeys = @(Get-ChildItem "$sshDir\*.pub" -ErrorAction SilentlyContinue)
$generated = $false
$clientKey = ""
if ($pubKeys.Count -eq 0) {
    Write-Host "==> no Windows SSH key; generating one for anix"
    New-Item -ItemType Directory -Force -Path $sshDir | Out-Null
    $clientKey = Join-Path $sshDir "anix_client"
    $sshKeygen = Join-Path $env:SystemRoot "System32\OpenSSH\ssh-keygen.exe"
    if (-not (Test-Path $sshKeygen)) { $sshKeygen = "ssh-keygen.exe" }
    # A private key whose .pub sibling is missing is still usable: derive the
    # public half. NUL on stdin keeps a passphrase-protected key from blocking
    # the script; such a key is moved aside, never deleted.
    $derived = $false
    if (Test-Path $clientKey) {
      $derive = Start-Process -FilePath $sshKeygen -Wait -NoNewWindow -PassThru -ArgumentList @(
        '-y', '-f', "`"$clientKey`""
      ) -RedirectStandardInput "NUL" -RedirectStandardOutput "$clientKey.pub"
      $derived = ($derive.ExitCode -eq 0 -and (Test-Path "$clientKey.pub"))
      if (-not $derived) {
        Remove-Item "$clientKey.pub" -Force -ErrorAction SilentlyContinue
        Move-Item $clientKey "$clientKey.before-anix-$(Get-Date -Format yyyyMMddHHmmss)" -Force
      }
    }
    if (-not $derived) {
      # ArgumentList is joined without PowerShell escaping, so the CRT sees -N ""
      # in both Windows PowerShell and pwsh. Quoting the paths keeps a profile
      # with a space in it intact.
      $keygen = Start-Process -FilePath $sshKeygen -Wait -NoNewWindow -PassThru -ArgumentList @(
        '-q', '-t', 'ed25519', '-N', '""', '-C', "`"anix@$env:COMPUTERNAME`"", '-f', "`"$clientKey`""
      )
      if ($keygen.ExitCode -ne 0) { throw "could not generate $clientKey" }
    }
    $pubKeys = @(Get-Item "$clientKey.pub")
    $generated = $true
  }
  $keys = ($pubKeys | ForEach-Object { (Get-Content -Raw $_.FullName).Trim() }) -join "`n"
  $blob = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($keys + "`n"))
  $authorize = @"
set -euo pipefail
mkdir -p ~/.ssh
chmod 700 ~/.ssh
touch ~/.ssh/authorized_keys
chmod 600 ~/.ssh/authorized_keys
printf '%s' '$blob' | base64 -d | while IFS= read -r key; do
  [ -n "`$key" ] || continue
  grep -qxF -- "`$key" ~/.ssh/authorized_keys && continue
  if [ -s ~/.ssh/authorized_keys ] && [ -n "`$(tail -c 1 ~/.ssh/authorized_keys)" ]; then
    echo >> ~/.ssh/authorized_keys
  fi
  printf '%s\n' "`$key" >> ~/.ssh/authorized_keys
done
"@
  $code = Invoke-WslScript -Distribution $Distro -User $AnixUser -Script $authorize
  if ($code -ne 0) { Write-Warning "could not add the Windows SSH keys to authorized_keys" }

  # tssh (trzsz-ssh) is the preferred interactive client; ssh stays for
  # scripts, builds, and anix mac. winget is optional, so never fail bootstrap.
  # An installed package with no upgrade makes winget install exit nonzero, so
  # ask winget what is installed instead of treating that as a failure.
  if (Get-Command winget.exe -ErrorAction SilentlyContinue) {
    Write-Host "==> tssh"
    winget list --id trzsz.tssh --exact --accept-source-agreements | Out-Host
    if ($LASTEXITCODE -eq 0) {
      Write-Host "    already installed"
    } else {
      winget install --id trzsz.tssh --exact --silent --accept-package-agreements --accept-source-agreements | Out-Host
      if ($LASTEXITCODE -ne 0) { Write-Warning "could not install tssh; run: winget install trzsz.tssh" }
    }
  } else {
    Write-Host "==> winget not found; install tssh from https://github.com/trzsz/trzsz-ssh/releases"
  }

  if ($generated) {
    if (-not $HasConsole -or $Remote) {
      Write-Host "==> client key: $clientKey"
      Write-Host "    read it at the machine; it is not printed over SSH"
    } elseif (Suspend-Log) {
      Write-Host ""
      Write-Host "No SSH key was found on Windows. Save this one on your client as"
      Write-Host "~/.ssh/anix_client and set its mode to 600:"
      Write-Host ""
      Get-Content -Raw $clientKey | Write-Host
      Write-Host "Attach locally with: wsl -d $Distro -u $AnixUser"
      Write-Host "From Rootshell/tssh: host anix, user $AnixUser, port 4597"
      Write-Host "  or: ssh -p 4597 -i ~/.ssh/anix_client $AnixUser@anix"
      Write-Host ""
      Resume-Log
    } else {
      Write-Host "==> could not pause the transcript; read the key from $clientKey"
    }
  }

if (-not $NoTask) {
  $taskName = "anix-wsl"
  $action = New-ScheduledTaskAction -Execute "wsl.exe" -Argument "-d $Distro -u $AnixUser --exec /run/current-system/sw/bin/sleep infinity"
  $trigger = New-ScheduledTaskTrigger -AtLogOn
  # gsudo and WSL interop can start this process without USERDOMAIN, so
  # "$env:USERDOMAIN\$env:USERNAME" becomes "\winni" and the task principal
  # fails with "No mapping between account names and security IDs". The SID
  # from the current token always resolves.
  $currentUser = [Security.Principal.WindowsIdentity]::GetCurrent()
  $principal = New-ScheduledTaskPrincipal -UserId $currentUser.User.Value -LogonType Interactive
  $settings = New-ScheduledTaskSettingsSet -ExecutionTimeLimit ([TimeSpan]::Zero) -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
  $registered = $false
  try {
    Register-ScheduledTask -TaskName $taskName -Action $action -Trigger $trigger -Principal $principal -Settings $settings -Force | Out-Null
    $registered = $true
  } catch {
    Write-Warning "could not register ${taskName}: $($_.Exception.Message)"
    Write-Warning "NFS will still work now, but the distro may not start at logon"
  }
  if ($registered) {
    try { Start-ScheduledTask -TaskName $taskName } catch {
      Write-Host "==> could not start $taskName; start it from Task Scheduler if NFS must come up now"
    }
  }
}

$installFlags = ""
if ($NoMac) { $installFlags = " --no-mac" }

if (-not $NoBootstrap -and -not $NoClone) {
  if (-not $NoMac) {
    $tailscale = Get-Service -Name "Tailscale" -ErrorAction SilentlyContinue
    if (-not $tailscale -or $tailscale.Status -ne "Running") {
      throw "Tailscale is not running on Windows. Sign in to Tailscale, confirm the anix node is up, then rerun this script."
    }
  }

  # The CLI reads local/anix.toml; it has no user flags.
  $configScript = @"
set -euo pipefail
mkdir -p ~/.config/anix/local
cat > ~/.config/anix/local/anix.toml <<'ANIXCONFIG'
anix = "$AnixUser"
amac = "$MacUser"
macHost = "$MacHost"
projectsDir = "$ProjectsDir"
ANIXCONFIG
"@
  $code = Invoke-WslScript -Distribution $Distro -User $AnixUser -Script $configScript
  if ($code -ne 0) { throw "could not write local/anix.toml" }

  $installCommand = $installFlags
  if ($Yes) {
    Write-Host "==> running scripts/install"
    $code = Invoke-WslScript -Distribution $Distro -User $AnixUser -Script "cd ~/.config/anix && exec ./scripts/install --yes$installFlags"
    if ($code -ne 0) { throw "scripts/install failed; rerun: wsl -d $Distro -u $AnixUser --exec bash -c 'cd ~/.config/anix && ./scripts/install --yes$installFlags'" }
  } else {
    $tmuxScript = @'
set -euo pipefail
cd "$HOME/.config/anix"
if tmux has-session -t anix-install 2>/dev/null; then
  echo "anix-install already exists; attach with: tmux attach -t anix-install"
  exit 0
fi
tmux new-session -d -s anix-install -c "$HOME/.config/anix" './scripts/install __ARGS__; rc=$?; echo; echo "install exited $rc"; exec bash -l'
'@
    $tmuxScript = $tmuxScript.Replace("__ARGS__", $installCommand)
    Write-Host "==> starting scripts/install in tmux"
    $code = Invoke-WslScript -Distribution $Distro -User $AnixUser -Script $tmuxScript
    if ($code -ne 0) {
      throw "could not start the tmux session; rerun: wsl -d $Distro -u $AnixUser --exec bash -lc 'cd ~/.config/anix && ./scripts/install $installCommand'"
    }
    Write-Host ""
    if ($HasConsole) {
      Write-Host "==> attaching to the install; Ctrl-b d detaches"
      # --exec skips the shell, so tmux needs its absolute Nix profile path.
      wsl -d $Distro -u $AnixUser --exec /run/current-system/sw/bin/tmux attach -t anix-install
      if ($LASTEXITCODE -ne 0) {
        Write-Host "Attach from this shell with:"
        Write-Host "  wsl -d $Distro -u $AnixUser --exec /run/current-system/sw/bin/tmux attach -t anix-install"
      }
    } else {
      Write-Host "anix is ready. Attach locally:"
      Write-Host "  wsl -d $Distro -u $AnixUser --exec /run/current-system/sw/bin/tmux attach -t anix-install"
      Write-Host ""
      Write-Host "From Rootshell/tssh: host anix, user $AnixUser, port 4597"
      Write-Host "  or: ssh -p 4597 $AnixUser@anix"
      Write-Host "  tmux attach -t anix-install"
    }
  }
  Write-Host ""
  Write-Host "Done. anix is running in $Distro."
} elseif ($NoBootstrap) {
  Write-Host ""
  if ($PrepareOnly) {
    Write-Host "Windows is prepared. $Distro is imported and TCP 2049 is open."
    Write-Host "Run the anix installer from Ubuntu; it will skip this helper."
  } else {
    $nextArgs = ""
    if (-not $NoMac) { $nextArgs = " Then run 'anix mac' inside anix to prepare the Mac." }
    Write-Host "Windows is ready. The distribution and checkout are in place."
    Write-Host "Next: wsl -d $Distro -u $AnixUser --exec bash -lc 'cd ~/.config/anix && ./scripts/install$installFlags'$nextArgs"
  }
} else {
  Write-Host ""
  Write-Host "Windows is ready; the caller continues the bootstrap."
}

Stop-Log
Write-Host "Log: $logPath"
