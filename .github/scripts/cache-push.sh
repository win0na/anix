#!/usr/bin/env bash
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)

path_file=${1:?usage: cache-push.sh <out-path-file>}
cache=${CACHIX_CACHE:?CACHIX_CACHE is required}

# Cachix's own installer has no x86_64-darwin binary and falls back to
# nixpkgs unstable, which dropped Intel Macs. Take the CLI from the
# 26.05 branch the Intel host pins.
nix shell --inputs-from "$root" nixpkgs-2605#cachix -c \
  cachix push "$cache" "$(cat "$path_file")"
