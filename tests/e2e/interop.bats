#!/usr/bin/env bats
# anix interop: elevated, not elevated, and interop off.

setup() {
  load lib
  e2e_setup
}

# The stub powershell.exe/gsudo.exe sit first on PATH, but a test that clears
# PATH or finds nothing on it makes interop.rs look through /mnt at the real
# Windows install. On a WSL host that would drive the developer's machine.
has_real_powershell() {
  compgen -G '/mnt/*/Windows/System32/WindowsPowerShell/v1.0/powershell.exe' >/dev/null
}

has_real_gsudo() {
  [[ -n $(find /mnt -maxdepth 6 -path '*/Program Files/gsudo/Current/gsudo.exe' -print -quit 2>/dev/null) ]]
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
  [[ $output == *"gsudo wsl -d"* ]]
}

@test "not elevated --fix names gsudo" {
  if has_real_gsudo; then
    skip "a real gsudo.exe is reachable through /mnt, so --fix could run it"
  fi
  run env -u SSH_CONNECTION -u SSH_TTY ANIX_E2E_ADMIN=False "$ANIX_CLI" interop --fix
  [ "$status" -eq 3 ]
  [[ $output == *"winget install gerardog.gsudo"* ]]
}

@test "interop off exits 1 and names the wslconfig block" {
  if has_real_powershell; then
    skip "a real powershell.exe is reachable through /mnt, so the cleared PATH still finds it"
  fi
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
