#!/usr/bin/env bash
# Resolve the test tools, then run the install E2E with bats. ANIX_CLI can
# point at an existing anix binary for a fast manual run against a debug build;
# the fast gate itself only runs unit tests.
set -euo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
export ANIX_E2E_SOURCE=$root

nix_flags=(--extra-experimental-features 'nix-command flakes')
mapfile -t store < <(nix "${nix_flags[@]}" build --no-link --print-out-paths \
  --inputs-from "$root" nixpkgs#bats nixpkgs#sops nixpkgs#age nixpkgs#ssh-to-age)

bin=
for path in "${store[@]}"; do
  bin="${bin:+$bin:}$path/bin"
done
export ANIX_E2E_BIN=$bin
export PATH="$ANIX_E2E_BIN:$PATH"

if [[ -n ${ANIX_CLI:-} ]]; then
  [[ -f $ANIX_CLI && -x $ANIX_CLI ]] || {
    echo "ANIX_CLI is not an executable file: $ANIX_CLI" >&2
    exit 1
  }
  # e2e_setup changes directory, so make a relative value absolute first.
  ANIX_CLI="$(cd "$(dirname "$ANIX_CLI")" && pwd)/$(basename "$ANIX_CLI")"
else
  ANIX_CLI=$(nix "${nix_flags[@]}" build --no-link --print-out-paths "$root#anix")
  ANIX_CLI="$ANIX_CLI/bin/anix"
fi
export ANIX_CLI
# Make a stale exported ANIX_CLI visible in the test output.
echo "using ANIX_CLI=$ANIX_CLI" >&2

if (($#)); then
  exec bats "$@"
fi
exec bats "$root/tests/e2e"
