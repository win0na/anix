#!/usr/bin/env bash
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
cd "$root"

nix_flags=(--extra-experimental-features 'nix-command flakes')
exec nix "${nix_flags[@]}" shell --inputs-from "$root" \
  nixpkgs#actionlint nixpkgs#shellcheck nixpkgs#zizmor nixpkgs#pinact -c \
  bash -euo pipefail -c '
    actionlint .github/workflows/*.yml
    shellcheck .github/scripts/*.sh
    zizmor .
    pinact run --fix=false --no-api
  '
