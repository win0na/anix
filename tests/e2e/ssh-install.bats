#!/usr/bin/env bats
# The install shim over a real SSH session. No pty is allocated, which is the
# case the no-tty gate exists for.

setup() {
  load lib
  e2e_setup
}

@test "install --fresh imports NixOS without exporting Ubuntu" {
  # scripts/install only takes the Ubuntu path when /etc/NIXOS is absent; on a
  # NixOS-WSL host the install imports NixOS instead and writes no distro home.
  if [[ -e /etc/NIXOS ]]; then
    skip "the fresh path runs on Ubuntu WSL, not NixOS"
  fi
  run ./scripts/install --yes
  [ "$status" -eq 0 ]
  echo "$output" | grep -q "no Ubuntu export"

  assert_file "$(e2e_distro_home NixOS)/.config/anix/local/anix.toml"
  assert_file "$(e2e_distro_home NixOS)/.ssh/authorized_keys"
  [ ! -e "$(e2e_distro_home NixOS)/src/proj-one" ]
  [ ! -e "$fx/win/Users/e2e/anix-ubuntu-backup.tar.age" ]
}

@test "without a tty and without --yes the config prompts stop" {
  run ./scripts/install
  [ "$status" -eq 1 ]
  echo "$output" | grep -q "no terminal for the config prompts"
  echo "$output" | grep -q "anix = $E2E_USER"
}
