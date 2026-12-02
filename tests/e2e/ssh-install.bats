#!/usr/bin/env bats
# The curl entry point over a real SSH session. No pty is allocated, which is
# the case the no-tty gate exists for.

setup() {
  load lib
  e2e_setup
  # Exercise this checkout through `nix run` instead of github:win0na/anix.
  export ANIX_FLAKE="path:$ANIX_E2E_SOURCE#anix"
}

@test "install imports NixOS by default without exporting Ubuntu" {
  # install.sh backs up Ubuntu only when --migrate asks for it; the default
  # fresh path imports NixOS and writes no distro home into the fixture.
  if [[ -e /etc/NIXOS ]]; then
    skip "this path runs on Ubuntu WSL, not NixOS"
  fi
  run ./install.sh --yes
  [ "$status" -eq 0 ]
  echo "$output" | grep -q "no Ubuntu export"

  assert_file "$(e2e_distro_home NixOS)/.config/anix/local/anix.toml"
  assert_file "$(e2e_distro_home NixOS)/.ssh/authorized_keys"
  [ ! -e "$(e2e_distro_home NixOS)/src/proj-one" ]
  [ ! -e "$fx/win/Users/e2e/anix-ubuntu-backup.tar.age" ]
}

@test "without a tty and without --yes the config prompts stop" {
  run ./install.sh
  [ "$status" -eq 1 ]
  echo "$output" | grep -q "no terminal for the config prompts"
  echo "$output" | grep -q "anix = $E2E_USER"
}
