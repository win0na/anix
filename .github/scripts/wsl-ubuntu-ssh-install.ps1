$ErrorActionPreference = 'Stop'
$sha = $env:GITHUB_SHA
# Check out the tested revision, not main: installer/bootstrap.sh and the
# `path:` flake below both read this checkout.
wsl -d Ubuntu -u anix --exec bash -lc "mkdir -p ~/.config && git init -q ~/.config/anix && git -C ~/.config/anix remote add origin https://github.com/win0na/anix.git && git -C ~/.config/anix fetch -q --depth 1 origin $sha && git -C ~/.config/anix checkout -q FETCH_HEAD"
if ($LASTEXITCODE -ne 0) { throw "git checkout $sha in the Ubuntu distro failed" }
$inner = @'
set -euo pipefail
mkdir -p /run/sshd
/usr/sbin/sshd
sleep 2
su - anix -c "cd ~/.config/anix && ssh -o StrictHostKeyChecking=no -o BatchMode=yes -i ~/.ssh/id_ed25519 localhost 'export PATH=/mnt/c/Windows/System32:/mnt/c/Windows/System32/WindowsPowerShell/v1.0:\$PATH; cd ~/.config/anix && export ANIX_FLAKE=path:\$HOME/.config/anix#anix && export WSL_DISTRO_NAME=Ubuntu; exec ./installer/bootstrap.sh --yes'"
'@
# A Windows here-string keeps CRLF; bash rejects the CR before set -e.
$inner = $inner -replace "`r`n", "`n" -replace "`r", "`n"
$encoded = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($inner))
wsl -d Ubuntu -u root --exec bash -lc "echo $encoded | base64 -d > /tmp/anix-step.sh && exec bash /tmp/anix-step.sh"
if ($LASTEXITCODE -ne 0) { throw "the SSH install failed with $LASTEXITCODE" }
