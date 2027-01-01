#!/usr/bin/env bats
# The plain-Linux refusal in installer/bootstrap.sh. Every other case inherits
# ANIX_E2E_SOURCE, the escape installer/bootstrap.sh honours for the stub job, so only an
# explicit `env -u` reaches the gate. A real WSL or NixOS host passes the gate
# for the opposite reason, so these cases skip there.

setup() {
  load lib
  e2e_setup
}

skip_unless_plain_linux() {
  if [[ -e /etc/NIXOS ]]; then
    skip "a NixOS host is a supported target, not plain Linux"
  fi
  # Mirror installer/bootstrap.sh's is_wsl: a Microsoft kernel marker, or a vsock with the
  # interop handler. A Hyper-V VM has /dev/vsock and no interop, so it stays
  # plain Linux and runs the case.
  if grep -qi microsoft /proc/version 2>/dev/null ||
    [[ -e /dev/vsock && -e /proc/sys/fs/binfmt_misc/WSLInterop ]]; then
    skip "a WSL host is a supported target, not plain Linux"
  fi
}

@test "a plain Linux host gets a dry-run plan and exit 0" {
  skip_unless_plain_linux
  run env -u ANIX_E2E_SOURCE ./installer/bootstrap.sh --dry-run
  [ "$status" -eq 0 ]
  [[ $output == *"would require WSL2, NixOS, or macOS"* ]]
}

@test "a plain Linux install is refused with exit 1" {
  skip_unless_plain_linux
  run env -u ANIX_E2E_SOURCE ./installer/bootstrap.sh
  [ "$status" -eq 1 ]
  [[ $output == *"run this on WSL2, NixOS, or macOS"* ]]
}

@test "the CLI refuses a plain Linux host with exit 1" {
  skip_unless_plain_linux
  run env -u ANIX_E2E_SOURCE "$ANIX_CLI" install --dry-run
  [ "$status" -eq 1 ]
  [[ $output == *"run this on WSL2, NixOS, or macOS"* ]]
}
