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
