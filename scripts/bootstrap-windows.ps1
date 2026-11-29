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

.PARAMETER Yes
Accept the prompts.

.PARAMETER ImageUrl
NixOS-WSL image URL. Default the 2605.7.2 nixos.wsl asset.

.PARAMETER ImageSha256
Expected SHA-256 of the image. Default the published 2605.7.2 digest.

.PARAMETER RepoUrl
Git URL of the anix fork to clone. Default $env:ANIX_REPO_URL, then
https://github.com/win0na/anix.git.

.PARAMETER MacUser
macOS account short name for amac. Passed to scripts/install.

.PARAMETER MacHost
Mac Tailscale/MagicDNS name for amac. Default amac. Passed to scripts/install
for the Mac phase.

.PARAMETER ProjectsDir
Project root. A relative name stays under the anix home; an absolute path is
used as-is. Passed to scripts/install, which writes users.nix.

.PARAMETER NoBootstrap
Stop after the clone. Do not run scripts/install inside the new distribution.

.PARAMETER PrepareOnly
Install and configure WSL only. Implies NoFirstSwitch, NoClone, and NoBootstrap.
Writes a readiness marker so scripts/provision skips this helper on the next run.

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
function Pause-OnFailure {
  if (-not $Yes -and $Host.Name -eq "ConsoleHost") { Read-Host "Press Enter to close" }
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
  wsl.exe -d $Distribution -u $User --exec bash -lc "echo $encoded | base64 -d | bash" | Out-Host
  return [int]$LASTEXITCODE
}

if (-not (Test-Admin)) {
  throw "Run this script from an elevated PowerShell (Run as administrator)."
}

if ($PrepareOnly) {
  $NoFirstSwitch = $true
  $NoClone = $true
  $NoBootstrap = $true
}

# scripts/provision reads this marker to skip the elevated helper. The helper
# writes it once Windows is ready, even if the first switch or the install
# fails later.
function Write-ReadyMarker {
  if (-not $SkipFirewall -and
    -not (Get-NetFirewallHyperVRule -Name "WSL-nfsd-2049" -ErrorAction SilentlyContinue)) {
    Write-Warning "the nfsd firewall rule is missing; not writing the readiness marker"
    return
  }
  $dir = Join-Path $env:LOCALAPPDATA "anix"
  $path = Join-Path $dir "windows-ready.json"
  try {
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
    [ordered]@{
      distro = $Distro
      image = $ImageUrl
      sha256 = $ImageSha256
      networkingMode = $NetworkingMode
      preparedAt = (Get-Date).ToString("o")
    } | ConvertTo-Json | Set-Content -Path $path -Encoding UTF8
    Write-Host "==> wrote $path"
  } catch {
    Write-Warning "could not write $path; the Ubuntu installer will run the Windows helper again"
  }
}

if ([string]::IsNullOrWhiteSpace($RepoUrl)) { $RepoUrl = $env:ANIX_REPO_URL }
if ([string]::IsNullOrWhiteSpace($RepoUrl) -and -not $PrepareOnly) {
  if (-not $Yes) {
    while ([string]::IsNullOrWhiteSpace($RepoUrl)) {
      $RepoUrl = Read-Host "Fork URL (create one at https://github.com/win0na/anix/fork)"
    }
  }
}
$RepoQuoted = "'" + $RepoUrl.Replace("'", "'\''") + "'"
if ($Yes -and [string]::IsNullOrWhiteSpace($RepoUrl) -and -not ($NoClone -and $NoFirstSwitch)) {
  throw "RepoUrl is required with -Yes; create a fork first."
}

if ([string]::IsNullOrWhiteSpace($AnixUser)) {
  if ($Yes) {
    $AnixUser = ($env:USERNAME -replace '[^A-Za-z0-9._-]', '').ToLower()
    if ($AnixUser -match '^[0-9]') { $AnixUser = "u$AnixUser" }
  } else {
    $AnixUser = Read-Host "Linux username for anix"
  }
}
if ([string]::IsNullOrWhiteSpace($AnixUser)) { throw "AnixUser is empty" }
if ($AnixUser -notmatch '^[A-Za-z0-9._-]+$') { throw "AnixUser has invalid characters: $AnixUser" }

if ([string]::IsNullOrWhiteSpace($MacUser)) {
  if ($Yes) {
    $MacUser = "amac"
  } else {
    $MacUser = Read-Host "macOS short name for amac (run whoami on the Mac)"
  }
}
if ([string]::IsNullOrWhiteSpace($MacUser)) { throw "MacUser is empty" }
if ($MacUser -notmatch '^[A-Za-z0-9._-]+$') { throw "MacUser has invalid characters: $MacUser" }

if ([string]::IsNullOrWhiteSpace($MacHost)) {
  if ($Yes) {
    $MacHost = "amac"
  } else {
    $MacHost = Read-Host "Mac Tailscale/MagicDNS name [amac]"
    if ([string]::IsNullOrWhiteSpace($MacHost)) { $MacHost = "amac" }
  }
}
if ($MacHost -notmatch '^[A-Za-z0-9._-]+$') { throw "MacHost has invalid characters: $MacHost" }

if ([string]::IsNullOrWhiteSpace($ProjectsDir)) {
  if ($Yes) {
    $ProjectsDir = "src"
  } else {
    $ProjectsDir = Read-Host "Project directory [src]"
    if ([string]::IsNullOrWhiteSpace($ProjectsDir)) { $ProjectsDir = "src" }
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
    Write-Host "    powershell -ExecutionPolicy Bypass -File `"$PSCommandPath`""
    Stop-Log
    exit 0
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
  wsl -d $Distro -u root --exec id $AnixUser *> $null
  $needsFirstSwitch = ($LASTEXITCODE -ne 0)
  $ErrorActionPreference = $savedPreference
  if ($NoFirstSwitch) {
    # provision always passes -NoFirstSwitch; it runs the switch itself, and a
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
    if (-not (Test-Path $image)) { throw "image not found: $image" }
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
      $part = "$image.part"
      Invoke-WebRequest -Uri $ImageUrl -OutFile $part -UseBasicParsing
      $actual = (Get-FileHash $part -Algorithm SHA256).Hash.ToLower()
      if ($actual -ne $expected) {
        Remove-Item $part -Force
        throw "image checksum mismatch: $actual"
      }
      Move-Item $part $image -Force
    }
  }
  $shutdownNote = ""
  if (-not $NoShutdown) { $shutdownNote = " This stops any running WSL distribution." }
  if (-not (Confirm "Install $Distro from $image?$shutdownNote")) {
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

Write-ReadyMarker

if ($needsFirstSwitch) {
  Write-Host "==> first switch in $Distro"
  $firstSwitch = @'
set -euo pipefail
rm -rf /tmp/anix
export PATH=/nix/var/nix/profiles/default/bin:$PATH
nix --extra-experimental-features 'nix-command flakes' shell nixpkgs#git -c git clone __REPO__ /tmp/anix
rm -f /tmp/anix/secrets/secrets.yaml
printf '{\n  anix = "%s";\n  amac = "%s";\n  projectsDir = "%s";\n}\n' '__ANIX__' '__MAC__' '__DIR__' > /tmp/anix/users.nix
sudo env "PATH=$PATH" NIX_CONFIG='experimental-features = nix-command flakes' nixos-rebuild boot --flake /tmp/anix#anix
'@
  $firstSwitch = $firstSwitch.Replace("__REPO__", $RepoQuoted).Replace("__ANIX__", $AnixUser).Replace("__MAC__", $MacUser).Replace("__DIR__", $ProjectsDir)
  $firstCode = Invoke-WslScript -Distribution $Distro -User "nixos" -Script $firstSwitch
  if ($firstCode -ne 0) { throw "the first NixOS switch failed; read the error above, then rerun this script." }
  wsl --terminate $Distro
  wsl -d $Distro -u $AnixUser --exec true
  if ($LASTEXITCODE -ne 0) { throw "the new distribution did not start as $AnixUser; rerun this script." }
} elseif (-not $NoFirstSwitch) {
  Write-Host "==> $Distro is already configured; skipping the first switch"
}

if (-not $NoClone) {
  Write-Host "==> clone the repository for $AnixUser"
  wsl -d $Distro -u $AnixUser --exec bash -lc "set -euo pipefail; mkdir -p ~/.config; if [ ! -d ~/.config/anix/.git ]; then git clone $RepoQuoted ~/.config/anix; fi"
  if ($LASTEXITCODE -ne 0) { throw "git clone failed for $RepoUrl; check the URL and your access, then rerun this script." }

  # The fresh-Windows path has no authorized_keys transfer. Add the Windows
  # user's public keys so the advertised SSH attach works.
  $pubKeys = @(Get-ChildItem "$env:USERPROFILE\.ssh\*.pub" -ErrorAction SilentlyContinue)
  if ($pubKeys.Count -gt 0) {
    $keys = ($pubKeys | ForEach-Object { (Get-Content -Raw $_.FullName).Trim() }) -join "`n"
    $blob = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($keys + "`n"))
    $authorize = @"
set -euo pipefail
mkdir -p ~/.ssh
chmod 700 ~/.ssh
touch ~/.ssh/authorized_keys
chmod 600 ~/.ssh/authorized_keys
printf '%s' '$blob' | base64 -d >> ~/.ssh/authorized_keys
"@
    $code = Invoke-WslScript -Distribution $Distro -User $AnixUser -Script $authorize
    if ($code -ne 0) { Write-Warning "could not add the Windows SSH keys to authorized_keys" }
  } else {
    Write-Warning "No Windows SSH keys found; use the local tmux attach command, or add a key to anix."
  }
}

if (-not $NoTask) {
  $taskName = "anix-wsl"
  $action = New-ScheduledTaskAction -Execute "wsl.exe" -Argument "-d $Distro -u $AnixUser --exec /run/current-system/sw/bin/sleep infinity"
  $trigger = New-ScheduledTaskTrigger -AtLogOn
  $principal = New-ScheduledTaskPrincipal -UserId "$env:USERDOMAIN\$env:USERNAME" -LogonType Interactive
  $settings = New-ScheduledTaskSettingsSet -ExecutionTimeLimit ([TimeSpan]::Zero) -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
  Register-ScheduledTask -TaskName $taskName -Action $action -Trigger $trigger -Principal $principal -Settings $settings -Force | Out-Null
  try { Start-ScheduledTask -TaskName $taskName } catch {
    Write-Host "==> could not start $taskName; start it from Task Scheduler if NFS must come up now"
  }
}

if (-not $NoBootstrap -and -not $NoClone) {
  if (-not $NoMac) {
    $tailscale = Get-Service -Name "Tailscale" -ErrorAction SilentlyContinue
    if (-not $tailscale -or $tailscale.Status -ne "Running") {
      throw "Tailscale is not running on Windows. Sign in to Tailscale, confirm the anix node is up, then rerun this script."
    }
  }

  $installCommand = "--anix-user $AnixUser --mac-user $MacUser --mac-host $MacHost --projects-dir $ProjectsDir"
  if (-not $NoMac) { $installCommand += " --mac" }

  if ($Yes) {
    Write-Host "==> running scripts/install"
    wsl -d $Distro -u $AnixUser --exec bash -lc "cd ~/.config/anix && exec ./scripts/install $installCommand --yes"
    if ($LASTEXITCODE -ne 0) { throw "scripts/install failed; rerun: wsl -d $Distro -u $AnixUser --exec bash -lc 'cd ~/.config/anix && ./scripts/install $installCommand'" }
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
    Write-Host "anix is ready. From any SSH client:"
    Write-Host "  ssh $AnixUser@anix"
    Write-Host "  tmux attach -t anix-install"
    Write-Host ""
    Write-Host "Or locally:"
    Write-Host "  wsl -d $Distro -u $AnixUser tmux attach -t anix-install"
  }
  Write-Host ""
  Write-Host "Done. anix is running in $Distro."
} elseif ($NoBootstrap) {
  Write-Host ""
  if ($PrepareOnly) {
    Write-Host "Windows is prepared. $Distro is imported and TCP 2049 is open."
    Write-Host "Run the anix installer from Ubuntu; it will skip this helper."
  } else {
    $nextArgs = "--anix-user $AnixUser --mac-user $MacUser --mac-host $MacHost --projects-dir $ProjectsDir"
    if (-not $NoMac) { $nextArgs += " --mac" }
    Write-Host "Windows is ready. The distribution and checkout are in place."
    Write-Host "Next: wsl -d $Distro -u $AnixUser --exec bash -lc 'cd ~/.config/anix && ./scripts/install $nextArgs'"
  }
} else {
  Write-Host ""
  Write-Host "Windows is ready; the caller continues the bootstrap."
}

Stop-Log
Write-Host "Log: $logPath"
