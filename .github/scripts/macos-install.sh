#!/usr/bin/env bash
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
cd "$root"

mkdir -p "$HOME/.config/sops/age"
nix shell --inputs-from "$root" nixpkgs-2605#age -c age-keygen -o "$HOME/.config/sops/age/keys.txt"
chmod 600 "$HOME/.config/sops/age/keys.txt"

ANIX_FLAKE="path:$root#anix" ./install.sh --dry-run --yes

# A dry run writes nothing, so a second one must be a clean rerun: the
# same exit code and no local/anix.toml, hook, or checkout change. A
# configured host is what proves the state-preserving rerun, and this
# job starts from a bare checkout.
ANIX_FLAKE="path:$root#anix" ./install.sh --dry-run --yes
git diff --quiet
test -z "$(git status --porcelain)"
test ! -e local/anix.toml
