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

@test "migrate --dry-run prints the Ubuntu export plan" {
  if [[ -e /etc/NIXOS ]]; then
    skip "the export plan runs on Ubuntu WSL, not NixOS"
  fi
  run ./install.sh --migrate --dry-run --yes
  [ "$status" -eq 0 ]
  echo "$output" | grep -q "would export Ubuntu, import the image, transfer the checkout"
}

@test "migrate outside Ubuntu WSL warns and continues" {
  if [[ ! -e /etc/NIXOS ]] || ! grep -qi microsoft /proc/version 2>/dev/null; then
    skip "the warning runs on NixOS-WSL, not Ubuntu"
  fi
  run ./install.sh --migrate --dry-run --yes
  [ "$status" -eq 0 ]
  echo "$output" | grep -q -- "--migrate only applies to Ubuntu WSL"
  echo "$output" | grep -q "would run sudo nixos-rebuild switch"
}
