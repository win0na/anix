#Requires -Version 5.1
# Windows side of the anix install; the CLI stages this to %LOCALAPPDATA%\anix and drives one -Action (elevated via gsudo).
param(
  [ValidateSet('Install', 'Import', 'Firewall', 'KeepAlive', 'Tssh', 'Interop', 'Tailscale')]
  [string]$Action = 'Install',
  [switch]$Yes,
  [switch]$Migrate,
  [switch]$NoMac,
  [switch]$NoTailscale,
  # Key path for the Tailscale action or the WSL install. The action reads it
  # and stages a %TEMP% copy; Invoke-Install converts it with wslpath, or maps
  # a drive to /mnt/<letter> on NixOS-WSL, which has no wslpath. The key itself
  # is never argv.
  [string]$AuthKeyFile = '',
  [string]$Distro = 'NixOS',
  [string]$Destination = "$env:LOCALAPPDATA\anix\$Distro",
  [string]$ImageUrl = 'https://github.com/nix-community/NixOS-WSL/releases/download/2605.7.2/nixos.wsl',
  [string]$ImageSha256 = 'e7180ad555fdcb8e1e057e2ef056de467603a5e502ff8531053738371be3f6b9',
  [string]$User = $env:USERNAME,
  [string]$Flake = $env:ANIX_FLAKE,
  [string]$SelfUrl = 'https://raw.githubusercontent.com/win0na/anix/main/install.ps1',
  # Set by Invoke-Elevated: the Windows account that asked for elevation.
  [string]$ExpectedSid = '',
  # Set by Invoke-Elevated: SHA256 of the staged script. The elevated process
  # runs a file the caller can write, so refuse a copy swapped in between.
  # Empty skips the check for a direct or test invocation.
  [string]$StagedSha256 = ''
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
# -SelfUrl still wins. A github flake pins with ?rev=/?ref= or a path segment;
# split the query first so it never lands in the owner/repo regex. Only a ref
# raw.githubusercontent.com can serve is resolvable: a pull request ref is not,
# and path:/https: flakes leave $SelfUrl on main.
$defaultSelf = 'https://raw.githubusercontent.com/win0na/anix/main/install.ps1'
$selfGiven = $SelfUrl -ne $defaultSelf
$pinnedOk = $false
if (-not $selfGiven) {
  $flakePath = $Flake
  $pin = ''
  $queryAt = $Flake.IndexOf('?')
  if ($queryAt -ge 0) {
    $flakePath = $Flake.Substring(0, $queryAt)
    $found = [regex]::Match($Flake.Substring($queryAt + 1), '(?:^|&)(?:rev|ref)=([^&]+)')
    if ($found.Success) { $pin = [Uri]::UnescapeDataString($found.Groups[1].Value) }
  }
  $pinned = [regex]::Match($flakePath, '^github:([^/]+)/([^/]+)(?:/(.+))?$')
  if ($pinned.Success) {
    $pathRef = if ($pinned.Groups[3].Success) { $pinned.Groups[3].Value.Trim('/') } else { '' }
    if ($pathRef -notmatch '^pull/\d+/(?:head|merge)$') {
      # The CLI lets ?rev=/?ref= win over a path ref, so
      # github:owner/repo/main?rev=<sha> installs <sha>; the raw URL must serve
      # the same commit, not main.
      $ref = if ($pin) { $pin } elseif ($pathRef) { $pathRef } else { 'main' }
      $SelfUrl = "https://raw.githubusercontent.com/$($pinned.Groups[1].Value)/$($pinned.Groups[2].Value)/$ref/install.ps1"
      $pinnedOk = $true
    }
  }
}
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$env:WSL_UTF8 = '1'
function Say([string]$Message) { Write-Host "==> $Message" }
function Fail([string]$Message) { Write-Host "error: $Message" -ForegroundColor Red; exit 1 }
if ($NoTailscale -and $Action -eq 'Tailscale') {
  Fail '-NoTailscale cannot be combined with -Action Tailscale'
}
# A service or constrained token can report a null User. Without a SID the
# temp-key ACL would be malformed, so stop with a clear message instead.
function Get-CurrentUserSid {
  $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
  if (-not $identity.User) {
    # Throw rather than Fail/exit: New-RestrictedKeyFile must run its cleanup
    # when this happens, and `exit` inside its try would skip the catch.
    throw 'could not determine the current Windows user SID; run from an interactive PowerShell'
  }
  $identity.User.Value
}
function Remove-KeyFile([string]$Path) {
  if (-not $Path) { return }
  # The restricted DACL grants Delete and Read but not WriteAttributes, which
  # Remove-Item -Force needs, so delete through the API first.
  try { [IO.File]::Delete($Path) } catch { }
  if (Test-Path -LiteralPath $Path) {
    Remove-Item -LiteralPath $Path -Force -ErrorAction SilentlyContinue
  }
  if (Test-Path -LiteralPath $Path) {
    Write-Warning "could not remove the temporary Tailscale key file $Path; delete it by hand"
  }
}
# Create a key file, restrict it before any bytes are written through the open
# handle, then fill it. FileShare.ReadWrite lets icacls open the empty file;
# the open handle keeps write access after the DACL is reduced. The owner gets
# read and delete, so cleanup does not depend on the parent directory ACL.
function New-RestrictedKeyFile([byte[]]$Bytes) {
  $path = Join-Path $env:TEMP ('anix-tailscale-' + [guid]::NewGuid().ToString('N') + '.key')
  $stream = [IO.File]::Open(
    $path,
    [IO.FileMode]::CreateNew,
    [IO.FileAccess]::Write,
    [IO.FileShare]::ReadWrite)
  try {
    $sid = Get-CurrentUserSid
    & icacls.exe $path /inheritance:r /grant:r "*$($sid):(R,D)" /grant:r '*S-1-5-18:(R)' | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'could not restrict the temporary Tailscale key ACL' }
    $stream.Write($Bytes, 0, $Bytes.Length)
    $stream.Flush()
  } catch {
    $stream.Close()
    Remove-KeyFile $path
    throw
  }
  $stream.Close()
  $path
}
# Accept the same key-file shapes as the Linux reader: UTF-8 with or without a
# BOM, UTF-16LE/BE with a BOM, and BOM-less UTF-16. Return normalized UTF-8 so
# `tailscale up --auth-key=file:` never sees a UTF-16 BOM.
function Read-TailscaleKeyBytes([string]$Path) {
  $bytes = [IO.File]::ReadAllBytes($Path)
  if ($bytes.Length -ge 3 -and $bytes[0] -eq 0xEF -and $bytes[1] -eq 0xBB -and $bytes[2] -eq 0xBF) {
    $text = [Text.Encoding]::UTF8.GetString($bytes, 3, $bytes.Length - 3)
  } elseif ($bytes.Length -ge 2 -and $bytes[0] -eq 0xFF -and $bytes[1] -eq 0xFE) {
    $text = [Text.Encoding]::Unicode.GetString($bytes, 2, $bytes.Length - 2)
  } elseif ($bytes.Length -ge 2 -and $bytes[0] -eq 0xFE -and $bytes[1] -eq 0xFF) {
    $text = [Text.Encoding]::BigEndianUnicode.GetString($bytes, 2, $bytes.Length - 2)
  } else {
    $zeroes = 0
    for ($i = 0; $i -lt $bytes.Length; $i++) { if ($bytes[$i] -eq 0) { $zeroes++ } }
    $utf16 = ($bytes.Length % 2 -eq 0) -and ($zeroes -gt [Math]::Max(1, [int]($bytes.Length / 4)))
    if ($utf16) {
      # A leading NUL means big-endian; 't\0s\0' means little-endian.
      $text = if ($bytes.Length -ge 2 -and $bytes[0] -eq 0) {
        [Text.Encoding]::BigEndianUnicode.GetString($bytes)
      } else {
        [Text.Encoding]::Unicode.GetString($bytes)
      }
    } else {
      $text = [Text.Encoding]::UTF8.GetString($bytes)
    }
  }
  [Text.Encoding]::UTF8.GetBytes(($text.Trim() + "`n"))
}
# `irm install.ps1 | iex` has no script path, so elevation would re-download
# $SelfUrl. That URL was rewritten only for a github ref; for path:, https:, or
# a pull request ref it is still main, so an elevated run would execute main's
# scripts against a different flake. Make the user save the file instead. A
# caller that passes -SelfUrl names the revision itself and is left alone.
if (-not $selfGiven -and -not $pinnedOk -and [string]::IsNullOrWhiteSpace($PSCommandPath)) {
  Fail "this one-liner cannot pin install.ps1 to $Flake. Save and run the file instead:
  iwr $defaultSelf -OutFile install.ps1
  & .\install.ps1 -Action $Action"
}
# UAC can run the elevated copy as another administrator. Stop before touching
# that account's profile, keys, or distro.
if ($ExpectedSid -and (Get-CurrentUserSid) -ne $ExpectedSid) {
  Fail 'elevation changed the Windows account; sign in as an administrator of the same account'
}
if ($StagedSha256) {
  $actualSha = ''
  if ($PSCommandPath -and (Test-Path -LiteralPath $PSCommandPath -PathType Leaf)) {
    $actualSha = (Get-FileHash -LiteralPath $PSCommandPath -Algorithm SHA256).Hash
  }
  if (-not $actualSha -or $actualSha -ne $StagedSha256) {
    Fail 'the elevated install.ps1 differs from the staged copy; rerun the install'
  }
}
# Check these against the param defaults when either changes. A custom image
# with the default hash would otherwise download 1.5 GB and report a mismatch.
$defaultImageUrl = 'https://github.com/nix-community/NixOS-WSL/releases/download/2605.7.2/nixos.wsl'
$defaultImageSha256 = 'e7180ad555fdcb8e1e057e2ef056de467603a5e502ff8531053738371be3f6b9'
if ($ImageUrl -ne $defaultImageUrl -and
  ((-not $ImageSha256) -or ($ImageSha256 -eq $defaultImageSha256))) {
  Fail 'custom -ImageUrl needs its own -ImageSha256'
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
# Single-quote a value for bash. A Windows name such as O'Brien, or a path with
# a quote, must reach the inner command unchanged.
function BashQuote([string]$Value) { "'" + ($Value -replace "'", "'\''") + "'" }
# root's `wsl --exec` PATH has no id; probe the absolute paths each platform uses.
# A login that resolves to uid 0 is never usable: the inner install refuses root.
function Test-LinuxLogin([string]$Distro, [string]$Name) {
  if (-not $Name) { return $false }
  foreach ($id in @('/run/current-system/sw/bin/id', '/usr/bin/id')) {
    $saved = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
    $uid = (& wsl.exe -d $Distro -u $Name -- $id -u $Name 2>$null | Out-String).Trim()
    $ok = ($LASTEXITCODE -eq 0)
    $ErrorActionPreference = $saved
    if ($ok) { return (($uid -match '^\d+$') -and ([int64]$uid -ne 0)) }
  }
  $false
}
# The login a bare `wsl -d <distro>` starts, which is what `--exec` uses.
function Get-DefaultLogin([string]$Distro) {
  $saved = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
  $name = (& wsl.exe -d $Distro -- /usr/bin/whoami 2>$null | Out-String).Trim()
  if ($LASTEXITCODE -ne 0 -or -not $name) {
    $name = (& wsl.exe -d $Distro -- whoami 2>$null | Out-String).Trim()
  }
  $ok = ($LASTEXITCODE -eq 0)
  $ErrorActionPreference = $saved
  if ($ok) { $name } else { '' }
}
# The registered distro's BasePath; HKCU Lxss is where WSL records it.
function Get-DistroPath([string]$Name) {
  $root = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Lxss'
  foreach ($key in @(Get-ChildItem -LiteralPath $root -ErrorAction SilentlyContinue)) {
    $entry = Get-ItemProperty -LiteralPath $key.PSPath -ErrorAction SilentlyContinue
    if ($entry -and $entry.DistributionName -eq $Name -and $entry.BasePath) {
      return [string]$entry.BasePath
    }
  }
  $null
}
# Lxss stores BasePath with a trailing slash and can use the \\?\ prefix; WSL
# state may also report a different case. Compare one normalized form.
function Normalize-AnixPath([string]$Path) {
  if (-not $Path) { return '' }
  $p = $Path -replace '^\\\\\?\\', ''
  $p = $p -replace '/', '\'
  $p = $p.TrimEnd('\')
  try { $p = [IO.Path]::GetFullPath($p) } catch { }
  $p.TrimEnd('\')
}
function Test-AnixDistro([string]$Name, [string]$Destination) {
  $actual = Normalize-AnixPath (Get-DistroPath $Name)
  $wanted = Normalize-AnixPath $Destination
  if (-not $actual -or -not $wanted) { return $false }
  $actual -eq $wanted
}
# The registered distro's disk; reuse Get-DistroPath so both checks agree.
function Get-DistroDisk([string]$Name) {
  $base = Get-DistroPath $Name
  if (-not $base) { return $null }
  foreach ($file in @('ext4.vhdx', 'disk', 'rootfs')) {
    $path = Join-Path $base $file
    if (Test-Path -LiteralPath $path -PathType Leaf) { return (Get-Item -LiteralPath $path) }
  }
  $null
}
# A dynamic VHDX grows with its data; a sparse one reports its virtual size.
# fsutil's valid-data length is the written portion; return null when its output
# is localized or refused so the caller can fall back to the file length.
function Get-AllocatedBytes([IO.FileInfo]$File) {
  $length = $File.Length
  $text = ''
  $saved = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
  try {
    $text = (& fsutil.exe file queryvaliddata $File.FullName 2>$null | Out-String)
  } catch {
    $text = ''
  }
  $ErrorActionPreference = $saved
  # English fsutil prints "0x... (13,107,200 bytes)": the hex value needs no
  # locale, and the parenthesized decimal can carry thousands separators.
  $valid = $null
  $hex = [regex]::Match($text, '0x([0-9A-Fa-f]+)')
  if ($hex.Success) {
    try { $valid = [Convert]::ToInt64($hex.Groups[1].Value, 16) } catch { $valid = $null }
  }
  if (-not $valid) {
    $match = [regex]::Match($text, '\(([0-9][0-9,.\s]*)(?: bytes)?\)')
    if ($match.Success) {
      $digits = $match.Groups[1].Value -replace '[,.\s]', ''
      try { $valid = [int64]$digits } catch { $valid = $null }
    }
  }
  if ($valid -gt 0 -and $valid -le $length) { return $valid }
  $null
}
function Get-FreeBytes([string]$Path) {
  $root = [IO.Path]::GetPathRoot([IO.Path]::GetFullPath($Path))
  try { return (New-Object IO.DriveInfo($root)).AvailableFreeSpace }
  catch {
    try { return ((Get-PSDrive -Name $root.Substring(0, 1)).Free) }
    catch { return 0 }
  }
}
function Get-Gsudo {
  $cmd = Get-Command gsudo -ErrorAction SilentlyContinue
  if ($cmd) { return $cmd.Source }
  $exe = Join-Path $env:ProgramFiles 'gsudo\Current\gsudo.exe'; if (Test-Path -LiteralPath $exe) { return $exe }
  $null
}
function Invoke-Elevated {
  $gsudo = Get-Gsudo
  $sid = Get-CurrentUserSid
  if (-not $gsudo -and (Get-Command winget.exe -ErrorAction SilentlyContinue)) {
    Say 'installing gsudo'
    & winget.exe install --id gerardog.gsudo -e --silent --accept-package-agreements --accept-source-agreements | Out-Host
    $gsudo = Get-Gsudo
  }
  if (-not $gsudo) {
    # `irm | iex` has no $PSCommandPath; -File "" would be a command that runs
    # nothing. Point at the published file the user can save and run instead.
    if ([string]::IsNullOrWhiteSpace($PSCommandPath)) {
      Fail "Windows administrator rights are required, and this run has no script path. Save install.ps1 and run it from an elevated PowerShell:
  iwr $SelfUrl -OutFile install.ps1
  & .\install.ps1 -Action $Action
or install gsudo, cache one elevation with 'gsudo cache on', and rerun from SSH."
    }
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
  # Pin the exact bytes the elevated process will run. A custom -SelfUrl or a
  # direct invocation is covered by the same path when PSCommandPath exists.
  $scriptSha = ''
  if ($scriptPath -and (Test-Path -LiteralPath $scriptPath -PathType Leaf)) {
    $scriptSha = (Get-FileHash -LiteralPath $scriptPath -Algorithm SHA256).Hash
  }
  # The elevated process may not be able to read the WSL 9p share. Stage the
  # key on the Windows filesystem first; the elevated copy only sees a normal
  # %TEMP% path. The source path never changes and the key is never argv.
  # A hard-killed earlier run can leave a restricted key in %TEMP% before its
  # finally ran. Sweep only old files; a concurrent run's key is recent.
  Get-ChildItem -Path (Join-Path $env:TEMP 'anix-tailscale-*.key') -ErrorAction SilentlyContinue |
    Where-Object { $_.LastWriteTime -lt (Get-Date).AddHours(-1) } |
    ForEach-Object { Remove-KeyFile $_.FullName }
  $stagedKey = $null
  if ($AuthKeyFile -and $NoTailscale) {
    Write-Warning '-AuthKeyFile is ignored because -NoTailscale is set'
  }
  if ($AuthKeyFile -and -not $NoTailscale) {
    if (-not (Test-Path -LiteralPath $AuthKeyFile -PathType Leaf)) {
      Fail "-AuthKeyFile $AuthKeyFile does not exist or is not a file"
    }
    $AuthKeyFile = (Resolve-Path -LiteralPath $AuthKeyFile).ProviderPath
    try {
      $stagedKey = New-RestrictedKeyFile (Read-TailscaleKeyBytes $AuthKeyFile)
      $AuthKeyFile = $stagedKey
    } catch {
      Fail "could not stage the Tailscale key for elevation: $($_.Exception.Message)"
    }
  }
  $forward = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $scriptPath,
    '-Action', $Action, '-Distro', $Distro, '-Destination', $Destination,
    '-ImageUrl', $ImageUrl, '-ImageSha256', $ImageSha256, '-User', $User, '-Flake', $Flake,
    '-SelfUrl', $SelfUrl, '-ExpectedSid', $sid)
  if ($AuthKeyFile -and -not $NoTailscale) { $forward += @('-AuthKeyFile', $AuthKeyFile) }
  if ($scriptSha) { $forward += @('-StagedSha256', $scriptSha) }
  if ($Yes) { $forward += '-Yes' }
  if ($Migrate) { $forward += '-Migrate' }
  if ($NoMac) { $forward += '-NoMac' }
  if ($NoTailscale) { $forward += '-NoTailscale' }
  Say 'restarting elevated with gsudo'
  $code = 1
  try {
    & $gsudo -- powershell.exe @forward
    $code = $LASTEXITCODE
  } finally {
    if ($stagedKey) { Remove-KeyFile $stagedKey }
  }
  if ($tempScript) { Remove-Item -LiteralPath $tempScript -Force -ErrorAction SilentlyContinue }
  if ($null -eq $code) { $code = 1 }
  exit $code
}
# A dotfile manager may link .wslconfig from a repo. Resolve the link so the
# read, the compare, and the rename all touch the target, not the link.
function Resolve-AnixLink([string]$Path) {
  $item = Get-Item -LiteralPath $Path -Force -ErrorAction SilentlyContinue
  if (-not $item -or -not ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) { return $Path }
  $target = $null
  if ($item.PSObject.Properties['Target']) { $target = $item.Target }
  if (-not $target -and $item.PSObject.Properties['LinkTarget']) { $target = $item.LinkTarget }
  if (-not $target) {
    try { $target = [IO.File]::ResolveLinkTarget($item.FullName, $false).FullName } catch { }
  }
  if ($target -is [array]) { $target = $target[0] }
  if (-not $target) { return $Path }
  if (-not [IO.Path]::IsPathRooted($target)) {
    $target = Join-Path (Split-Path -Parent $item.FullName) $target
  }
  try { return [IO.Path]::GetFullPath($target) } catch { return $Path }
}
function Set-Interop {
  $path = Resolve-AnixLink (Join-Path $env:USERPROFILE '.wslconfig')
  $lines = @(); if (Test-Path -LiteralPath $path) { $lines = @(Get-Content -LiteralPath $path) }
  $kept = New-Object System.Collections.Generic.List[string]; $skip = $false
  foreach ($line in $lines) {
    if ($line -match '^\s*\[interop\]\s*(?:[#;].*)?$') { $skip = $true; continue }
    if ($skip -and $line -match '^\s*\[') { $skip = $false }
    if (-not $skip) { $kept.Add($line) }
  }
  while ($kept.Count -gt 0 -and [string]::IsNullOrWhiteSpace($kept[$kept.Count - 1])) { $kept.RemoveAt($kept.Count - 1) }
  if ($kept.Count -gt 0) { $kept.Add('') }
  $kept.Add('[interop]'); $kept.Add('enabled=true'); $kept.Add('appendWindowsPath=false')
  # Compare lines, not raw bytes: Get-Content drops CRLF/LF and the BOM, so an
  # unchanged config never forces a WSL restart just because of line endings.
  $want = $kept -join "`n"
  $have = $null
  if (Test-Path -LiteralPath $path) { $have = (@(Get-Content -LiteralPath $path) -join "`n") }
  if ($null -ne $have -and $have -ceq $want) {
    Say 'interop already set'
    return $false
  }
  $tmp = "$path.$([guid]::NewGuid().ToString('N')).tmp"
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
  return $true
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
    if ($Yes -and (Test-AnixDistro $Distro $dest)) { Say "reusing $Distro"; return }
    if (Test-AnixDistro $Distro $dest) {
      Fail "$Distro is already registered; unregister it or choose another -Distro"
    }
    Fail "a distro named $Distro already exists but is not the anix disk; unregister it or choose another name"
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
    # Clear-AnixDir removed the location; wsl --import needs it to exist again.
    [IO.Directory]::CreateDirectory($dest) | Out-Null
    & wsl.exe --import $Distro $dest $image --version 2 | Out-Host
  }
  if ($LASTEXITCODE -ne 0) {
    if ((Get-Distros) -contains $Distro) { & wsl.exe --unregister $Distro | Out-Null }
    if ($created -and -not (Clear-AnixDir $dest)) { throw "could not remove $dest; close anything using it and rerun" }
    Fail "could not import $Distro"
  }
  Say "imported $Distro"
  # The registry, not the requested location, decides where the distro lives.
  # A silent relocation would make a later reuse look safe when it is not.
  if (-not (Test-AnixDistro $Distro $dest)) {
    $registered = Get-DistroPath $Distro
    if (-not $registered) { $registered = '(not registered)' }
    Fail "the imported $Distro is registered at $registered, not $dest"
  }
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
    Write-Warning "New-NetFirewallHyperVRule failed: $($_.Exception.Message)"
    Fail 'could not add the firewall rule; rerun install.ps1 -Action Firewall'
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
function Get-TailscaleExe {
  $cmd = Get-Command tailscale.exe -ErrorAction SilentlyContinue
  if ($cmd) { return $cmd.Source }
  $exe = Join-Path $env:ProgramFiles 'Tailscale\tailscale.exe'
  if (Test-Path -LiteralPath $exe -PathType Leaf) { return $exe }
  $null
}
function Install-TailscaleExe {
  $exe = Get-TailscaleExe
  if ($exe) { return $exe }
  if (-not (Get-Command winget.exe -ErrorAction SilentlyContinue)) { return $null }
  Say 'installing Tailscale'
  try {
    & winget.exe install --id Tailscale.Tailscale --exact --silent `
      --accept-package-agreements --accept-source-agreements | Out-Host
  } catch {
    Write-Warning "could not install Tailscale: $($_.Exception.Message)"
  }
  for ($i = 0; $i -lt 15; $i++) {
    Start-Sleep -Seconds 2
    $exe = Get-TailscaleExe
    if ($exe) { return $exe }
  }
  $null
}
# The service alone does not keep the node connected: the tray app owns the
# local client session, and the backend drops to NoState when the last client
# disconnects. A CLI `tailscale up` therefore cannot hold the node up by
# itself. Start the app when it is missing, before the status check.
function Start-TailscaleGui {
  $gui = Join-Path $env:ProgramFiles 'Tailscale\tailscale-ipn.exe'
  if (-not (Test-Path -LiteralPath $gui -PathType Leaf)) { return }
  if (Get-Process -Name 'tailscale-ipn' -ErrorAction SilentlyContinue) { return }
  try { Start-Process -FilePath $gui | Out-Null } catch { }
}
function Get-TailscaleStatus([string]$Exe) {
  $saved = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
  try {
    # A NeedsLogin node can print valid JSON and exit nonzero. The JSON is
    # still the best description of the node, so parse it before deciding.
    $text = (& $Exe status --json 2>$null | Out-String)
  } catch {
    $text = ''
  }
  $ErrorActionPreference = $saved
  if ([string]::IsNullOrWhiteSpace($text)) { return $null }
  try { return ($text | ConvertFrom-Json) } catch { return $null }
}
function Test-TailscaleApc($Status) {
  if (-not $Status -or -not $Status.Self) { return $false }
  # The DNS label gains a collision suffix; HostName can stay exact. Prefer
  # the DNS identity and use HostName only when MagicDNS has no name yet.
  $dns = [string]$Status.Self.DNSName
  if (-not [string]::IsNullOrWhiteSpace($dns)) {
    $label = $dns.TrimEnd('.').Split('.')[0]
    return ($label -ieq 'apc')
  }
  return ([string]$Status.Self.HostName -ieq 'apc')
}
function Set-Tailscale {
  $exe = Install-TailscaleExe
  if (-not $exe) {
    Write-Warning 'Tailscale is not installed; install it from https://tailscale.com/download/windows, sign in, then rerun anix tailscale enable'
    return $false
  }
  $service = Get-Service -Name Tailscale -ErrorAction SilentlyContinue
  if ($service -and $service.Status -ne 'Running') {
    try { Start-Service -Name Tailscale } catch { }
  }
  Start-TailscaleGui
  $status = $null
  for ($i = 0; $i -lt 10; $i++) {
    $status = Get-TailscaleStatus $exe
    if ($status) { break }
    Start-Sleep -Seconds 2
  }
  # A logged-in node comes back as soon as the app attaches. Wait briefly for
  # Running before deciding to spend the auth key on a second login.
  if ($status -and $status.BackendState -ne 'Running') {
    for ($i = 0; $i -lt 6; $i++) {
      Start-Sleep -Milliseconds 500
      $status = Get-TailscaleStatus $exe
      if ($status -and $status.BackendState -eq 'Running') { break }
    }
  }
  # A node named apc that is stopped or waiting for login is not up. Only a
  # running node skips the enrollment/rename branch.
  if ($status -and $status.BackendState -eq 'Running' -and (Test-TailscaleApc $status)) {
    Say 'Tailscale is up as apc'; return $true
  }
  if ($AuthKeyFile -and -not (Test-Path -LiteralPath $AuthKeyFile -PathType Leaf)) {
    Fail "-AuthKeyFile $AuthKeyFile does not exist or is not a file"
  }

  $temp = $null
  try {
    if ($AuthKeyFile -and (Test-Path -LiteralPath $AuthKeyFile -PathType Leaf)) {
      # Read and normalize the key into memory, then write it through a handle
      # opened before the ACL is tightened. Copy-Item into a read-only
      # destination fails because the destination grants no write access.
      $bytes = Read-TailscaleKeyBytes $AuthKeyFile
      $temp = New-RestrictedKeyFile $bytes
    }
    if (-not $status -or -not $status.Self -or $status.BackendState -ne 'Running') {
      if (-not $temp) {
        Write-Warning 'Tailscale is installed but not signed in; sign in through the Tailscale menu on apc, then rerun anix tailscale enable'
        return $false
      }
      Say 'using the staged Tailscale key'
      & $exe up "--auth-key=file:$temp" --hostname=apc --accept-dns=true --accept-routes=false | Out-Host
    } else {
      & $exe set --hostname=apc --accept-dns=true --accept-routes=false | Out-Host
    }
    for ($i = 0; $i -lt 15; $i++) {
      Start-Sleep -Seconds 2
      $status = Get-TailscaleStatus $exe
      if ($status -and $status.BackendState -eq 'Running' -and (Test-TailscaleApc $status)) {
        Say 'Tailscale is up as apc'; return $true
      }
    }
    if ($status -and $status.BackendState -eq 'Running') {
      $name = [string]$status.Self.DNSName
      if ([string]::IsNullOrWhiteSpace($name)) { $name = [string]$status.Self.HostName }
      if ([string]::IsNullOrWhiteSpace($name)) { $name = 'another name' }
      Write-Warning "Tailscale is running as $name, not apc; rename the machine in the admin console (Machines, Edit machine name), then rerun anix tailscale enable"
    } else {
      Write-Warning 'Tailscale did not start; open the Tailscale app on apc, sign in, then rerun anix tailscale enable'
    }
    return $false
  } catch {
    Write-Warning "Tailscale setup failed: $($_.Exception.Message)"
    return $false
  } finally {
    if ($temp) { Remove-KeyFile $temp }
  }
}
function Ensure-SshKey {
  $dir = Join-Path $env:USERPROFILE '.ssh'; $key = Join-Path $dir 'id_ed25519'
  New-Item -ItemType Directory -Force -Path $dir | Out-Null
  $sshKeygen = Join-Path $env:SystemRoot 'System32\OpenSSH\ssh-keygen.exe'
  if (-not (Test-Path -LiteralPath $sshKeygen)) { $sshKeygen = 'ssh-keygen.exe' }
  if (-not (Test-Path -LiteralPath $key)) {
    # ArgumentList is joined without PowerShell escaping, so the CRT sees -N "".
    $keygen = Start-Process -FilePath $sshKeygen -Wait -NoNewWindow -PassThru -ArgumentList @(
      '-q', '-t', 'ed25519', '-N', '""', '-C', "`"anix@$env:COMPUTERNAME`"", '-f', "`"$key`"")
    if ($keygen.ExitCode -ne 0) { Fail "could not create $key" }
  }
  # A stale .pub beside a replaced private key would be printed and authorized.
  # Whenever the private key exists it is authoritative: derive its public half
  # with stdin from NUL so an encrypted key fails instead of prompting, and
  # rewrite a mismatched .pub. Only when derivation is impossible is an existing
  # non-empty .pub kept, with a warning.
  $pub = "$key.pub"
  $nullIn = if ($env:OS -eq 'Windows_NT') { 'NUL' } else { '/dev/null' }
  $derivedOut = [IO.Path]::GetTempFileName()
  $derivedErr = [IO.Path]::GetTempFileName()
  $deriveCode = 1
  try {
    $derive = Start-Process -FilePath $sshKeygen -Wait -NoNewWindow -PassThru `
      -ArgumentList @('-y', '-f', "`"$key`"") `
      -RedirectStandardInput $nullIn -RedirectStandardOutput $derivedOut -RedirectStandardError $derivedErr
    $deriveCode = $derive.ExitCode
  } catch {
    $deriveCode = 1
  }
  $derivedKey = if ($deriveCode -eq 0) { (Get-Content -LiteralPath $derivedOut -Raw).Trim() } else { '' }
  Remove-Item -LiteralPath $derivedOut, $derivedErr -Force -ErrorAction SilentlyContinue
  $hasPub = (Test-Path -LiteralPath $pub -PathType Leaf) -and ((Get-Item -LiteralPath $pub).Length -gt 0)
  if ($derivedKey) {
    $havePub = if ($hasPub) { (Get-Content -LiteralPath $pub -Raw).Trim() } else { '' }
    if ($havePub -ne $derivedKey) {
      if ($hasPub) { Write-Warning "replacing $pub with the public half of $key" }
      Set-Content -LiteralPath $pub -Value $derivedKey -Encoding ASCII
    }
  } elseif ($hasPub) {
    Write-Warning "could not derive the public key from $key; keeping the existing $pub"
  } else {
    Fail "could not derive $pub; run: ssh-keygen -y -f `"$key`" > `"$pub`""
  }
  $owner = [Security.Principal.WindowsIdentity]::GetCurrent().Name
  # /inheritance:r leaves only the owner's explicit right. (F), not (R): a rerun
  # replaces a mismatched .pub, which needs write access for the owner, while
  # every other account is still denied.
  & icacls.exe $key /inheritance:r /grant:r "${owner}:(F)" | Out-Null
  if ($LASTEXITCODE -ne 0) { Fail "could not protect $key" }
  & icacls.exe $pub /inheritance:r /grant:r "${owner}:(F)" | Out-Null
  if ($LASTEXITCODE -ne 0) { Fail "could not protect $pub" }
  Say "SSH key: $pub"
  Get-Content -LiteralPath $pub | Write-Host
}
function Test-Wsl {
  if (-not (Get-Command wsl.exe -ErrorAction SilentlyContinue)) { return $false }
  $saved = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
  & wsl.exe --status *> $null
  $ready = ($LASTEXITCODE -eq 0); $ErrorActionPreference = $saved; $ready
}
# Every distro whose /etc/os-release says Ubuntu, in wsl -l order. A stale
# Ubuntu registered before the real Ubuntu-24.04 must not win just by order;
# the caller picks the first one that also has a usable login.
function Find-Ubuntu {
  $found = New-Object System.Collections.Generic.List[string]
  foreach ($candidate in Get-Distros) {
    $saved = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
    $release = & wsl.exe -d $candidate -u root -- cat /etc/os-release 2>$null; $ErrorActionPreference = $saved
    if ($LASTEXITCODE -eq 0 -and ($release -join "`n") -match 'ID=ubuntu') { $found.Add($candidate) }
  }
  $found
}
# Whether a distro's login exists: Present, Absent, or Unknown. root's PATH from
# wsl --exec has no id, hence the absolute path. Only id's own "no such user"
# means the login is absent; a distro that cannot start is unknown, never absent.
function Get-AnixLoginState([string]$Name, [string]$Login) {
  $saved = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
  $out = (& wsl.exe -d $Name -u root -- /run/current-system/sw/bin/id -u $Login 2>&1 | Out-String)
  $code = $LASTEXITCODE
  $ErrorActionPreference = $saved
  if ($code -eq 0) { return 'Present' }
  if ($out -match 'no such user|unknown user') { return 'Absent' }
  'Unknown'
}
function Invoke-Install {
  # The migration always imports NixOS at %LOCALAPPDATA%\anix\NixOS; a custom
  # -Distro or -Destination would silently install somewhere else. Refuse it
  # before WSL is touched.
  if ($Migrate) {
    $migrateDest = Join-Path $env:LOCALAPPDATA 'anix\NixOS'
    if ($Distro -ne 'NixOS' -or $Destination -ne $migrateDest) {
      Fail "-Migrate always installs NixOS at $migrateDest; drop -Distro and -Destination"
    }
  }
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
  Ensure-SshKey
  $interopChanged = Set-Interop
  # [interop] and the rest of .wslconfig only apply to a fresh WSL VM. A plain
  # rerun with an unchanged file must not kill unrelated distros, so shut down
  # only when the file changed; ask first unless -Yes.
  if ($interopChanged) {
    # wsl --shutdown stops every running distro, so it needs consent. A
    # redirected stdin (the CLI's gsudo child, CI) cannot answer; fail with the
    # manual step instead of killing unrelated distros unattended.
    if (-not $Yes) {
      if ([Console]::IsInputRedirected) {
        Fail 'interop settings changed; run wsl --shutdown from Windows and rerun, or pass -Yes'
      }
      $answer = Read-Host 'Restart WSL (stops every running distro) to apply the interop settings? [Y/n]'
      if ($answer -and $answer -notmatch '^[Yy]') {
        Fail 'interop settings changed; run wsl --shutdown from Windows and rerun, or pass -Yes'
      }
    }
    Say 'shutting down WSL so the interop settings apply'
    $saved = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
    & wsl.exe --shutdown | Out-Null
    $ErrorActionPreference = $saved
  }
  if ($Migrate) {
    # Snapshot each distro's disk before Find-Ubuntu starts one, so a backup is
    # judged against the disk as it was, not after the probe wrote to it.
    $diskByDistro = @{}
    foreach ($d in @(Get-Distros)) {
      $info = Get-DistroDisk $d
      if ($info) { $diskByDistro[$d] = $info }
    }
    $ubuntus = @(Find-Ubuntu)
    if ($ubuntus.Count -gt 0) {
      # --exec without -u runs the distro default, which is root on a fresh
      # Ubuntu; the inner install refuses root. The Windows account name
      # (Winona) and the Ubuntu login (winona) differ, so try -User, its
      # sanitized form, then the distro's default login, and use the first
      # existing non-root uid. root is never a candidate. Every Ubuntu is
      # tried, so a stale distro registered first cannot decide the export.
      $ubuntu = $null
      $runAs = $null
      $triedBy = New-Object System.Collections.Generic.List[string]
      foreach ($candidate in $ubuntus) {
        $candidates = New-Object System.Collections.Generic.List[string]
        foreach ($name in @($User, (ConvertTo-AnixName $User), (Get-DefaultLogin $candidate))) {
          if (-not $name) { continue }
          if ($name -ceq 'root') { continue }
          if (-not $candidates.Contains($name)) { $candidates.Add($name) }
        }
        $tried = if ($candidates.Count) { $candidates -join ', ' } else { 'none' }
        $triedBy.Add("${candidate}: $tried")
        foreach ($name in $candidates) {
          if (Test-LinuxLogin $candidate $name) { $ubuntu = $candidate; $runAs = $name; break }
        }
        if ($ubuntu) { break }
      }
      if (-not $ubuntu) {
        Fail "no Ubuntu distro has a usable login; tried $($triedBy -join '; '). Start one as your user or pass -User <login>"
      }
      $ubuntuDisk = $diskByDistro[$ubuntu]
      $flags = '--migrate'
      if ($Yes) { $flags += ' --yes' }
      if ($NoMac) { $flags += ' --no-mac' }
      if ($NoTailscale) { $flags += ' --no-tailscale' }
      Say "migrating from $ubuntu as $runAs"

      # The inner install.sh must import the same image as this script. Every
      # interpolated value is bash-quoted so an apostrophe (O'Brien, a path)
      # cannot break the command line.
      $imageEnv = "ANIX_IMAGE_URL=$(BashQuote $ImageUrl) ANIX_IMAGE_SHA=$(BashQuote $ImageSha256)"
      $backupEnv = ''
      $tar = $null
      # Set once the distro is stopped for the export; the reuse and supplied-tar
      # paths still need a terminate before the inner install.
      $stopped = $false
      $envTar = if ($env:ANIX_BACKUP_TAR) { $env:ANIX_BACKUP_TAR } else { '' }
      if ($envTar -and (Test-Path -LiteralPath $envTar -PathType Leaf) -and
        ((Get-Item -LiteralPath $envTar).Length -gt 0)) {
        # wslpath cannot convert a relative Windows path, so forward an absolute
        # one. Test-Path resolves against the PowerShell location while
        # [IO.Path]::GetFullPath uses the process cwd, which a caller may have
        # changed; resolve through PowerShell and forward exactly what was
        # re-checked.
        $resolved = $null
        try { $resolved = (Resolve-Path -LiteralPath $envTar).ProviderPath } catch { $resolved = $null }
        if (-not $resolved -or -not (Test-Path -LiteralPath $resolved -PathType Leaf) -or
          ((Get-Item -LiteralPath $resolved).Length -le 0)) {
          Fail "ANIX_BACKUP_TAR=$envTar could not be resolved to a non-empty file; set it to an absolute path or clear it"
        }
        $envTar = $resolved
        # A tar exported by hand already holds the distro; do not export again
        # and never delete a tar this script did not create. The one exception
        # is this script's own kept export (the path the failure message
        # prints): adopt it so a successful rerun removes it.
        $keptTar = Join-Path $env:TEMP 'anix-ubuntu-backup.tar'
        if ((Normalize-AnixPath $envTar) -eq (Normalize-AnixPath $keptTar)) { $tar = $envTar }
        Say "using the supplied backup tar $envTar"
        $backupEnv = " ANIX_BACKUP_TAR=$(BashQuote $envTar)"
      } else {
        if ($envTar) { Write-Warning "ANIX_BACKUP_TAR=$envTar is missing or empty; exporting instead" }
        $agePath = Join-Path $env:USERPROFILE 'anix-ubuntu-backup.tar.age'
        $reuseBackup = $false
        if ($ubuntuDisk -and (Test-Path -LiteralPath $agePath -PathType Leaf) -and
          ((Get-Item -LiteralPath $agePath).Length -gt 0)) {
          # A .age older than the disk no longer describes the distro; when the
          # disk time is unknown, export rather than trust the backup.
          $reuseBackup = ((Get-Item -LiteralPath $agePath).LastWriteTimeUtc -gt $ubuntuDisk.LastWriteTimeUtc)
        }
        if ($reuseBackup) {
          # The CLI reuses a non-empty .age and never exports again; a fresh
          # export would silently overwrite a good backup.
          Say "reusing backup $agePath"
        } else {
          # A running distro cannot export itself through wsl.exe, so stop it and
          # export from Windows here; the inner CLI only encrypts the tar. The
          # tar and the encrypted copy exist together, so require room for both
          # and fail before terminating the distro.
          $tar = Join-Path $env:TEMP 'anix-ubuntu-backup.tar'
          $manual = Join-Path $env:USERPROFILE 'anix-ubuntu-backup.tar'
          # fsutil's allocated size is the only trustworthy measure; the file
          # length is only the allocated size for a dynamic VHDX and the virtual
          # size (~1 TB) for a sparse one, so never fail the export on it.
          $sizeKnown = $false
          if ($ubuntuDisk) {
            $size = Get-AllocatedBytes $ubuntuDisk
            if ($size) {
              $sizeKnown = $true
            } else {
              # fsutil output can be localized or refused by policy; a dynamic
              # VHDX's file length is its allocated size, so fall back to it
              # instead of failing a valid export.
              try { $size = (Get-Item -LiteralPath $ubuntuDisk.FullName).Length } catch { $size = 0 }
            }
          } else {
            # No disk file to measure: 4 GB is a deliberate conservative
            # estimate, not a sparse virtual length, so keep the real Fail.
            $size = [int64]4GB
            $sizeKnown = $true
          }
          if (-not $size) {
            # The disk file vanished or cannot be read. Warn and export without
            # the free-space check rather than fail; an export that really runs
            # out of space still fails at wsl --export.
            Write-Warning "could not read the allocated size of $($ubuntuDisk.FullName); exporting without the free-space check. If it fails, export manually from Windows: wsl --terminate $ubuntu; wsl --export $ubuntu `"$manual`"; then set ANIX_BACKUP_TAR=`"$manual`" and rerun."
          } else {
            $tarRoot = [IO.Path]::GetPathRoot([IO.Path]::GetFullPath($tar))
            $ageRoot = [IO.Path]::GetPathRoot([IO.Path]::GetFullPath($env:USERPROFILE))
            $sameDrive = ($tarRoot -ieq $ageRoot)
            $needTar = if ($sameDrive) { $size * 2 + 1GB } else { $size + 1GB }
            $needAge = if ($sameDrive) { 0 } else { $size + 1GB }
            $freeTar = Get-FreeBytes $tar
            $freeAge = Get-FreeBytes $env:USERPROFILE
            if ($freeTar -lt $needTar -or $freeAge -lt $needAge) {
              $needText = if ($sameDrive) {
                "need about $([Math]::Ceiling($needTar / 1GB)) GB free on $tarRoot"
              } else {
                "need about $([Math]::Ceiling($needTar / 1GB)) GB on $tarRoot and $([Math]::Ceiling($needAge / 1GB)) GB on $ageRoot"
              }
              $haveText = if ($sameDrive) {
                "have $([Math]::Floor($freeTar / 1GB)) GB"
              } else {
                "have $([Math]::Floor($freeTar / 1GB)) GB and $([Math]::Floor($freeAge / 1GB)) GB"
              }
              if (-not $sizeKnown) {
                # $size came from the file length, not fsutil. A sparse VHDX's
                # length is its virtual size, which would abort an export that
                # fits, so skip the check and let wsl --export decide.
                Write-Warning "not enough free space for an export of about $([Math]::Floor($size / 1GB)) GB ($needText, $haveText). A sparse VHDX reports its virtual size rather than its allocated data, so the check is skipped; the export may still fail. If it does, export manually from Windows:`n  wsl --terminate $ubuntu`n  wsl --export $ubuntu `"$manual`"`nthen set ANIX_BACKUP_TAR=`"$manual`" and rerun."
              } else {
                Fail "not enough free space to export ${ubuntu}: $needText, $haveText. Free space, or export manually from Windows:`n  wsl --terminate $ubuntu`n  wsl --export $ubuntu `"$manual`"`nthen set ANIX_BACKUP_TAR=`"$manual`" and rerun; the anix CLI encrypts it."
              }
            }
          }
          Remove-Item -LiteralPath $tar -Force -ErrorAction SilentlyContinue
          Say "exporting $ubuntu to $tar"
          & wsl.exe --terminate $ubuntu | Out-Null
          $stopped = $true
          & wsl.exe --export $ubuntu $tar | Out-Host
          if ($LASTEXITCODE -ne 0) {
            Remove-Item -LiteralPath $tar -Force -ErrorAction SilentlyContinue
            Fail "wsl --export $ubuntu failed with $LASTEXITCODE"
          }
          $backupEnv = " ANIX_BACKUP_TAR=$(BashQuote $tar)"
        }
      }
      # The inner CLI checks Windows interop at startup; a distro left running by
      # Find-Ubuntu or the login probe would hand it the old console state and
      # exit 3. Stop it after the backup decision, before the inner install.sh,
      # on every path; the export branch already stopped it to export.
      if (-not $stopped) { & wsl.exe --terminate $ubuntu | Out-Null }
      # The migration runs install.sh inside Ubuntu, so the key path must be a
      # path that distro can read. The outer elevation already staged a
      # restricted Windows copy; convert that copy, never the original.
      $keyEnv = ''
      if ($AuthKeyFile -and -not $NoTailscale) {
        if (-not (Test-Path -LiteralPath $AuthKeyFile -PathType Leaf)) {
          Fail "-AuthKeyFile $AuthKeyFile does not exist or is not a file"
        }
        $resolvedKey = (Resolve-Path -LiteralPath $AuthKeyFile).ProviderPath
        $wslKey = (& wsl.exe -d $ubuntu -- wslpath -u $resolvedKey 2>$null | Select-Object -First 1)
        if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace($wslKey)) {
          Fail "could not convert -AuthKeyFile $AuthKeyFile to the $ubuntu WSL path"
        }
        $keyEnv = " ANIX_TAILSCALE_KEY_FILE=$(BashQuote ([string]$wslKey).Trim())"
      }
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
        # A fixed /tmp path clobbers a concurrent run's file and is left behind
        # on failure; use the sibling mktemp + trap pattern.
        $inner = "f=`$(mktemp); trap 'rm -f `$f' EXIT; printf %s $(BashQuote $b64) | base64 -d > `$f && " +
          "$imageEnv$backupEnv$keyEnv ANIX_FLAKE=$(BashQuote $Flake) bash `$f $flags"
      } else {
        # `irm | iex` has no script path; fetch the same revision as this
        # script instead of hard-coding main. For a path:, https:, or pull
        # request flake that revision is still main, so there is no install.sh
        # matching the flake; ask for the file instead of running main's.
        if (-not $selfGiven -and -not $pinnedOk) {
          Fail "cannot fetch install.sh for $Flake; the migration must run the same revision as install.ps1. Save install.sh beside install.ps1 and rerun:
  iwr $($defaultSelf -replace 'install\.ps1$', 'install.sh') -OutFile install.sh"
        }
        $url = $SelfUrl -replace 'install\.ps1$', 'install.sh'
        $inner = "f=`$(mktemp); trap 'rm -f `$f' EXIT; curl -fsSL $(BashQuote $url) -o `$f && " +
          "$imageEnv$backupEnv$keyEnv ANIX_FLAKE=$(BashQuote $Flake) bash `$f $flags"
      }
      # --exec keeps stdin on the console, so an interactive inner install can
      # still prompt.
      & wsl.exe -d $ubuntu -u $runAs --exec bash -lc $inner
      $code = $LASTEXITCODE
      # The tar is a local copy made here; keep it after a failure so a retry
      # does not have to export again, and remove it once the inner install is
      # done with it. Only $tar is ever touched: a supplied tar other than this
      # script's own kept export is never assigned to it.
      if ($tar -and $code -eq 0) {
        Remove-Item -LiteralPath $tar -Force -ErrorAction SilentlyContinue
      } elseif ($tar) {
        Write-Host "kept the $ubuntu export; rerun with ANIX_BACKUP_TAR=`"$tar`" to reuse it"
      }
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
    # Reuse only the anix disk. When the registry points elsewhere, a marker
    # probe separates a working foreign NixOS from one that cannot start;
    # unregister advice is safe only for a distro that answers.
    if (-not (Test-AnixDistro $Distro $Destination)) {
      $saved = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
      $probeOut = (& wsl.exe -d $Distro -u root -- /bin/sh -c 'test -e /etc/NIXOS' 2>&1 | Out-String)
      $probe = $LASTEXITCODE
      $ErrorActionPreference = $saved
      switch ($probe) {
        0 { Fail "the existing NixOS at $(Get-DistroPath $Distro) is not the anix distro; unregister it or choose another name" }
        1 { Fail "the existing $Distro is not the anix distro; unregister it or choose another name" }
        default { Fail "could not start $Distro; run wsl -d $Distro and fix it first" }
      }
    }
    # A failed first provision, or Import followed by Install, leaves the
    # distro without the login; probe instead of assuming reuse is done.
    $loginState = Get-AnixLoginState $Distro $anixUser
    if ($loginState -eq 'Present') {
      $needsProvision = $false
      Say "skipping root provisioning; $Distro already has $anixUser"
    } elseif ($loginState -eq 'Absent') {
      Say "$Distro is missing the $anixUser login; provisioning it"
    } else {
      Fail "could not start $Distro; run wsl -d $Distro and fix it first"
    }
  } else {
    Invoke-Import
    # A custom image may ship the login already; leaving $needsProvision true
    # would fail --provision-user with "the user already exists". Only Present
    # clears it: absent or unknown still provisions, so a probe that cannot
    # start the fresh distro is surfaced by the provision itself.
    if ((Get-AnixLoginState $Distro $anixUser) -eq 'Present') {
      $needsProvision = $false
      Say "skipping root provisioning; $Distro already has $anixUser"
    }
  }
  $runAs = $User
  if ($needsProvision) {
    Say "provisioning $anixUser in $Distro"
    # A failed provision leaves /root/.config/anix behind; the next install with
    # a different -User would then hit "configures X, not Y". The checkout is
    # disposable: clear it before the run, and again after a success.
    $saved = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
    & wsl.exe -d $Distro -u root -- /run/current-system/sw/bin/rm -rf /root/.config/anix 2>$null | Out-Null
    $ErrorActionPreference = $saved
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
  $installEnv = @("ANIX_FLAKE=$Flake")
  if ($AuthKeyFile -and -not $NoTailscale) {
    if (-not (Test-Path -LiteralPath $AuthKeyFile -PathType Leaf)) {
      Fail "-AuthKeyFile $AuthKeyFile does not exist or is not a file"
    }
    # wslpath needs an absolute Windows path. The key itself never appears in
    # the command line.
    $resolvedKey = (Resolve-Path -LiteralPath $AuthKeyFile).ProviderPath
    $wslKey = (& wsl.exe -d $Distro -- wslpath -u $resolvedKey 2>$null | Select-Object -First 1)
    if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace($wslKey)) {
      # NixOS-WSL does not ship wslpath. The distro's default automount exposes
      # a drive at /mnt/<lowercase letter>, which is where wslpath would put it.
      if ($resolvedKey -match '^([A-Za-z]):[\\/](.*)$') {
        $wslKey = '/mnt/' + $matches[1].ToLowerInvariant() + '/' + ($matches[2] -replace '\\', '/')
      }
    }
    if ([string]::IsNullOrWhiteSpace($wslKey)) {
      Fail "could not convert -AuthKeyFile $AuthKeyFile to a WSL path"
    }
    $installEnv += "ANIX_TAILSCALE_KEY_FILE=$(([string]$wslKey).Trim())"
  }
  $install = @('-d', $Distro, '-u', $runAs, '--', '/run/current-system/sw/bin/env') + $installEnv + @(
    '/run/current-system/sw/bin/nix',
    '--extra-experimental-features', 'nix-command flakes', 'run',
    "$Flake#anix", '--', 'install')
  if ($Yes) { $install += '--yes' }
  if ($NoMac) { $install += '--no-mac' }
  if ($NoTailscale) { $install += '--no-tailscale' }
  # Windows PowerShell 5.1 turns native stderr into ErrorRecords under
  # $ErrorActionPreference='Stop'; one nix warning would abort the install.
  # An interactive run must inherit stdio: piping through ForEach-Object waits
  # for a complete line, so an unterminated prompt is not shown before the
  # answer. Only the non-interactive -Yes path captures output for the exit-3
  # hint.
  $installText = ''
  $oldEap = $ErrorActionPreference
  $ErrorActionPreference = 'Continue'
  try {
    if ($Yes) {
      & wsl.exe @install 2>&1 | ForEach-Object {
        $line = "$_"
        # Only the tail is needed for the exit-3 marker; do not retain a long
        # install log in memory.
        $installText += "$line`n"
        if ($installText.Length -gt 8192) {
          $installText = $installText.Substring($installText.Length - 8192)
        }
        Write-Host $line
      }
    } else {
      & wsl.exe @install
    }
    $code = $LASTEXITCODE
  } finally {
    $ErrorActionPreference = $oldEap
  }
  if ($code -eq 3) {
    if ($installText -match 'wsl --shutdown') {
      Say 'WSL networking changed; run wsl --shutdown from Windows, then rerun this installer.'
    } elseif ([string]::IsNullOrEmpty($installText)) {
      # Interactive mode inherits stdio, so the reason is above rather than in
      # $installText. Keep the .wslconfig checkpoint discoverable.
      Say 'anix install needs a human step. If the message above mentions wsl --shutdown, run that from Windows first, then rerun this installer.'
    } else {
      Say 'anix install needs a human step; read the message above, then rerun this installer.'
    }
    exit 3
  }
  if ($code -ne 0) { Fail 'anix install failed; rerun it inside the distro' }
  Say 'done'; Write-Host 'anix install adds the firewall rule, the keep-alive task, and tssh through the helper.'
}

if (-not (Test-Admin)) {
  if ($Action -eq 'Import') { Fail 'Import needs an elevated PowerShell; the anix CLI stages it through gsudo' }
  if ($Action -in @('Install', 'Firewall', 'KeepAlive', 'Tailscale')) { Invoke-Elevated }
}
switch ($Action) {
  'Import' { Invoke-Import }
  'Firewall' { Set-Firewall }
  'KeepAlive' { Set-KeepAlive }
  'Tssh' { Install-Tssh }
  'Tailscale' { if (-not (Set-Tailscale)) { exit 3 } }
  # The CLI treats exit 3 as "no change" and skips the wsl --shutdown note.
  'Interop' {
    if (Set-Interop) {
      Write-Host 'run wsl --shutdown from Windows to apply [interop]'
    } else {
      exit 3
    }
  }
  'Install' { Invoke-Install }
}
exit 0
