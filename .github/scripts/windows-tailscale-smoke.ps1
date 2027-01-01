$ErrorActionPreference = 'Stop'
$key = Join-Path $env:TEMP 'anix-tailscale-smoke.key'
$staged = Join-Path $env:TEMP 'anix-tailscale-*.key'
$log = Join-Path $env:TEMP 'anix-tailscale-smoke.log'
Set-Content -LiteralPath $key -Value 'tskey-invalid-smoke-key' -NoNewline
Write-Host "running installer/windows/bootstrap.ps1 -Action Tailscale with an invalid key"
try {
  # Tee the child's output as it arrives: a capture that only prints
  # on failure loses everything when the step dies without a message.
  & powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$env:GITHUB_WORKSPACE\installer\windows\bootstrap.ps1" -Action Tailscale -AuthKeyFile $key 2>&1 |
    Tee-Object -FilePath $log | Out-Null
  $code = $LASTEXITCODE
} finally {
  Remove-Item -LiteralPath $key -Force -ErrorAction SilentlyContinue
}
Write-Host "installer/windows/bootstrap.ps1 exited $code"
if ($code -ne 3) {
  Get-Content -LiteralPath $log -Tail 40 -ErrorAction SilentlyContinue | Write-Host
  throw "the Tailscale action should report a rejected key as exit 3, got $code"
}
if (-not (Select-String -LiteralPath $log -Pattern 'using the staged Tailscale key' -Quiet)) {
  Get-Content -LiteralPath $log -Tail 40 -ErrorAction SilentlyContinue | Write-Host
  throw "the Tailscale action failed before it exercised the key"
}
$left = Get-ChildItem -Path $staged -ErrorAction SilentlyContinue
if ($left) {
  Write-Host ($left | ForEach-Object FullName)
  throw "the Tailscale action left a staged key file behind"
}
Remove-Item -LiteralPath $key -Force -ErrorAction SilentlyContinue
# The runner appends `exit $LASTEXITCODE`; the child's expected 3 must
# not become the step's exit code.
$global:LASTEXITCODE = 0
