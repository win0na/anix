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
  rm -f local/secrets/secrets.yaml
  printf 'tailscale = true\nrex = true\n' >local/host.toml
  run bash -c 'printf "%s\n" tskey-test-1234567890 | "$1" tailscale key' _ "$ANIX_CLI"
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  [ -s local/secrets/secrets.yaml ]
  grep -q 'anix: &anix' local/.sops.yaml
  grep -q '\*anix' local/.sops.yaml
}

@test "rex disable writes the flag off without a switch" {
  printf 'tailscale = true\nrex = true\n' >local/host.toml
  run "$ANIX_CLI" rex disable
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  grep -q '^rex = false$' local/host.toml
}

@test "tailscale enable sends the key to the Windows action" {
  seed_wslconfig
  run "$ANIX_CLI" tailscale enable --yes
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "host Tailscale is up as anix"
  log="$ANIX_E2E_WIN_ROOT/Users/e2e/AppData/Local/Temp/anix/anix-install.log"
  assert_file "$log"
  grep -q 'Tailscale auth-key-file=' "$log"
  grep -q 'prefix=tskey-' "$log"
  ! grep -q 'missing=1' "$log"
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

@test "rebuild --dry-run --update prints the update and the switch" {
  run "$ANIX_CLI" rebuild --dry-run --update
  [ "$status" -eq 0 ]
  echo "$output" | grep -q 'would run nix flake update --flake'
  echo "$output" | grep -q 'nixos-rebuild switch'
}
