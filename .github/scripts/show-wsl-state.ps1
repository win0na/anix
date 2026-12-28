Get-PSDrive -Name C,D -ErrorAction SilentlyContinue | Format-Table Name,Used,Free
wsl -d NixOS -u root --exec bash -lc 'df -h / /nix/store /tmp; free -h; dmesg | tail -60; du -sh /nix/store 2>/dev/null'
