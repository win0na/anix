#!/usr/bin/env bats
# anix interop: elevated, not elevated, and interop off.

setup() {
  load lib
  e2e_setup
}

@test "elevated interop exits 0" {
  run "$ANIX_CLI" interop
  [ "$status" -eq 0 ]
  [[ $output == *"enabled and elevated"* ]]
}

@test "not elevated exits 3 and names gsudo" {
  run env ANIX_E2E_ADMIN=False "$ANIX_CLI" interop
  [ "$status" -eq 3 ]
  [[ $output == *"not elevated"* ]]
  [[ $output == *"gsudo cache on"* ]]
}

@test "not elevated --fix names gsudo" {
  run env -u SSH_CONNECTION -u SSH_TTY ANIX_E2E_ADMIN=False "$ANIX_CLI" interop --fix
  [ "$status" -eq 3 ]
  [[ $output == *"winget install gerardog.gsudo"* ]]
}

@test "interop off exits 1 and names the wslconfig block" {
  run env PATH=/usr/bin:/bin "$ANIX_CLI" interop
  [ "$status" -eq 1 ]
  # Status 1 means the lookup failed: interop off, or on but powershell.exe
  # unreachable through PATH and /mnt. Every branch names powershell.exe and
  # prints the [interop] fix block.
  [[ $output == *"powershell.exe"* ]]
  [[ $output == *"[interop]"* ]]
}

@test "doctor reports interop on WSL" {
  run "$ANIX_CLI" doctor --json
  [[ $output == *'"id": "interop"'* ]]
}
