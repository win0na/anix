#!/usr/bin/env bats
# The Ubuntu migration boundary the fast `install` job can reach through the
# stubs: the export tar, the distro registry, and a refused disk.
#
# Not covered here: `install.ps1 -Migrate`, which exports Ubuntu from Windows
# with `wsl --export`, runs the inner install, then keeps its temporary tar
# when that install fails and deletes it on success.
# PowerShell and a real WSL registry cannot run on the Linux runner, so the
# windows-migrate job asserts the tar is gone after a successful migration;
# these cases cover what the CLI itself can reach.

setup() {
  load lib
  e2e_setup
  # Same fixture checkout as ssh-install.bats: the install writes local/ and
  # the git hooks into the flake it names.
  export ANIX_FLAKE="path:$(e2e_repo)#anix"
}

@test "migrate --yes encrypts the supplied export tar and imports NixOS" {
  if [[ -e /etc/NIXOS ]]; then
    skip "the CLI migration runs on Ubuntu WSL, not NixOS"
  fi
  # The PS1 exports the distro from Windows and points the inner CLI at the
  # tar; the stub's --export gives the same non-empty file on this host.
  "$ANIX_E2E_STUBS/wsl.exe" --export Ubuntu - >"$fx/ubuntu.tar"
  local source_state
  source_state=$(e2e_source_mutations)
  run env ANIX_BACKUP_TAR="$fx/ubuntu.tar" ./install.sh --migrate --yes
  [ "$status" -eq 0 ]
  assert_nonempty "$fx/win/Users/e2e/anix-ubuntu-backup.tar.age"
  assert_file "$(e2e_distro_home NixOS)/.config/anix/local/anix.toml"
  assert_file "$(e2e_distro_home NixOS)/.ssh/authorized_keys"
  # The NixOS home is a fresh import, so the first switch created the user.
  assert_file "$fx/wsl/distros/NixOS/users/$E2E_USER"
  # The CLI only reads a caller's tar; deleting it belongs to install.ps1, which
  # owns the temp export it made.
  [ -e "$fx/ubuntu.tar" ]
  [ "$(e2e_source_mutations)" = "$source_state" ]
}

@test "migrate --yes without secrets continues with both nodes in needs_login" {
  if [[ -e /etc/NIXOS ]]; then
    skip "the CLI migration runs on Ubuntu WSL, not NixOS"
  fi
  # A fresh no-key install has no local/ at all; the outer install writes the
  # config and both flags, and prepare deliberately leaves sops absent.
  # WSL networking is already prepared so the .wslconfig gate does not stop
  # this test before the migration.
  rm -rf local
  seed_wslconfig
  "$ANIX_E2E_STUBS/wsl.exe" --export Ubuntu - >"$fx/ubuntu.tar"
  run env ANIX_BACKUP_TAR="$fx/ubuntu.tar" ./install.sh --migrate --yes
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "needs_login"
  host_flags="$(e2e_distro_home NixOS)/.config/anix/local/host.toml"
  grep -q '^tailscale = true$' "$host_flags"
  grep -q '^rex = true$' "$host_flags"
  [[ ! -e "$(e2e_distro_home NixOS)/.config/anix/local/secrets/secrets.yaml" ]]
}

@test "a NixOS distro outside the anix disk is refused, not imported over" {
  if [[ -e /etc/NIXOS ]]; then
    skip "the CLI migration runs on Ubuntu WSL, not NixOS"
  fi
  mkdir -p "$fx/wsl/distros/NixOS"
  # The Lxss BasePath is the only proof of ownership; a distro on another disk
  # must stop the run before the import or the transfer.
  run env ANIX_E2E_WIN_DISTRO_PATH='C:\WSL\NixOS' ./install.sh --yes
  [ "$status" -ne 0 ]
  [[ $output == *"is not the anix disk"* ]]
  [ ! -e "$fx/wsl/distros/NixOS/home" ]
}

@test "migrate --yes without an export tar fails before touching NixOS" {
  if [[ -e /etc/NIXOS ]]; then
    skip "the CLI migration runs on Ubuntu WSL, not NixOS"
  fi
  # A running distro cannot export itself, and the test does not supply
  # ANIX_BACKUP_TAR: the run must fail instead of importing without a backup.
  run ./install.sh --migrate --yes
  [ "$status" -ne 0 ]
  [[ $output == *"ANIX_BACKUP_TAR is not set"* ]]
  [ ! -e "$fx/wsl/distros/NixOS" ]
  [ ! -e "$fx/win/Users/e2e/anix-ubuntu-backup.tar.age" ]
}
