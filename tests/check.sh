#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat <<'EOF'
Usage: tests/check.sh [--fast | --docs]

Validate the repository without installing anything:
  - check the repository root whitelist for the anix layout
  - reject legacy paths and removed terms in active tracked files
  - evaluate the declared system drvPaths for nixosConfigurations.ci-base,
    ci-wsl, ci-server, ci-t2 and the packages.x86_64-linux anix, ISO and
    netboot outputs, plus the nixosModules export names
  - run cargo test for cli/
  - run bash -n and shellcheck on shell scripts in installer/ and tests/
  - parse installer/windows/*.ps1 and .github/scripts/*.ps1 with pwsh
  - run typos when available, ignoring .slim, local and target directories
  - check required documentation and run Vale when config/styles and vale exist
  - run the Node suites for pkgs/opencode-dcp-fix and tests/opencode when
    those directories still exist

  The full gate does not run VM or e2e suites.

Options:
  --fast       Run only the cli cargo tests and the Node suites.
  --docs       Run only the documentation checks and typos.
  -h, --help   Show this help and exit.
EOF
}

fast=0
docs=0
while [[ $# -gt 0 ]]; do
  case "$1" in
    --fast)
      fast=1
      ;;
    --docs)
      docs=1
      ;;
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
  shift
done

if (( fast && docs )); then
  echo "error: --fast and --docs cannot be combined" >&2
  exit 2
fi

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(git -C "$script_dir/.." rev-parse --show-toplevel 2>/dev/null || true)"
if [[ -z $repo_root ]]; then
  repo_root="$(cd "$script_dir/.." && pwd)"
fi

fail() {
  echo "check: $*" >&2
  exit 1
}

if ! command -v nix >/dev/null 2>&1; then
  fail "nix not found on PATH"
fi

cd "$repo_root"

tmp_dir="$(mktemp -d "${TMPDIR:-/tmp}/anix-check.XXXXXX")"
trap 'rm -rf "$tmp_dir"' EXIT

nix_flags=(--extra-experimental-features "nix-command flakes")

# Tool fallbacks come from the flake's nixpkgs. Intel Macs cannot evaluate
# that Linux-focused pin for host tools (26.11 dropped x86_64-darwin), so use
# the 26.05 Darwin branch there, matching the old tool fallback behavior.
tool_ref="nixpkgs"
tool_from_flake=1
if [[ $(uname -s) == Darwin && $(uname -m) == x86_64 ]]; then
  tool_ref="github:NixOS/nixpkgs/nixpkgs-26.05-darwin"
  tool_from_flake=0
fi

tool_pkg() {
  printf '%s#%s' "$tool_ref" "$1"
}

nix_shell_tool() {
  local -a args=("${nix_flags[@]}" shell)
  if (( tool_from_flake )); then
    args+=(--inputs-from "$repo_root")
  fi
  nix "${args[@]}" "$@"
}

nix_build_tool() {
  local -a args=("${nix_flags[@]}" build --no-link --print-out-paths)
  if (( tool_from_flake )); then
    args+=(--inputs-from "$repo_root")
  fi
  nix "${args[@]}" "$(tool_pkg "$1")"
}

# On an Intel Mac without a usable nix bash, the host bash can be 3.2 and
# cannot parse all scripts in the tree. Use nixpkgs bash for syntax checks.
bash_bin="${BASH:-bash}"
if (( BASH_VERSINFO[0] < 4 || (BASH_VERSINFO[0] == 4 && BASH_VERSINFO[1] < 2) )); then
  bash_bin="$(nix_build_tool bash)/bin/bash" ||
    fail "could not resolve a modern bash from nixpkgs"
fi

# A rustup shim with no default toolchain, or a host cargo without cc (a fresh
# NixOS profile, CI), cannot link; use nixpkgs then.
cargo_cli() {
  if command -v cargo >/dev/null 2>&1 &&
    command -v cc >/dev/null 2>&1 &&
    cargo --version >/dev/null 2>&1; then
    cargo "$@"
  else
    nix_shell_tool "$(tool_pkg cargo)" "$(tool_pkg rustc)" "$(tool_pkg gcc)" "$(tool_pkg git)" -c cargo "$@"
  fi
}

shellcheck_path=""
shellcheck_cmd() {
  local rc_args=()
  if [[ -f "$repo_root/config/.shellcheckrc" ]]; then
    rc_args=(--rcfile "$repo_root/config/.shellcheckrc")
  fi
  if [[ -z $shellcheck_path ]]; then
    if command -v shellcheck >/dev/null 2>&1; then
      shellcheck_path="$(command -v shellcheck)"
    else
      local out
      out="$(nix_build_tool shellcheck)" ||
        fail "could not resolve shellcheck from nixpkgs"
      shellcheck_path="$out/bin/shellcheck"
    fi
  fi
  "$shellcheck_path" "${rc_args[@]}" "$@"
}

check_root_whitelist() {
  echo "==> layout: root whitelist"
  local allowed=(.git .slim local flake.nix flake.lock README.md LICENSE
    .github .gitignore .gitattributes cli config docs installer nix pkgs tests)
  local required=(flake.nix flake.lock README.md LICENSE cli config docs installer nix pkgs tests)
  local entries=()
  local entry base

  shopt -s nullglob
  entries=("$repo_root"/* "$repo_root"/.[!.]* "$repo_root"/..?*)
  shopt -u nullglob

  for entry in "${entries[@]}"; do
    base="${entry##*/}"
    local ok=0 a
    for a in "${allowed[@]}"; do
      if [[ $base == "$a" ]]; then
        ok=1
        break
      fi
    done
    (( ok )) || fail "unexpected root entry: $base"
  done

  for entry in "${required[@]}"; do
    [[ -e "$repo_root/$entry" ]] || fail "missing required root entry: $entry"
  done
  echo "  ok"
}

check_legacy_layout() {
  echo "==> static: legacy paths"
  local legacy_paths=(hosts modules overlays scripts home install.sh install.ps1 docs/ios.md docs/herdr.md)
  local p tracked path
  local is_git=0
  if git -C "$repo_root" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    is_git=1
  fi

  for p in "${legacy_paths[@]}"; do
    if [[ -e "$repo_root/$p" || -L "$repo_root/$p" ]]; then
      fail "legacy path exists: $p"
    fi
    if (( is_git )); then
      tracked="$(git -C "$repo_root" ls-files -- "$p")"
      [[ -z $tracked ]] || fail "legacy path is still tracked: $p"
    fi
  done

  if (( is_git )); then
    while IFS= read -r -d '' path; do
      [[ -e "$repo_root/$path" || -L "$repo_root/$path" ]] || continue
      if [[ $path =~ (brew-shim|nix-darwin|herdr|nuvio|vscode-cli|ttt-editor) ]]; then
        fail "legacy path is still tracked: $path"
      fi
    done < <(git -C "$repo_root" ls-files -z)
  fi
  echo "  ok"
}

check_removed_terms() {
  echo "==> static: removed terms"
  local pattern='brew-shim|nix-darwin|herdr|nuvio|vscode-cli|ttt-editor'
  local output status=0
  local grep_args=(-n -I -i -E)
  if git -C "$repo_root" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    output="$(git -C "$repo_root" grep --untracked "${grep_args[@]}" "$pattern" --       . ':!.slim/**' ':!local/**' ':!docs/**' ':!*.md'       ':!config/typos.toml' ':!config/styles/**' ':!tests/check.sh' 2>&1)" || status=$?
  else
    fail "not a git work tree; cannot scan removed terms"
  fi
  if (( status == 0 )); then
    local match_count files
    match_count="$(printf '%s\n' "$output" | wc -l | tr -d ' ')"
    files="$(printf '%s\n' "$output" | cut -d: -f1 | sort -u | tr '\n' ' ')"
    printf '%s\n' "$output" | head -n 15 | sed 's/^/    /' >&2
    if (( match_count > 15 )); then
      echo "    ... ($match_count matches in: $files)" >&2
    fi
    fail "removed legacy terms found in active tracked files ($match_count matches)"
  fi
  if (( status != 1 )); then
    printf '%s\n' "$output" >&2
    fail "removed term scan failed"
  fi
  echo "  ok"
}

run_nix_eval() {
  echo "==> nix eval"
  local host attr drv package modules err="$tmp_dir/nix-eval.err"
  for host in ci-base ci-wsl ci-server ci-t2; do
    attr="nixosConfigurations.$host.config.system.build.toplevel.drvPath"
    if ! drv="$(nix "${nix_flags[@]}" eval --no-warn-dirty --no-eval-cache --raw ".#$attr" 2>"$err")"; then
      sed 's/^/    /' "$err" >&2 || true
      fail "nix eval failed for $attr"
    fi
    [[ -n $drv ]] || fail "empty drvPath for $attr"
    echo "  ok $host"
  done

  # drvPath only: evaluating these must not build the ISO or netboot images.
  # Run the independent evaluations together so the package set stays bounded
  # in wall time (the ISO systems dominate evaluation).
  local packages=(anix iso t2-iso t2-iso-no-firmware netboot-kernel netboot-initrd netboot-ipxe)
  local pkg_dir="$tmp_dir/nix-package-eval"
  local -a pids=()
  local i pid failed_package=""
  mkdir -p "$pkg_dir" || fail "could not create $pkg_dir"
  for package in "${packages[@]}"; do
    nix "${nix_flags[@]}" eval --no-warn-dirty --no-eval-cache --raw \
      ".#packages.x86_64-linux.$package.drvPath" \
      >"$pkg_dir/$package.out" 2>"$pkg_dir/$package.err" &
    pids+=("$!")
  done
  for i in "${!packages[@]}"; do
    package="${packages[$i]}"
    pid="${pids[$i]}"
    if ! wait "$pid"; then
      sed 's/^/    /' "$pkg_dir/$package.err" >&2 || true
      failed_package="$package"
    fi
  done
  [[ -z $failed_package ]] ||
    fail "nix eval failed for packages.x86_64-linux.$failed_package.drvPath"
  for package in "${packages[@]}"; do
    drv="$(<"$pkg_dir/$package.out")"
    [[ -n $drv ]] || fail "empty drvPath for packages.x86_64-linux.$package.drvPath"
    echo "  ok packages.x86_64-linux.$package"
  done

  if ! modules="$(nix "${nix_flags[@]}" eval --no-warn-dirty --no-eval-cache --json ".#nixosModules" --apply 'm: builtins.attrNames m' 2>"$err")"; then
    sed 's/^/    /' "$err" >&2 || true
    fail "nix eval failed for nixosModules"
  fi
  [[ $modules == *'"default"'* && $modules == *'"anix"'* ]] ||
    fail "nixosModules is missing default or anix (got $modules)"
  echo "  ok nixosModules (default, anix)"
}

run_cli_tests() {
  echo "==> cargo test cli/"
  cargo_cli test --quiet --manifest-path "$repo_root/cli/Cargo.toml" ||
    fail "cli tests failed"
}

run_shell_checks() {
  echo "==> shell: bash -n and shellcheck"
  local shell_files=()
  local file first
  while IFS= read -r -d '' file; do
    case "$file" in
      *.sh|*.bash) ;;
      *)
        IFS= read -r first < "$file" || first=""
        [[ $first == '#!'* ]] || continue
        [[ $first == *bash* || $first == *'/sh'* || $first == *' sh'* ]] || continue
        ;;
    esac
    shell_files+=("$file")
  done < <(find "$repo_root/installer" "$repo_root/tests" \
    \( -type d \( -name target -o -name vendor -o -name node_modules -o -name .git \) -prune \) -o \
    \( -type f -print0 \))

  (( ${#shell_files[@]} > 0 )) || fail "no shell scripts found under installer/ or tests/"
  for file in "${shell_files[@]}"; do
    "$bash_bin" -n "$file" || fail "syntax error in ${file#"$repo_root"/}"
    shellcheck_cmd "$file" || fail "shellcheck failed for ${file#"$repo_root"/}"
  done
  echo "  ok (${#shell_files[@]} files)"
}

run_pwsh_parse() {
  echo "==> pwsh parse"
  local ps_files=()
  shopt -s nullglob
  ps_files=("$repo_root"/installer/windows/*.ps1 "$repo_root"/.github/scripts/*.ps1)
  shopt -u nullglob
  if (( ${#ps_files[@]} == 0 )); then
    echo "  skipped (no PowerShell files)"
    return 0
  fi

  local ps_parse
  ps_parse='$files = @(); foreach ($dir in @("installer/windows", ".github/scripts")) { if (Test-Path -LiteralPath $dir) { $files += Get-ChildItem -LiteralPath $dir -Filter "*.ps1" -File } }; $failed = $false; foreach ($file in $files) { $tokens = $null; $errors = $null; [System.Management.Automation.Language.Parser]::ParseFile($file.FullName, [ref]$tokens, [ref]$errors) | Out-Null; if ($errors) { foreach ($e in $errors) { [Console]::Error.WriteLine(($file.FullName + ": " + $e.Message)); $failed = $true } } }; if ($failed) { exit 1 }'

  if command -v pwsh >/dev/null 2>&1; then
    pwsh -NoProfile -NonInteractive -Command "$ps_parse" ||
      fail "PowerShell parse failed"
  else
    nix_shell_tool "$(tool_pkg powershell)" -c \
      pwsh -NoProfile -NonInteractive -Command "$ps_parse" ||
      fail "PowerShell parse failed"
  fi
  echo "  ok (${#ps_files[@]} files)"
}

run_typos_check() {
  echo "==> typos"
  local args=(--force-exclude --exclude '.slim/**' --exclude 'local/**'
    --exclude 'target/**' --exclude '*/target/**')
  if [[ -f "$repo_root/config/typos.toml" ]]; then
    args=(--config "$repo_root/config/typos.toml" "${args[@]}")
  fi
  if command -v typos >/dev/null 2>&1; then
    typos "${args[@]}" || fail "typos found spelling errors"
  else
    nix_shell_tool "$(tool_pkg typos)" -c \
      typos "${args[@]}" || fail "typos found spelling errors"
  fi
}

run_docs_checks() {
  echo "==> docs"
  [[ -f "$repo_root/docs/plans/anix-refactor.md" ]] ||
    fail "missing docs/plans/anix-refactor.md"
  [[ -s "$repo_root/README.md" ]] || fail "missing or empty README.md"
  [[ ! -e "$repo_root/docs/ios.md" && ! -e "$repo_root/docs/herdr.md" ]] ||
    fail "removed documentation still exists"

  local md_files=()
  local file
  while IFS= read -r -d '' file; do
    md_files+=("$file")
  done < <(find "$repo_root/docs" -type f -name '*.md' ! -path "$repo_root/docs/plans/*" -print0)
  (( ${#md_files[@]} > 0 )) || fail "no markdown files found under docs/"

  for file in "${md_files[@]}"; do
    [[ -s $file ]] || fail "empty documentation file: ${file#"$repo_root"/}"
  done
  echo "  ok (${#md_files[@]} docs plus README.md and refactor plan)"

  if [[ -d "$repo_root/config/styles" ]] && command -v vale >/dev/null 2>&1; then
    echo "==> docs: vale"
    if [[ ! -d "$repo_root/config/styles/Google" ]]; then
      ( cd "$repo_root/config" && vale --config .vale.ini sync ) >/dev/null ||
        fail "vale sync failed"
    fi
    ( cd "$repo_root/config" && vale --config .vale.ini --minAlertLevel=error \
      "$repo_root/README.md" "${md_files[@]}" ) ||
      fail "docs failed Vale voice check"
  else
    echo "  skipped vale (config/styles or vale unavailable)"
  fi
}

run_node_suite() {
  local label=$1
  shift
  local files=("$@")
  (( ${#files[@]} > 0 )) || return 0
  echo "  $label (${#files[@]} files)"
  if command -v node >/dev/null 2>&1; then
    node --test "${files[@]}" || fail "$label tests failed"
  else
    nix_shell_tool "$(tool_pkg nodejs)" -c \
      node --test "${files[@]}" || fail "$label tests failed"
  fi
}

run_node_tests() {
  echo "==> node tests"
  local files=()
  local found=0

  if [[ -d "$repo_root/pkgs/opencode-dcp-fix" ]]; then
    shopt -s nullglob
    files=("$repo_root"/pkgs/opencode-dcp-fix/test/*.test.mjs)
    shopt -u nullglob
    if (( ${#files[@]} > 0 )); then
      found=1
      run_node_suite "opencode-dcp-fix" "${files[@]}"
    fi
  fi

  if [[ -d "$repo_root/tests/opencode" ]]; then
    shopt -s nullglob
    files=("$repo_root"/tests/opencode/*.test.mjs)
    shopt -u nullglob
    if (( ${#files[@]} > 0 )); then
      found=1
      run_node_suite "tests/opencode" "${files[@]}"
    fi
  fi

  if (( found == 0 )); then
    echo "  skipped (no Node suites found)"
  fi
}

failures=0
run_step() {
  local name=$1
  shift
  if ! ( "$@" ); then
    echo "check: failed step: $name" >&2
    failures=$((failures + 1))
  fi
}

if (( fast )); then
  run_step "cargo test cli/" run_cli_tests
  run_step "node tests" run_node_tests
  (( failures == 0 )) || exit 1
  echo "check: fast ok"
  exit 0
fi

if (( docs )); then
  run_step "docs" run_docs_checks
  run_step "typos" run_typos_check
  (( failures == 0 )) || exit 1
  echo "check: docs ok"
  exit 0
fi

run_step "root whitelist" check_root_whitelist
run_step "legacy paths" check_legacy_layout
run_step "removed terms" check_removed_terms
run_step "nix eval" run_nix_eval
run_step "cargo test cli/" run_cli_tests
run_step "shell scripts" run_shell_checks
run_step "pwsh parse" run_pwsh_parse
run_step "typos" run_typos_check
run_step "docs" run_docs_checks
run_step "node tests" run_node_tests
if (( failures > 0 )); then
  echo "check: $failures step(s) failed" >&2
  exit 1
fi
echo "check: ok"
