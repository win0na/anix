#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat <<'EOF'
Usage: scripts/check.sh

Validate the repository without installing anything:
  - evaluate the anix and both amac system derivations
  - when local/anix.toml exists, evaluate anix through path: and require the
    sops module whenever local/secrets/secrets.yaml exists
  - run bash -n on every file in scripts/
  - run bash -n on the E2E helper and stubs
  - run shellcheck on every scripts/ file from PATH or nixpkgs
  - run bash -n and shellcheck on install.sh
  - parse install.ps1 with pwsh
  - run the brew-shim Rust tests
  - run the anix-cli Rust tests
  - compare docs/reference.md with `anix help --markdown`
  - run the opencode-dcp-fix Node tests
  - run the OpenCode Rex plugin tests in tests/opencode
  - syntax-check and shellcheck the Intel activation fragment
  - run the apw adapter self-test through the CLI
  - run typos over the repository when typos is on PATH

Options:
  -h, --help  Show this help and exit.
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "error: unknown argument: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(git -C "$script_dir/.." rev-parse --show-toplevel 2>/dev/null || true)"
if [[ -z "$repo_root" ]]; then
  repo_root="$(cd "$script_dir/.." && pwd)"
fi

fail() {
  echo "check: $*" >&2
  exit 1
}

# A host cargo without cc (the NixOS profile, CI) cannot link; use nixpkgs then.
cargo_cli() {
  if command -v cargo >/dev/null 2>&1 && command -v cc >/dev/null 2>&1; then
    cargo "$@"
  else
    nix "${nix_flags[@]}" shell --inputs-from "$repo_root" nixpkgs#cargo nixpkgs#rustc nixpkgs#gcc -c \
      cargo "$@"
  fi
}

if ! command -v nix >/dev/null 2>&1; then
  fail "nix not found on PATH"
fi

cd "$repo_root"

tmp_dir=$(mktemp -d "${TMPDIR:-/tmp}/anix-check.XXXXXX")
trap 'rm -rf "$tmp_dir"' EXIT

nix_flags=(--extra-experimental-features "nix-command flakes")

echo "==> nix eval .#nixosConfigurations.anix"
nix "${nix_flags[@]}" eval --raw ".#nixosConfigurations.anix.config.system.build.toplevel.drvPath" >/dev/null ||
  fail "anix configuration eval failed"

for config in amac amac-intel; do
  echo "==> nix eval .#darwinConfigurations.$config"
  nix "${nix_flags[@]}" eval --raw ".#darwinConfigurations.$config.config.system.build.toplevel.drvPath" >/dev/null ||
    fail "$config configuration eval failed"
done

# The git flake cannot see local/, so the checks above never parse the sops
# module or the local users. Evaluate the same tree through path: when a local
# config exists; CI has no local/ and skips this.
if [[ -e local/anix.toml ]]; then
  echo "==> nix eval path: (local config)"
  nix "${nix_flags[@]}" eval --raw \
    "path:$repo_root#nixosConfigurations.anix.config.system.build.toplevel.drvPath" >/dev/null ||
    fail "anix configuration eval failed through path:"
  if [[ -e local/secrets/secrets.yaml ]]; then
    nix "${nix_flags[@]}" eval --json \
      "path:$repo_root#nixosConfigurations.anix.config.sops.secrets" >/dev/null ||
      fail "the secrets file exists but the sops module is not imported"
    nix "${nix_flags[@]}" eval --json \
      "path:$repo_root#darwinConfigurations.amac.config.sops.secrets" >/dev/null ||
      fail "the secrets file exists but amac does not import the sops module"
  fi
fi

echo "==> activation fragment: amac-intel"
fragment="$tmp_dir/macports-activation.sh"
# macOS ships bash 3.2, which rejects [[ -v ]]; run the fragment through nixpkgs
# bash there so the check matches what the generation script targets.
bash_syntax_check() {
  if (( BASH_VERSINFO[0] > 4 || (BASH_VERSINFO[0] == 4 && BASH_VERSINFO[1] >= 2) )); then
    bash -n "$1"
  else
    nix "${nix_flags[@]}" shell --inputs-from "$repo_root" nixpkgs#bash -c bash -n "$1"
  fi
}
printf '#!/usr/bin/env bash\n' >"$fragment"
nix "${nix_flags[@]}" eval --raw \
  ".#darwinConfigurations.amac-intel.config.system.activationScripts.postActivation.text" >>"$fragment" ||
  fail "could not evaluate the Intel activation fragment"
bash_syntax_check "$fragment" || fail "syntax error in the Intel activation fragment"
if command -v shellcheck >/dev/null 2>&1; then
  shellcheck -s bash "$fragment" || fail "shellcheck failed for the Intel activation fragment"
else
  nix "${nix_flags[@]}" shell --inputs-from "$repo_root" nixpkgs#shellcheck -c \
    shellcheck -s bash "$fragment" || fail "shellcheck failed for the Intel activation fragment"
fi

echo "==> bash -n scripts/*"
while IFS= read -r -d '' file; do
  bash -n "$file" || fail "syntax error in ${file#"$repo_root"/}"
done < <(find "$repo_root/scripts" -maxdepth 2 -type f ! -name '*.ps1' -print0)

echo "==> bash -n tests/e2e"
while IFS= read -r -d '' file; do
  bash -n "$file" || fail "syntax error in ${file#"$repo_root"/}"
done < <(find "$repo_root/tests/e2e" -type f \( -name '*.sh' -o -name '*.bash' -o -path '*/stubs/*' \) -print0)

echo "==> shellcheck home/default/rootshell/xdg-open"
if command -v shellcheck >/dev/null 2>&1; then
  shellcheck "$repo_root/home/default/rootshell/xdg-open" || fail "shellcheck failed for home/default/rootshell/xdg-open"
else
  nix "${nix_flags[@]}" shell --inputs-from "$repo_root" nixpkgs#shellcheck -c \
    shellcheck "$repo_root/home/default/rootshell/xdg-open" ||
    fail "shellcheck failed for home/default/rootshell/xdg-open"
fi

echo "==> shellcheck scripts/*"
while IFS= read -r -d '' file; do
  if command -v shellcheck >/dev/null 2>&1; then
    shellcheck "$file" || fail "shellcheck failed for ${file#"$repo_root"/}"
  else
    nix "${nix_flags[@]}" shell --inputs-from "$repo_root" nixpkgs#shellcheck -c shellcheck "$file" ||
      fail "shellcheck failed for ${file#"$repo_root"/}"
  fi
done < <(find "$repo_root/scripts" -maxdepth 2 -type f ! -name '*.ps1' -print0)

echo "==> bash -n install.sh"
bash -n "$repo_root/install.sh" || fail "syntax error in install.sh"

echo "==> shellcheck install.sh"
if command -v shellcheck >/dev/null 2>&1; then
  shellcheck "$repo_root/install.sh" || fail "shellcheck failed for install.sh"
else
  nix "${nix_flags[@]}" shell --inputs-from "$repo_root" nixpkgs#shellcheck -c \
    shellcheck "$repo_root/install.sh" || fail "shellcheck failed for install.sh"
fi

echo "==> pwsh parse install.ps1"
if command -v pwsh >/dev/null 2>&1; then
  pwsh_bin=pwsh
else
  pwsh_bin=""
fi
if [[ -n $pwsh_bin ]]; then
  "$pwsh_bin" -NoProfile -Command '$e = $null; $t = $null; [System.Management.Automation.Language.Parser]::ParseFile((Resolve-Path "install.ps1"), [ref]$t, [ref]$e) | Out-Null; if ($e) { $e | ForEach-Object { Write-Error $_ }; exit 1 }' ||
    fail "PowerShell parse failed for install.ps1"
else
  nix "${nix_flags[@]}" shell --inputs-from "$repo_root" nixpkgs#powershell -c pwsh -NoProfile -Command '$e = $null; $t = $null; [System.Management.Automation.Language.Parser]::ParseFile((Resolve-Path "install.ps1"), [ref]$t, [ref]$e) | Out-Null; if ($e) { $e | ForEach-Object { Write-Error $_ }; exit 1 }' ||
    fail "PowerShell parse failed for install.ps1"
fi

echo "==> cargo test pkgs/brew-shim"
# A host cargo without a C compiler (a NixOS profile install, for example)
# cannot link the test binary; use the nixpkgs toolchain in that case.
if command -v cargo >/dev/null 2>&1 && command -v cc >/dev/null 2>&1; then
  cargo test --quiet --manifest-path "$repo_root/pkgs/brew-shim/Cargo.toml" ||
    fail "brew-shim tests failed"
else
  nix "${nix_flags[@]}" shell --inputs-from "$repo_root" nixpkgs#cargo nixpkgs#rustc nixpkgs#gcc -c \
    cargo test --quiet --manifest-path "$repo_root/pkgs/brew-shim/Cargo.toml" ||
    fail "brew-shim tests failed"
fi

echo "==> cargo test pkgs/anix-cli"
cargo_cli test --quiet --manifest-path "$repo_root/pkgs/anix-cli/Cargo.toml" ||
  fail "anix-cli tests failed"

echo "==> docs/reference.md command block"
cargo_cli run --quiet --manifest-path "$repo_root/pkgs/anix-cli/Cargo.toml" -- help --markdown >"$tmp_dir/reference.generated" ||
  fail "anix help --markdown failed"
sed -n '/<!-- cli:start -->/,/<!-- cli:end -->/p' "$repo_root/docs/reference.md" |
  sed '1d;$d' | grep -v '^$' >"$tmp_dir/reference.embedded"
grep -v '^$' "$tmp_dir/reference.generated" >"$tmp_dir/reference.generated.trim"
diff -u "$tmp_dir/reference.embedded" "$tmp_dir/reference.generated.trim" ||
  fail "docs/reference.md drifted; replace the cli block with anix help --markdown"

echo "==> docs budgets"
while read -r doc max_lines max_words; do
  [ -n "$doc" ] || continue
  actual_lines=$(wc -l <"$repo_root/$doc")
  actual_words=$(wc -w <"$repo_root/$doc")
  (( actual_lines <= max_lines )) || fail "$doc is $actual_lines lines (limit $max_lines)"
  (( actual_words <= max_words )) || fail "$doc is $actual_words words (limit $max_words)"
done <<'EOF'
README.md 65 330
docs/install.md 65 540
docs/migration.md 60 500
docs/operate.md 95 550
docs/editor.md 75 450
docs/troubleshooting.md 110 660
docs/how-it-works.md 200 1400
docs/rex.md 150 1000
EOF


echo "==> node --test pkgs/opencode-dcp-fix"
if command -v node >/dev/null 2>&1; then
  node --test "$repo_root"/pkgs/opencode-dcp-fix/test/*.test.mjs || fail "opencode-dcp-fix tests failed"
else
  nix "${nix_flags[@]}" shell --inputs-from "$repo_root" nixpkgs#nodejs -c \
    node --test "$repo_root"/pkgs/opencode-dcp-fix/test/*.test.mjs || fail "opencode-dcp-fix tests failed"
fi

echo "==> node --test tests/opencode"
if command -v node >/dev/null 2>&1; then
  node --test "$repo_root"/tests/opencode/*.test.mjs || fail "OpenCode Rex tests failed"
else
  nix "${nix_flags[@]}" shell --inputs-from "$repo_root" nixpkgs#nodejs -c \
    node --test "$repo_root"/tests/opencode/*.test.mjs || fail "OpenCode Rex tests failed"
fi

echo "==> apw adapter self-test"
cargo_cli run --quiet --manifest-path "$repo_root/pkgs/anix-cli/Cargo.toml" -- apw self-test ||
  fail "apw adapter self-test failed"

echo "==> typos"
if command -v typos >/dev/null 2>&1; then
  typos --force-exclude --exclude 'pkgs/*/target' || fail "typos found spelling errors"
else
  nix "${nix_flags[@]}" shell --inputs-from "$repo_root" nixpkgs#typos -c typos --force-exclude --exclude 'pkgs/*/target' ||
    fail "typos found spelling errors"
fi

echo "check: ok"
