#!/usr/bin/env bats
# The curl entry point over a real SSH session. No pty is allocated, which is
# the case the no-tty gate exists for.

setup() {
  load lib
  e2e_setup
  # Point the flake at the fixture copy, not ANIX_E2E_SOURCE: `anix install`
  # writes local/anix.toml, reads local/secrets, and sets core.hooksPath in the
  # checkout the flake names. A real install must never touch the developer's
  # own `local/`. ANIX_E2E_SOURCE stays set for installer/bootstrap.sh's plain-host escape.
  export ANIX_FLAKE="path:$(e2e_repo)#anix"
}

@test "install imports NixOS and copies projects" {
  if [[ -e /etc/NIXOS ]]; then
    skip "this path runs on Ubuntu WSL, not NixOS"
  fi
  local source_state
  source_state=$(e2e_source_mutations)
  run ./installer/bootstrap.sh --yes
  [ "$status" -eq 0 ]

  assert_file "$(e2e_distro_home NixOS)/.config/anix/local/anix.toml"
  assert_file "$(e2e_distro_home NixOS)/.ssh/authorized_keys"
  assert_file "$(e2e_distro_home NixOS)/code/src/proj-one"
  # The config, secrets, and hooks landed in the fixture, not the source tree.
  [ "$(e2e_source_mutations)" = "$source_state" ]
}

@test "without a tty and without --yes the config prompts stop" {
  run ./installer/bootstrap.sh
  [ "$status" -eq 1 ]
  echo "$output" | grep -q "no terminal for the config prompts"
  echo "$output" | grep -q "anix = $E2E_USER"
}

@test "a NixOS distro outside the anix disk is refused, not imported over" {
  if [[ -e /etc/NIXOS ]]; then
    skip "the fresh import runs on Ubuntu WSL, not NixOS"
  fi
  mkdir -p "$fx/wsl/distros/NixOS"
  # The Lxss BasePath is the only proof of ownership; a distro on another disk
  # must stop the run before the import or the project copy.
  run env ANIX_E2E_WIN_DISTRO_PATH='C:\WSL\NixOS' ./installer/bootstrap.sh --yes
  [ "$status" -ne 0 ]
  [[ $output == *"is not the anix disk"* ]]
  [ ! -e "$fx/wsl/distros/NixOS/home" ]
}
