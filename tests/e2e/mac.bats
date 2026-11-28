#!/usr/bin/env bats
# shellcheck disable=SC2030,SC2031  # bats runs each @test in its own subshell

setup() {
  load lib
  e2e_setup
  state=$ANIX_E2E_MAC_SYSTEM/anix-e2e
}

teardown() {
  cd /
}

# fx comes from e2e_setup in lib.bash.
# shellcheck disable=SC2154
mac() {
  "$fx/repo/scripts/bootstrap-mac-remote" --no-first-switch "$@"
}

@test "filevault off is skipped and the prep still runs" {
  export ANIX_E2E_FILEVAULT=off
  run mac --yes
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "FileVault is already off"
  [[ ! -e $state/fdesetup.log ]]
  assert_file "$state/pmset.log"
  assert_file "$state/launchctl.log"
}

@test "--yes alone does not disable filevault" {
  export ANIX_E2E_FILEVAULT=on
  run mac --yes
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "FileVault stays on"
  [[ ! -e $state/fdesetup.log ]]
}

@test "--disable-filevault decrypts and waits for Off" {
  export ANIX_E2E_FILEVAULT=on
  run mac --yes --disable-filevault
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_file "$state/fdesetup.log"
  assert_contains "$output" "FileVault decryption finished"
  [ "$(cat "$state/filevault")" = off ]
}

@test "a rerun while decrypting skips consent" {
  export ANIX_E2E_FILEVAULT=decrypting
  run mac --yes
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "decryption is already running"
  [[ ! -e $state/fdesetup.log ]]
  [ "$(cat "$state/filevault")" = off ]
}

@test "fdesetup exit 1 is already off, not a failure" {
  export ANIX_E2E_FILEVAULT=on ANIX_E2E_FDESETUP_EXIT=1
  run mac --yes --disable-filevault
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "already off or busy"
  [ "$(cat "$state/filevault")" = off ]
}

@test "fdesetup exit 2 is busy, not a failure" {
  export ANIX_E2E_FILEVAULT=on ANIX_E2E_FDESETUP_EXIT=2
  run mac --yes --disable-filevault
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "already off or busy"
  [ "$(cat "$state/filevault")" = off ]
}

@test "an empty mac-login-password dies with the sops setter" {
  e2e_set_secret '["mac-login-password"]' ''
  run mac --yes
  [ "$status" -ne 0 ]
  assert_contains "$output" "mac-login-password is empty"
  assert_contains "$output" "sops set --value-stdin secrets/secrets.yaml"
}

@test "an empty secret prompts without --yes and stores the password" {
  e2e_set_secret '["mac-login-password"]' ''
  run bash -c 'printf "%s\n\n" macpass | "$1" --no-first-switch' _ \
    "$fx/repo/scripts/bootstrap-mac-remote"
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "Storing mac-login-password in sops"
  [ "$(SOPS_AGE_KEY_FILE="$HOME/.config/sops/age/keys.txt" \
    sops decrypt --extract '["mac-login-password"]' "$fx/repo/secrets/secrets.yaml")" = macpass ]
}

@test "console uid 0 reboots only after verified auto-login" {
  export ANIX_E2E_CONSOLE_UID=0
  export ANIX_E2E_CONSOLE_UID_AFTER_REBOOT=$ANIX_E2E_MAC_UID
  run mac --yes
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "auto-login verified"
  assert_file "$state/key-before-reboot"
  assert_file "$state/rebooted"
}

@test "a failed auto-login check does not reboot" {
  export ANIX_E2E_CONSOLE_UID=0
  export ANIX_E2E_SECURE_TOKEN=disabled
  run mac --yes
  [ "$status" -ne 0 ]
  assert_contains "$output" "auto-login verification failed"
  assert_contains "$output" "Do not reboot"
  [[ ! -e $state/shutdown.log ]]
}

@test "another console user is a stop" {
  export ANIX_E2E_CONSOLE_UID=4242
  run mac --yes
  [ "$status" -ne 0 ]
  assert_contains "$output" "is logged in at the console"
  [[ ! -e $state/shutdown.log ]]
}

@test "pmset disablesleep failure warns and continues" {
  export ANIX_E2E_PMSET_NO_DISABLESLEEP=1
  run mac --yes
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "pmset rejected disablesleep"
  grep -q 'sleep 0' "$state/pmset.log"
}

@test "a refused SSH password points at the sops secret" {
  export ANIX_E2E_SSH_AUTH_FAIL=1
  run mac --yes
  [ "$status" -ne 0 ]
  assert_contains "$output" "mac-login-password was refused"
  assert_contains "$output" "sops set --value-stdin secrets/secrets.yaml"
  assert_contains "$output" 'SOPS_AGE_KEY_FILE="$HOME/.config/sops/age/keys.txt"'
  [[ $output != *"Remote Login"* ]]
}

@test "screen sharing is on before the Command Line Tools check" {
  export ANIX_E2E_NO_CLT=1
  run mac --yes
  [ "$status" -ne 0 ]
  assert_contains "$output" "Command Line Tools are missing"
  assert_contains "$output" "Connect through Screen Sharing"
  assert_file "$state/launchctl.log"
  assert_file "$state/pmset.log"
  [[ ${output%%Command Line Tools are missing*} == *"Screen Sharing is reachable"* ]]
}

@test "fdesetup leaving FileVault on stops before the long wait" {
  export ANIX_E2E_FILEVAULT=on ANIX_E2E_FDESETUP_LEAVE_ON=1
  run mac --yes --disable-filevault
  [ "$status" -ne 0 ]
  assert_contains "$output" "could not start FileVault decryption"
  assert_contains "$output" "sudo fdesetup disable"
  assert_contains "$output" "Screen Sharing"
  assert_file "$state/fdesetup.log"
  [[ $output != *"Waiting for FileVault decryption"* ]]
  [[ $output != *"decryption still running"* ]]
}

@test "prepare re-asks for an empty mac-login-password" {
  e2e_set_secret '["mac-login-password"]' ''
  run bash -c 'printf "%s\n" newpass | "$1" --prepare' _ "$fx/repo/scripts/bootstrap"
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  [ "$(SOPS_AGE_KEY_FILE="$HOME/.config/sops/age/keys.txt" \
    sops decrypt --extract '["mac-login-password"]' "$fx/repo/secrets/secrets.yaml")" = newpass ]
}

@test "install and the Windows helper forward the Mac host" {
  grep -qF -- '--mac-host) [[ $# -ge 2 ]] || usage_error "--mac-host needs a host"' \
    "$fx/repo/scripts/install"
  grep -qF 'provision_args=(--anix-user "$anix_user" --mac-user "$mac_user" --mac-host "$mac_host")' \
    "$fx/repo/scripts/install"
  grep -qF '$MacHostQuoted' "$fx/repo/scripts/bootstrap-windows.ps1"
  grep -qF 'bootstrap-mac-remote $macArgs' "$fx/repo/scripts/bootstrap-windows.ps1"
}
