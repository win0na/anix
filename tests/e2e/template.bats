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

# A local app checkout for the template's anix input. The archive holds the
# committed set only, so local/ and untracked files never reach the
# world-readable store, and no network is needed.
app_checkout() {
  app=$BATS_TEST_TMPDIR/anix
  mkdir -p "$app"
  if git -C "$ANIX_E2E_SOURCE" rev-parse --git-dir >/dev/null 2>&1; then
    git -C "$ANIX_E2E_SOURCE" archive HEAD | tar -x -C "$app"
  else
    tar -C "$ANIX_E2E_SOURCE" --exclude=.git --exclude=./local --exclude=./target \
      -cf - . | tar -xf - -C "$app"
  fi
  printf '%s\n' "$app"
}

nix_eval() {
  nix --extra-experimental-features 'nix-command flakes' eval --json \
    --override-input anix "path:$app" "path:$repo$1" --apply "$2"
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

@test "the template flake declares a configuration for every host" {
  app=$(app_checkout)
  run nix_eval '#nixosConfigurations' builtins.attrNames
  [ "$status" -eq 0 ]
  for host in atemplate-nixos atemplate-wsl; do
    assert_contains "$output" "\"$host\""
  done
  run nix_eval '#darwinConfigurations' builtins.attrNames
  [ "$status" -eq 0 ]
  assert_contains "$output" '"atemplate-darwin"'
  run nix_eval '#packages.aarch64-linux' builtins.attrNames
  [ "$status" -eq 0 ]
  assert_contains "$output" '"atemplate-ios-ios-userland"'
}

@test "the template check script passes" {
  app=$(app_checkout)
  run ./scripts/check.sh --override-input anix "path:$app"
  [ "$status" -eq 0 ]
}
