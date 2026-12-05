#!/usr/bin/env bats

setup() {
  load lib
  e2e_setup
}

@test "anix version prints the crate version" {
  run "$ANIX_CLI" version
  [ "$status" -eq 0 ]
  [ "$output" = "anix 0.1.0" ]
}

@test "doctor reports the checkout and the local config" {
  run "$ANIX_CLI" doctor --json
  [ "$status" -eq 0 ]
  echo "$output" | grep -q '"host": "anix"'
  echo "$output" | grep -q 'local/anix.toml'
  echo "$output" | grep -q '"ok": true'
}

@test "a fresh dry run seeds both host flags" {
  rm -rf local
  run "$ANIX_CLI" install --dry-run --yes
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "tailscale = true, rex = true"
}

@test "an existing checkout without host.toml stays off" {
  run "$ANIX_CLI" install --dry-run --yes
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "tailscale = false, rex = false"
}

@test "install --dry-run plans a recovery key when the host recipient cannot be read" {
  rm -f local/.sops.yaml
  export ANIX_HOST_KEY_PUB=$BATS_TEST_TMPDIR/missing-host.pub
  run "$ANIX_CLI" install --dry-run --yes
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "would generate an offline recovery key"
  [[ $output != *"recovery recipient: present"* ]] || {
    echo "$output"
    return 1
  }
}

@test "--no-tailscale clears both flags on a fresh dry run" {
  rm -rf local
  run "$ANIX_CLI" install --dry-run --yes --no-tailscale
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "tailscale = false, rex = false"
}

@test "rex status reports the disabled host flags" {
  run "$ANIX_CLI" rex status
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "Rex: disabled in local/host.toml"
}

@test "rex status reports a healthy builtin node" {
  printf 'tailscale = true\nrex = true\n' >local/host.toml
  export ANIX_REX_BIN=$ANIX_E2E_STUBS/rex
  run "$ANIX_CLI" rex status
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "Rex: healthy"
  assert_contains "$output" "anix-rex.tailnet.ts.net"
}

@test "rex status --json without a checkout still prints JSON" {
  run bash -c 'cd "$1" && "$2" rex status --json' _ "$BATS_TEST_TMPDIR" "$ANIX_CLI"
  [ "$status" -eq 3 ] || { echo "$output"; return 1; }
  assert_contains "$output" '"error": "no anix checkout"'
}

@test "tailscale status --json without a checkout still prints JSON" {
  run bash -c 'cd "$1" && "$2" tailscale status --json' _ "$BATS_TEST_TMPDIR" "$ANIX_CLI"
  [ "$status" -eq 3 ] || { echo "$output"; return 1; }
  assert_contains "$output" '"error": "no anix checkout"'
}

@test "rex status --json reports a missing binary as JSON" {
  printf 'tailscale = true\nrex = true\n' >local/host.toml
  ANIX_REX_BIN=/no/such/rex run "$ANIX_CLI" rex status --json
  [ "$status" -eq 3 ] || { echo "$output"; return 1; }
  assert_contains "$output" '"configured": false'
  assert_contains "$output" '"exit_code": 3'
  assert_contains "$output" '"error"'
}

@test "tailscale status --json reports an unparsable binary as JSON" {
  printf 'tailscale = true\nrex = false\n' >local/host.toml
  mkdir -p "$BATS_TEST_TMPDIR/bin"
  printf '#!/bin/sh\necho not-json\n' >"$BATS_TEST_TMPDIR/bin/tailscale"
  chmod +x "$BATS_TEST_TMPDIR/bin/tailscale"
  PATH="$BATS_TEST_TMPDIR/bin:$PATH" run "$ANIX_CLI" tailscale status --json
  [ "$status" -eq 1 ] || { echo "$output"; return 1; }
  assert_contains "$output" '"configured": false'
  assert_contains "$output" '"exit_code": 1'
  assert_contains "$output" '"error"'
}

@test "tailscale status reports the disabled host flags" {
  run "$ANIX_CLI" tailscale status
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "host Tailscale: disabled in local/host.toml"
}

seed_wslconfig() {
  mkdir -p "$ANIX_E2E_WIN_ROOT/Users/e2e"
  printf '[wsl2]\nnetworkingMode=nat\ndnsTunneling=true\n' \
    >"$ANIX_E2E_WIN_ROOT/Users/e2e/.wslconfig"
}

@test "a fresh install --yes completes without a Tailscale key" {
  rm -rf local
  seed_wslconfig
  run "$ANIX_CLI" install --yes
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "the install continues without sops"
  [ -f local/host.toml ]
  grep -q '^tailscale = true$' local/host.toml
  grep -q '^rex = true$' local/host.toml
  assert_file "$ANIX_E2E_SYSTEM/switch.ok"
  [[ ! -e local/secrets/secrets.yaml ]]
}

@test "a zero-byte secrets file is treated as missing" {
  rm -rf local
  seed_wslconfig
  mkdir -p local/secrets
  : >local/secrets/secrets.yaml
  run "$ANIX_CLI" install --yes
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  [[ ! -e local/secrets/secrets.yaml ]]
  grep -q '^tailscale = true$' local/host.toml
  grep -q '^rex = true$' local/host.toml
}

@test "a fresh install --yes stores a staged Tailscale key" {
  rm -rf local
  seed_wslconfig
  keyfile=$BATS_TEST_TMPDIR/tailscale.key
  printf 'tskey-e2e-test-key\n' >"$keyfile"
  ANIX_TAILSCALE_KEY_FILE=$keyfile run "$ANIX_CLI" install --yes
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  [ -f local/secrets/secrets.yaml ]
  grep -q '^tailscale = true$' local/host.toml
  value=$(SOPS_AGE_KEY_FILE="$HOME/.config/sops/age/keys.txt" \
    sops decrypt --extract '["tailscale-authkey"]' local/secrets/secrets.yaml)
  [ "$value" = "tskey-e2e-test-key" ]
}

@test "a fresh install --yes --no-tailscale completes" {
  rm -rf local
  run "$ANIX_CLI" install --yes --no-tailscale
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  [ -f local/host.toml ]
  grep -q '^tailscale = false$' local/host.toml
  grep -q '^rex = false$' local/host.toml
  assert_file "$ANIX_E2E_SYSTEM/switch.ok"
}

@test "tailscale key creates the secrets file and adds the host recipient" {
  seed_wslconfig
  rm -f local/secrets/secrets.yaml
  printf 'tailscale = true\nrex = true\n' >local/host.toml
  export ANIX_E2E_REQUIRE_HOST_RECIPIENT=1
  run bash -c 'printf "%s\n" tskey-test-1234567890 | "$1" tailscale key' _ "$ANIX_CLI"
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  [ -s local/secrets/secrets.yaml ]
  grep -q 'anix: &anix' local/.sops.yaml
  grep -q '\*anix' local/.sops.yaml
  assert_file "$ANIX_E2E_SYSTEM/switch.ok"
  log="$ANIX_E2E_WIN_ROOT/Users/e2e/AppData/Local/Temp/anix/anix-install.log"
  assert_file "$log"
  grep -q 'Tailscale auth-key-file=.*prefix=tskey-' "$log"
  ! grep -q 'missing=1' "$log"
}

@test "tailscale key checks the WSL checkpoint before storing the key" {
  rm -f "$ANIX_E2E_WIN_ROOT/Users/e2e/.wslconfig"
  printf 'tailscale = true\nrex = true\n' >local/host.toml
  before=$(sha256sum local/secrets/secrets.yaml)
  run bash -c 'printf "%s\n" tskey-test-1234567890 | "$1" tailscale key' _ "$ANIX_CLI"
  [ "$status" -eq 3 ] || { echo "$output"; return 1; }
  assert_contains "$output" "wsl --shutdown"
  [ "$(sha256sum local/secrets/secrets.yaml)" = "$before" ]
  [[ ! -e "$ANIX_E2E_SYSTEM/switch.ok" ]]
}

@test "rex disable writes the flag off without a switch" {
  printf 'tailscale = true\nrex = true\n' >local/host.toml
  run "$ANIX_CLI" rex disable
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  grep -q '^rex = false$' local/host.toml
  [[ ! -e "$ANIX_E2E_SYSTEM/switch.ok" ]]
}

@test "tailscale enable renames Windows before the switch and sends the key" {
  seed_wslconfig
  export ANIX_E2E_REQUIRE_WINDOWS_BEFORE_SWITCH=1
  run "$ANIX_CLI" tailscale enable --yes
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "host Tailscale is up as anix"
  assert_file "$ANIX_E2E_WIN_ROOT/windows-action.ok"
  log="$ANIX_E2E_WIN_ROOT/Users/e2e/AppData/Local/Temp/anix/anix-install.log"
  assert_file "$log"
  grep -q 'Tailscale auth-key-file=' "$log"
  grep -q 'prefix=tskey-' "$log"
  ! grep -q 'missing=1' "$log"
}

@test "tailscale enable accepts a node that is running despite a failed up" {
  seed_wslconfig
  printf 'tailscale = true\nrex = false\n' >local/host.toml
  export ANIX_E2E_TAILSCALE=needs-login
  export ANIX_E2E_TAILSCALE_UP_FAIL=1 ANIX_E2E_TAILSCALE_UP_STATE=running
  export ANIX_E2E_TAILSCALE_STATE=$fx/tailscale.state
  run "$ANIX_CLI" tailscale enable --yes
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "host Tailscale is up as anix"
}

@test "tailscale enable reports a failed up when the node stays logged out" {
  seed_wslconfig
  printf 'tailscale = true\nrex = false\n' >local/host.toml
  export ANIX_E2E_TAILSCALE=needs-login ANIX_E2E_TAILSCALE_UP_FAIL=1
  run "$ANIX_CLI" tailscale enable --yes
  [ "$status" -eq 3 ] || { echo "$output"; return 1; }
  assert_contains "$output" "tailscale up failed"
}

@test "tailscale enable checks a missing stored key before the switch" {
  seed_wslconfig
  e2e_set_secret '["tailscale-authkey"]' ""
  run "$ANIX_CLI" tailscale enable --yes
  [ "$status" -ne 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "tailscale-authkey is missing"
  [[ ! -e "$ANIX_E2E_SYSTEM/switch.ok" ]]
  [[ ! -e local/host.toml ]] || grep -q '^tailscale = false$' local/host.toml
}

@test "tailscale status reports a needs-login node as an action" {
  printf 'tailscale = true\nrex = false\n' >local/host.toml
  export ANIX_E2E_TAILSCALE=needs-login
  run "$ANIX_CLI" tailscale status
  [ "$status" -eq 3 ] || { echo "$output"; return 1; }
  assert_contains "$output" "NeedsLogin"
  assert_contains "$output" "anix tailscale enable"
}

@test "tailscale status rejects a DNS-collided host name" {
  printf 'tailscale = true\nrex = false\n' >local/host.toml
  export ANIX_E2E_TAILSCALE=collision
  run "$ANIX_CLI" tailscale status
  [ "$status" -eq 3 ] || { echo "$output"; return 1; }
  assert_contains "$output" "expected anix"
  assert_contains "$output" "anix-1.tailnet.ts.net"
}

@test "rex endpoint asks the human to enable Rex" {
  run "$ANIX_CLI" rex endpoint
  [ "$status" -eq 3 ] || { echo "$output"; return 1; }
  assert_contains "$output" "Rex: disabled in local/host.toml"
}

@test "doctor fails on a broken local config" {
  printf 'anix = 3\n' >local/anix.toml
  run "$ANIX_CLI" doctor --json
  [ "$status" -eq 1 ]
  echo "$output" | grep -q 'invalid'
}

@test "rebuild renames Windows before the Linux switch" {
  seed_wslconfig
  printf 'tailscale = true\nrex = false\n' >local/host.toml
  export ANIX_E2E_REQUIRE_WINDOWS_BEFORE_SWITCH=1
  run "$ANIX_CLI" rebuild
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_file "$ANIX_E2E_WIN_ROOT/windows-action.ok"
  attempts=$ANIX_E2E_WIN_ROOT/windows-action.attempts
  assert_file "$attempts"
  [ "$(cat "$attempts")" = "1" ]
  assert_file "$ANIX_E2E_SYSTEM/switch.ok"
  log="$ANIX_E2E_WIN_ROOT/Users/e2e/AppData/Local/Temp/anix/anix-install.log"
  assert_file "$log"
  [ "$(grep -c 'Tailscale attempt=1 post=0' "$log")" = "1" ]
}

@test "rebuild retries a failed Windows action after the switch" {
  seed_wslconfig
  printf 'tailscale = true\nrex = false\n' >local/host.toml
  export ANIX_E2E_WINDOWS_FAIL_FIRST=1
  run "$ANIX_CLI" rebuild
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  attempts=$ANIX_E2E_WIN_ROOT/windows-action.attempts
  assert_file "$attempts"
  [ "$(cat "$attempts")" = "2" ]
  assert_file "$ANIX_E2E_WIN_ROOT/windows-action.ok"
  assert_file "$ANIX_E2E_SYSTEM/switch.ok"
  log="$ANIX_E2E_WIN_ROOT/Users/e2e/AppData/Local/Temp/anix/anix-install.log"
  grep -q 'Tailscale attempt=1 post=0' "$log"
  grep -q 'Tailscale attempt=2 post=1' "$log"
}

@test "rebuild repairs a collided host name after the switch" {
  seed_wslconfig
  printf 'tailscale = true\nrex = false\n' >local/host.toml
  export ANIX_E2E_TAILSCALE=collision
  export ANIX_E2E_TAILSCALE_STATE=$fx/tailscale.state
  run "$ANIX_CLI" rebuild
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_file "$fx/tailscale.state.set"
  grep -qxF -- 'set --hostname=anix --accept-dns=true --accept-routes=false' \
    "$fx/tailscale.state.set"
  assert_contains "$output" "host Tailscale is up as anix"
}

@test "rebuild polls a starting host node before the repair" {
  seed_wslconfig
  printf 'tailscale = true\nrex = false\n' >local/host.toml
  export ANIX_E2E_TAILSCALE=starting
  export ANIX_E2E_TAILSCALE_STATE=$fx/tailscale.state
  export ANIX_E2E_TAILSCALE_COUNTER=$fx/tailscale.starting
  run "$ANIX_CLI" rebuild
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  # The first status is Starting; the repair must poll once more and see the
  # collision, otherwise it would skip the rename the old bug missed.
  assert_file "$ANIX_E2E_TAILSCALE_COUNTER"
  [ "$(cat "$ANIX_E2E_TAILSCALE_COUNTER")" = "2" ]
  assert_file "$fx/tailscale.state.set"
  grep -qxF -- 'set --hostname=anix --accept-dns=true --accept-routes=false' \
    "$fx/tailscale.state.set"
  assert_contains "$output" "host Tailscale is up as anix"
}

@test "rebuild --dry-run --update prints the update and the switch" {
  run "$ANIX_CLI" rebuild --dry-run --update
  [ "$status" -eq 0 ]
  echo "$output" | grep -q 'would run nix flake update --flake'
  echo "$output" | grep -q 'nixos-rebuild switch'
}
