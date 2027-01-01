#!/usr/bin/env bash
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)

path_file=${1:?usage: cache-push.sh <out-path-file>}
cache=${CACHIX_CACHE:?CACHIX_CACHE is required}

nix shell --inputs-from "$root" nixpkgs#cachix -c \
  cachix push "$cache" "$(cat "$path_file")"
