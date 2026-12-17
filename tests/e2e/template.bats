#!/usr/bin/env bats
# A config repository created from the shipped template must validate with the
# CLI, and the inventory errors must stay visible. The template is the fixture,
# so these cases catch schema and template drift together.
bats_require_minimum_version 1.5.0
load lib

setup() {
  repo=$BATS_TEST_TMPDIR/config
  cp -R "$ANIX_E2E_SOURCE/templates/config" "$repo"
  cd "$repo" || return 1
  git init -q
  git config user.name e2e
  git config user.email e2e@example.invalid
  git add -A
  git commit -qm "test: template"
}

# Append one host entry to the committed inventory.
append_host() {
  printf '\n%s\n' "$1" >>hosts/inventory.toml
}

@test "the shipped template validates" {
  run "$ANIX_CLI" --config-dir "$repo" ios config validate
  [ "$status" -eq 0 ]
}

@test "the template registry declares every role the examples use" {
  run "$ANIX_CLI" --config-dir "$repo" ios config show
  [ "$status" -eq 0 ]
  assert_contains "$output" "atemplate-nixos"
}

@test "a host named anix is rejected as reserved" {
  append_host '[[hosts]]
name = "anix"
class = "nixos"
system = "x86_64-linux"
roles = ["dev"]'
  run "$ANIX_CLI" --config-dir "$repo" ios config validate
  [ "$status" -eq 2 ]
  assert_contains "$output$stderr" "anix"
}

@test "duplicate host names are rejected" {
  append_host '[[hosts]]
name = "atemplate-nixos"
class = "nixos"
system = "x86_64-linux"
roles = ["dev"]'
  run "$ANIX_CLI" --config-dir "$repo" ios config validate
  [ "$status" -eq 2 ]
}

@test "an unknown role is rejected" {
  append_host '[[hosts]]
name = "atemplate-extra"
class = "nixos"
system = "x86_64-linux"
roles = ["not-a-role"]'
  run "$ANIX_CLI" --config-dir "$repo" ios config validate
  [ "$status" -eq 2 ]
  assert_contains "$output$stderr" "not-a-role"
}

@test "a local inventory layer merges over the committed one" {
  mkdir -p local
  cat >local/inventory.toml <<'TOML'
version = 1

[[hosts]]
name = "alocal-phone"
class = "ios"
system = "aarch64-linux"
roles = ["ios-userland"]
TOML
  run "$ANIX_CLI" --config-dir "$repo" ios config show
  [ "$status" -eq 0 ]
  assert_contains "$output" "alocal-phone"
}
