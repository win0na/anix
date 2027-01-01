$ErrorActionPreference = 'Stop'
wsl -d Ubuntu -u anix --exec bash -lc 'mkdir -p ~/src/ci-proj && echo ok > ~/src/ci-proj/marker'
if ($LASTEXITCODE -ne 0) { throw "could not seed the Ubuntu project" }

$inner = @'
set -euo pipefail
curl -fsSL --retry 5 --retry-delay 2 "https://raw.githubusercontent.com/win0na/anix/__SHA__/installer/bootstrap.sh" -o /tmp/bootstrap.sh
# The outer CLI passes this to the install it starts in NixOS, so the
# inner `nix run` also builds the tested revision, not main.
export ANIX_FLAKE='github:win0na/anix/__SHA__#anix'
exec bash /tmp/bootstrap.sh --yes --no-mac --no-tailscale
'@
$inner = $inner.Replace('__SHA__', $env:GITHUB_SHA)
# A Windows here-string keeps CRLF; bash rejects the CR before set -e.
$inner = $inner -replace "`r`n", "`n" -replace "`r", "`n"
$encoded = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($inner))
# --yes takes every default, so the console needs no prompt answers.
wsl -d Ubuntu -u anix --exec bash -lc "echo $encoded | base64 -d > /tmp/anix-step.sh && exec bash /tmp/anix-step.sh"
if ($LASTEXITCODE -ne 0) { throw "the console install failed with $LASTEXITCODE" }
