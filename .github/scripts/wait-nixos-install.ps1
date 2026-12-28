$ErrorActionPreference = 'Stop'
$status = '/home/winona/.config/anix/install.status'
$deadline = (Get-Date).AddMinutes(60)
# The tmux session starts the install detached and returns at once;
# only a numeric install.status proves the inner run finished, so the
# pre-tmux `started` marker must not end the wait.
$code = $null
while ((Get-Date) -lt $deadline) {
  $text = (wsl -d NixOS -u winona -- cat $status 2>$null | Out-String).Trim()
  if ($LASTEXITCODE -eq 0 -and $text -match '^\d+$') { $code = $text; break }
  Start-Sleep -Seconds 30
}
if ($null -eq $code) {
  wsl -d NixOS -u winona --exec bash -lc 'tmux capture-pane -p -t anix-install 2>/dev/null || echo "no anix-install pane left to capture"'
  throw "the install inside NixOS wrote no finished install.status within 60 minutes"
}
if ($code -ne '0') {
  wsl -d NixOS -u winona --exec bash -lc 'tmux capture-pane -p -t anix-install 2>/dev/null || echo "no anix-install pane left to capture"'
  throw "the install inside NixOS failed with status $code"
}
Write-Host "the install inside NixOS finished with status $code"
