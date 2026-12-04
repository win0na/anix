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

@test "a fresh install --yes --no-tailscale completes" {
  rm -rf local
  run "$ANIX_CLI" install --yes --no-tailscale
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  [ -f local/host.toml ]
  grep -q '^tailscale = false$' local/host.toml
  grep -q '^rex = false$' local/host.toml
  assert_file "$ANIX_E2E_SYSTEM/switch.ok"
}

@test "tailscale enable sends the key to the Windows action" {
  seed_wslconfig
  run "$ANIX_CLI" tailscale enable --yes
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "host Tailscale is up as anix"
  log="$ANIX_E2E_WIN_ROOT/Users/e2e/AppData/Local/Temp/anix/anix-install.log"
  assert_file "$log"
  grep -q 'Tailscale auth-key-file=' "$log"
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
