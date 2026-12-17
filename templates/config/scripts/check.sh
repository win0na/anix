#!/usr/bin/env bash
# Validate this config repository: evaluate the flake, validate the inventory
# with the pinned CLI, and require a flake output for every inventory host.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

nix_flags=(--extra-experimental-features "nix-command flakes")
# Extra arguments go to every nix call. Pass --override-input anix path:<app>
# to evaluate a local app checkout, for example in CI or offline.
nix() { command nix "${nix_flags[@]}" "$@"; }

# Evaluate every configuration and package without building a kernel.
nix flake check --no-build "$@"

# The inventory schema and registry rules come from the pinned app.
nix run .#anix "$@" -- ios config validate --config-dir .

# Every non-windows host must have a NixOS or Darwin configuration.
wanted=$(nix eval --raw .#inventory "$@" --apply \
  'i: builtins.concatStringsSep " " (map (h: h.name) (builtins.filter (h: h.class != "windows") i.hosts))')
have=$(
  nix eval --raw .#nixosConfigurations "$@" --apply 'c: builtins.concatStringsSep " " (builtins.attrNames c)'
  printf ' '
  nix eval --raw .#darwinConfigurations "$@" --apply 'c: builtins.concatStringsSep " " (builtins.attrNames c)'
)
for host in $wanted; do
  if [[ " $have " != *" $host "* ]]; then
    echo "check: host $host has no flake output" >&2
    exit 1
  fi
done

echo "check: ok"
