$ErrorActionPreference = 'Stop'

if ($env:ASSERT_DISTRO -eq 'true') {
  $check = 'test -f ~/.config/anix/local/anix.toml && test -s ~/.ssh/authorized_keys && test "$(cat ~/.config/anix/install.status)" = 0'
  if ($env:ASSERT_PROJECT_MARKER -eq 'true') {
    $check += ' && test -f ~/src/ci-proj/marker'
  }
  wsl -d NixOS -u anix --exec bash -lc $check
  if ($LASTEXITCODE -ne 0) { throw "the fresh install did not reach the NixOS distro" }
}

if ($env:ASSERT_INTEROP -eq 'true') {
  # The inner install's `anix install` runs installer/windows/bootstrap.ps1 -Action Interop,
  # which rewrites [interop]. The CLI's `wsl --shutdown` note is
  # best-effort (printed on InteropOutcome::Changed, silent on exit 3),
  # so the rewritten file is the durable assertion here; the PS1
  # guidance has its own test.
  $path = Join-Path $env:USERPROFILE '.wslconfig'
  if (-not (Test-Path -LiteralPath $path)) { throw "$path is missing after the install" }
  $wslconfig = Get-Content -LiteralPath $path -Raw
  # Set-Interop writes CRLF; `$` lands after the `\r` in .NET, so allow it.
  if ($wslconfig -notmatch '(?m)^\[interop\]\r?$') {
    throw "$path has no [interop] section"
  }
  if ($wslconfig -notmatch '(?m)^appendWindowsPath=false\r?$') {
    throw "$path does not set appendWindowsPath=false"
  }
}

if ($env:ASSERT_WINDOWS_EXTRAS -eq 'true') {
  $task = Get-ScheduledTask -TaskName 'anix-wsl' -ErrorAction SilentlyContinue
  if (-not $task) { throw "the anix-wsl logon task is missing" }
  if ([string]$task.Principal.RunLevel -ne 'Highest') { throw "the anix-wsl logon task is not elevated" }
  if ($task.State -eq 'Disabled') { throw "the anix-wsl logon task is disabled" }
  if (-not (Get-NetFirewallHyperVRule -Name 'WSL-nfsd-2049' -ErrorAction SilentlyContinue)) {
    throw "the WSL-nfsd-2049 firewall rule is missing"
  }
  wsl -d NixOS -u anix -- test -s /home/anix/.ssh/authorized_keys
  if ($LASTEXITCODE -ne 0) { throw "anix's authorized_keys is missing" }
  $wslconfig = Get-Content (Join-Path $env:USERPROFILE '.wslconfig') -Raw
  if ($wslconfig -notmatch 'appendWindowsPath=false') {
    throw ".wslconfig does not set appendWindowsPath=false"
  }
}

if ($env:ASSERT_HOST_CHECK -eq 'true') {
  wsl -d NixOS -u anix --exec bash -lc 'cd ~/.config/anix && timeout --kill-after=10s 3600s ./tests/check.sh'
  if ($LASTEXITCODE -ne 0) { throw "check.sh failed in the new distro with $LASTEXITCODE" }
}
