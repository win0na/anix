#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat <<'EOF'
Usage: scripts/check.sh [--fast | --docs]

Validate the repository without installing anything:
  - evaluate the anix, awsl, and both amac system derivations
  - when local/anix.toml exists, evaluate both Linux hosts from a copy that includes
    local/ and require the sops module whenever local/secrets/secrets.yaml
    exists
  - run bash -n on the shell files in scripts/ (skipping .nix and .ps1) and .github/scripts/
  - run bash -n on the E2E helper and stubs
  - run shellcheck on the shell files in scripts/ and .github/scripts/ from pinned nixpkgs
  - run bash -n and shellcheck on install.sh and installer/*.sh
  - parse install.ps1, installer/windows/stage.ps1, and .github/scripts/*.ps1 with pwsh
  - run the brew-shim Rust tests
  - run the anix-cli Rust tests
  - run the rex-anix-blocks Rust tests
  - compare docs/reference.md with `anix help --markdown`
  - check README.md and docs/*.md against the budgets in docs/writing.md
  - check README.md and docs/*.md with Vale at error level
  - run the opencode-dcp-fix Node tests
  - run the OpenCode Rex plugin tests in tests/opencode
  - syntax-check and shellcheck the Darwin activation fragments
  - run the apw adapter self-test through the CLI
  - run typos over the repository when typos is on PATH
  - parse every tests/e2e/*.bats file with bats --count

  The full gate does not run the e2e suite. Run it separately with
  `./tests/e2e/run.sh tests/e2e/*.bats`, or just the CLI and Mac files with
  `./tests/e2e/run.sh tests/e2e/cli.bats tests/e2e/mac.bats`.

Options:
  --fast       Run only the brew-shim and anix-cli cargo tests and both Node
               suites. Skips the system evaluations, the docs drift, budget and
               voice checks, shell and PowerShell lint, typos, the apw self-test,
               and all e2e tests.
  --docs       Run only the docs checks: reference drift, docs budgets, docs
               voice, and typos. Skips system evaluations, shell and PowerShell
               lint, unit tests, and e2e tests.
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
if [[ -z "$repo_root" ]]; then
  repo_root="$(cd "$script_dir/.." && pwd)"
fi

fail() {
  echo "check: $*" >&2
  exit 1
}

# A rustup shim with no default toolchain, or a host cargo without cc (a fresh
# NixOS profile, CI), cannot link; use nixpkgs then.
cargo_cli() {
  if command -v cargo >/dev/null 2>&1 &&
    command -v cc >/dev/null 2>&1 &&
    cargo --version >/dev/null 2>&1; then
    cargo "$@"
  else
    nix "${nix_flags[@]}" shell --inputs-from "$repo_root" "${tool_nixpkgs}#cargo" "${tool_nixpkgs}#rustc" "${tool_nixpkgs}#gcc" "${tool_nixpkgs}#git" -c \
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

# Intel macOS has no unstable 26.11 packages. The Darwin configurations follow
# the repo's 26.05 pin, so use it for every tool fallback on a Mac.
tool_nixpkgs=nixpkgs
if [[ $(uname -s) == Darwin ]]; then
  tool_nixpkgs=nixpkgs-2605
fi

shellcheck_path=""
shellcheck_cmd() {
  if [[ -z $shellcheck_path ]]; then
    local out
    out=$(nix "${nix_flags[@]}" build --no-link --print-out-paths --inputs-from "$repo_root" "${tool_nixpkgs}#shellcheck^bin") ||
      fail "could not resolve shellcheck from $tool_nixpkgs"
    shellcheck_path="$out/bin/shellcheck"
  fi
  "$shellcheck_path" "$@"
}

run_docs_checks() {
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
README.md 60 300
docs/install.md 75 480
docs/operate.md 85 500
docs/herdr.md 75 450
docs/ios.md 85 480
docs/troubleshooting.md 115 660
docs/how-it-works.md 190 1350
docs/rex.md 160 1200
docs/rea.md 70 450
docs/blood.md 70 450
docs/bare-metal.md 82 800
EOF

  echo "==> docs voice"
  if command -v vale >/dev/null 2>&1; then
    vale_cmd=(vale)
  else
    vale_cmd=(nix "${nix_flags[@]}" shell --inputs-from "$repo_root" "${tool_nixpkgs}#vale" -c vale)
  fi
  if [[ ! -d "$repo_root/styles/Google" ]]; then
    "${vale_cmd[@]}" sync >/dev/null || fail "vale sync failed"
  fi
  "${vale_cmd[@]}" --minAlertLevel=error "$repo_root/README.md" "$repo_root"/docs/*.md ||
    fail "docs failed the voice check; run: vale --minAlertLevel=error README.md docs/*.md"
}

run_typos_check() {
  echo "==> typos"
  if command -v typos >/dev/null 2>&1; then
    typos --force-exclude --exclude 'pkgs/*/target' || fail "typos found spelling errors"
  else
    nix "${nix_flags[@]}" shell --inputs-from "$repo_root" "${tool_nixpkgs}#typos" -c typos --force-exclude --exclude 'pkgs/*/target' ||
      fail "typos found spelling errors"
  fi
}


if (( fast )); then
  echo "==> fast: cargo test pkgs/brew-shim"
  cargo_cli test --quiet --manifest-path "$repo_root/pkgs/brew-shim/Cargo.toml" ||
    fail "brew-shim tests failed"
  echo "==> fast: cargo test pkgs/anix-cli"
  cargo_cli test --quiet --manifest-path "$repo_root/pkgs/anix-cli/Cargo.toml" ||
    fail "anix-cli tests failed"

  echo "==> fast: node tests"
  if command -v node >/dev/null 2>&1; then
    node --test "$repo_root"/pkgs/opencode-dcp-fix/test/*.test.mjs ||
      fail "opencode-dcp-fix tests failed"
    node --test "$repo_root"/tests/opencode/*.test.mjs ||
      fail "OpenCode Rex tests failed"
  else
    nix "${nix_flags[@]}" shell --inputs-from "$repo_root" "${tool_nixpkgs}#nodejs" -c \
      bash -c 'node --test "$1"/pkgs/opencode-dcp-fix/test/*.test.mjs && node --test "$1"/tests/opencode/*.test.mjs' _ "$repo_root" ||
      fail "node tests failed"
  fi

  echo "check: fast ok"
  exit 0
fi

if (( docs )); then
  run_docs_checks
  run_typos_check

  echo "check: docs ok"
  exit 0
fi

# nix-darwin runs the activation script under `stdenv.shell` (nixpkgs bash),
# not macOS `/bin/bash` 3.2, so parse with the same modern bash the script is
# actually executed with. The macOS runner's host bash cannot parse `[[ -v ]]`.
modern_bash=
if (( BASH_VERSINFO[0] < 4 || (BASH_VERSINFO[0] == 4 && BASH_VERSINFO[1] < 2) )); then
  modern_bash=$(nix "${nix_flags[@]}" build --no-link --print-out-paths \
    --inputs-from "$repo_root" "${tool_nixpkgs}#bash.out")/bin/bash
fi
bash_syntax_check() {
  "${modern_bash:-bash}" -n "$1"
}

# Every evaluation below runs against a tiny git-backed copy of the tree.
# The git flake cannot see local/, and `path:` re-hashes the whole repository
# on every call and bypasses the eval cache. The copies hold only the tracked
# set, then commit with fixed dates, so repeated runs of the same content
# get the same flake fingerprint and warm both the eval cache and the dry-run
# cache.
echo "==> nix: tree copies"
trees="$tmp_dir/trees"
mkdir -p "$trees"

make_tree() {
  local name=$1
  local dest="$trees/$name"
  mkdir -p "$dest" || return 1
  # Mirror a real git flake: copy only the tracked set, so ignored and
  # untracked files cannot leak into the evaluation. A tracked file deleted
  # from the worktree is omitted, matching what the git flake evaluates.
  # Fall back to the full tree when repo_root is not a git work tree.
  if git -C "$repo_root" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    git -C "$repo_root" ls-files -z --cached |
      while IFS= read -r -d '' p; do
        if [[ -e "$repo_root/$p" || -L "$repo_root/$p" ]]; then
          printf '%s\0' "$p"
        fi
      done |
      tar -C "$repo_root" --null -T - -cf - |
      tar -xf - -C "$dest" || return 1
  else
    tar -C "$repo_root" \
      --exclude=./.git --exclude=./local --exclude=./.slim \
      --exclude=./result --exclude='./result-*' \
      --exclude='./pkgs/*/target' --exclude='./pkgs/*/target/*' \
      --exclude=./node_modules -cf - . | tar -xf - -C "$dest" || return 1
  fi
}

commit_tree() {
  local tree=$1
  git -C "$tree" init -q || return 1
  git -C "$tree" add -A -f || return 1
  GIT_AUTHOR_DATE='@0 +0000' GIT_COMMITTER_DATE='@0 +0000' \
    git -C "$tree" -c user.name=check -c user.email=check@invalid \
      -c commit.gpgsign=false commit -q -m check || return 1
}

# Quote a value for the generated Nix call files.
nix_string() {
  local value=$1
  value=${value//\\/\\\\}
  value=${value//\"/\\\"}
  value=${value//'${'/'\${'}
  printf '%s' "$value"
}

write_values_file() {
  local name=$1
  printf 'import "%s" { root = "git+file://%s"; }\n' \
    "$(nix_string "$repo_root/scripts/check-values.nix")" \
    "$(nix_string "$trees/$name")" >"$tmp_dir/values-$name.nix"
}

has_local=0
if [[ -e "$repo_root/local/anix.toml" ]]; then
  has_local=1
fi

if git -C "$repo_root" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
  # An intent-to-add entry has the empty blob; a plain commit would omit it.
  blob=$(git -C "$repo_root" ls-files -s -- scripts/check-values.nix | awk '{print $2}')
  [[ -n $blob && $blob != e69de29bb2d1d6434b8b29ae775ad8c2e48c5391 ]] ||
    fail "scripts/check-values.nix is not staged; run git add"
fi

trees_needed=(off on app ts rex no-secrets no-hcli-key)
if (( has_local )); then
  trees_needed+=(local)
fi
for name in "${trees_needed[@]}"; do
  make_tree "$name" || fail "could not copy the tree for the nix checks"
done

if (( has_local )); then
  mkdir -p "$trees/local/local"
  cp -a "$repo_root/local/." "$trees/local/local/" ||
    fail "could not copy local/ into the local tree"
fi

write_host_flags() {
  local name=$1 tailscale=$2 rex=$3 backend=${4:-}
  mkdir -p "$trees/$name/local"
  {
    printf 'tailscale = %s\n' "$tailscale"
    if [[ -n $backend ]]; then
      printf 'tailscaleBackend = "%s"\n' "$backend"
    fi
    printf 'rex = %s\n' "$rex"
  } >"$trees/$name/local/host.toml"
}

placeholder_secrets() {
  local name=$1
  mkdir -p "$trees/$name/local/secrets"
  # The placeholder must not be zero bytes: the runtime treats a zero-byte
  # file as an interrupted write and removes it, so an empty fixture would
  # test a shape production never keeps.
  printf '# flags-on evaluation placeholder; never decrypted\nhcli-api-key: ""\napify-api-key: ""\n' \
    >"$trees/$name/local/secrets/secrets.yaml"
}

placeholder_secrets_without_hcli_key() {
  local name=$1
  mkdir -p "$trees/$name/local/secrets"
  # Non-empty and with another top-level key, plus a commented key line, so
  # the strict top-level check must ignore the comment and omit the secret.
  printf '# flags-on evaluation placeholder without hcli-api-key\n# hcli-api-key: "" is only a comment\ncachix-token: ""\n' \
    >"$trees/$name/local/secrets/secrets.yaml"
}

# The flags-on tree is the fresh-install path: both host flags on.
write_host_flags on true true
placeholder_secrets on
# The app tree selects Tailscale.app on macOS: no nix-darwin daemon or cask.
write_host_flags app true true app
placeholder_secrets app
# Each feature must follow its own flag, not just the both-on/both-off pair.
write_host_flags ts true false
placeholder_secrets ts
write_host_flags rex false true
placeholder_secrets rex
# The no-key flags-on path is the needs_login fallback.
write_host_flags no-secrets true true
# A secrets file without hcli-api-key must omit the secret on both hosts.
write_host_flags no-hcli-key true true
placeholder_secrets_without_hcli_key no-hcli-key

for name in "${trees_needed[@]}"; do
  commit_tree "$trees/$name" || fail "could not commit the $name tree"
  write_values_file "$name"
done

echo "==> nix: flake inputs"
prefetched=0
for attempt in 1 2 3; do
  if nix "${nix_flags[@]}" flake archive --json \
      --option stalled-download-timeout 120 \
      --option filetransfer-retry-attempts 3 \
      "git+file://$trees/off" >"$tmp_dir/flake-archive.json" \
      2>"$tmp_dir/flake-archive.err"; then
    prefetched=1
    break
  fi
  if (( attempt < 3 )); then
    sleep 5
  fi
done
if (( !prefetched )); then
  if [[ -s $tmp_dir/flake-archive.err ]]; then
    sed 's/^/    /' "$tmp_dir/flake-archive.err" >&2 || true
  fi
  fail "could not fetch the flake inputs"
fi

echo "==> nix: values and configurations (parallel)"
if command -v jq >/dev/null 2>&1; then
  jq_cli() { jq "$@"; }
else
  jq_cli() {
    nix "${nix_flags[@]}" shell --inputs-from "$repo_root" "${tool_nixpkgs}#jq" -c jq "$@"
  }
fi

# Running every nix command at once oversubscribes two-core WSL hosts and can
# stall several evaluators on the same cold flake fetch. Keep a small fixed
# batch instead; macOS has no nproc, so fall back to sysctl.
max_jobs=8
cpus=
if command -v nproc >/dev/null 2>&1; then
  cpus=$(nproc 2>/dev/null || true)
elif command -v sysctl >/dev/null 2>&1; then
  cpus=$(sysctl -n hw.ncpu 2>/dev/null || true)
fi
if [[ $cpus =~ ^[0-9]+$ ]] && (( cpus > 0 && cpus < max_jobs )); then
  max_jobs=$cpus
fi
(( max_jobs >= 1 )) || max_jobs=1

failed=0
pending_pids=()
pending_msgs=()
pending_errs=()
flush_jobs() {
  local count=${#pending_pids[@]} i
  for (( i = 0; i < count; i++ )); do
    if ! wait "${pending_pids[$i]}"; then
      failed=1
      echo "check: ${pending_msgs[$i]}" >&2
      if [[ -s ${pending_errs[$i]} ]]; then
        sed 's/^/    /' "${pending_errs[$i]}" >&2 || true
      fi
    fi
  done
  pending_pids=()
  pending_msgs=()
  pending_errs=()
}
start_job() {
  local name=$1 message=$2
  shift 2
  local err="$tmp_dir/job-$name.err"
  "$@" >"$tmp_dir/job-$name.out" 2>"$err" &
  pending_pids+=("$!")
  pending_msgs+=("$message")
  pending_errs+=("$err")
  if (( ${#pending_pids[@]} >= max_jobs )); then
    flush_jobs
  fi
}

eval_values() {
  local name=$1
  nix "${nix_flags[@]}" eval --json --option eval-cache false \
    --file "$tmp_dir/values-$name.nix" >"$tmp_dir/values-$name.json"
}

dry_build() {
  local tree=$1 config=$2
  # Evaluate and instantiate without querying binary caches. This is the same
  # build plan, but it does not wait on substituters that a CI runner may stall
  # on; the gate checks evaluation, not cache availability.
  nix "${nix_flags[@]}" build --dry-run --no-link --option substituters '' \
    "git+file://$trees/$tree#$config.config.system.build.toplevel"
}

for name in "${trees_needed[@]}"; do
  start_job "values-$name" "could not evaluate the $name values" eval_values "$name"
done

start_job build-off-anix "anix configuration eval failed" \
  dry_build off nixosConfigurations.anix
start_job build-off-awsl "awsl configuration eval failed" \
  dry_build off nixosConfigurations.awsl
start_job build-off-amac "amac configuration eval failed" \
  dry_build off darwinConfigurations.amac
start_job build-off-amac-intel "amac-intel configuration eval failed" \
  dry_build off darwinConfigurations.amac-intel
if (( has_local )); then
  start_job build-local-anix "anix configuration eval failed through the local tree" \
    dry_build local nixosConfigurations.anix
  start_job build-local-awsl "awsl configuration eval failed through the local tree" \
    dry_build local nixosConfigurations.awsl
fi
start_job build-on-anix "nixosConfigurations.anix flags-on configuration eval failed" \
  dry_build on nixosConfigurations.anix
start_job build-on-awsl "nixosConfigurations.awsl flags-on configuration eval failed" \
  dry_build on nixosConfigurations.awsl
for config in amac amac-intel; do
  start_job "build-on-$config" "$config flags-on configuration eval failed" \
    dry_build on "darwinConfigurations.$config"
  start_job "build-app-$config" "$config app-backend configuration eval failed" \
    dry_build app "darwinConfigurations.$config"
done
start_job build-no-secrets-anix "anix flags-on eval without secrets failed" \
  dry_build no-secrets nixosConfigurations.anix
start_job build-no-secrets-awsl "awsl flags-on eval without secrets failed" \
  dry_build no-secrets nixosConfigurations.awsl
for config in amac amac-intel; do
  start_job "build-no-secrets-$config" "$config flags-on eval without secrets failed" \
    dry_build no-secrets "darwinConfigurations.$config"
done
start_job build-no-hcli-key-anix "anix eval with secrets lacking hcli-api-key failed" \
  dry_build no-hcli-key nixosConfigurations.anix
start_job build-no-hcli-key-awsl "awsl eval with secrets lacking hcli-api-key failed" \
  dry_build no-hcli-key nixosConfigurations.awsl
for config in amac amac-intel; do
  start_job "build-no-hcli-key-$config" "$config eval with secrets lacking hcli-api-key failed" \
    dry_build no-hcli-key "darwinConfigurations.$config"
done

flush_jobs
(( failed == 0 )) || exit 1

values_off="$tmp_dir/values-off.json"
values_on="$tmp_dir/values-on.json"
mac_configs=(amac amac-intel)
mac_keys=(amac amacIntel)

# The absent host.toml must genuinely disable both features; an eval alone
# would also pass if the flags were hard-coded on.
echo "==> nix eval (flags off)"
for config in anix awsl; do
  [[ $(jq_cli -r ".$config.rex.enable" "$values_off") == false ]] ||
    fail "flags-off $config enables services.rex"
  [[ $(jq_cli -r ".$config.tailscale.enable" "$values_off") == false ]] ||
    fail "flags-off $config enables services.tailscale"
done
for i in "${!mac_configs[@]}"; do
  config=${mac_configs[$i]}
  key=${mac_keys[$i]}
  jq_cli -e --arg k "$key" \
    '.[$k].agents | index("anix-rex-login") == null and index("anix-rex-retry") == null and index("anix-rex-ttt") == null and index("anix-rex-float-omo") == null' \
    "$values_off" >/dev/null ||
    fail "$config flags-off installs a Rex LaunchAgent"
  jq_cli -e --arg k "$key" \
    '.[$k].hm.count > 0 and (.[$k].hm.anyRex | not)' "$values_off" >/dev/null ||
    fail "$config flags-off enables programs.rex"
  jq_cli -e --arg k "$key" \
    '.[$k].launchd | contains("Applications/Rex.app") | not' "$values_off" >/dev/null ||
    fail "$config flags-off activates the Rex app"
  [[ $(jq_cli -r --arg k "$key" '.[$k].tailscale.enable' "$values_off") == false ]] ||
    fail "$config flags-off enables services.tailscale"
  [[ $(jq_cli -r --arg k "$key" '.[$k].tailscale.daemon' "$values_off") == false ]] ||
    fail "$config flags-off installs the Tailscale launchd daemon"
  {
    printf '#!/usr/bin/env bash\n'
    jq_cli -er --arg k "$key" '.[$k].postActivation' "$values_off"
  } >"$tmp_dir/post-off-$config.sh" ||
    fail "could not evaluate the $config flags-off postActivation"
  grep -Eq '/bin/rm -f .*anix-rex-login\.plist' "$tmp_dir/post-off-$config.sh" ||
    fail "$config flags-off does not remove the login plist"
  grep -Eq '^[[:space:]]*"/Users/.*anix-rex-retry\.plist"' \
    "$tmp_dir/post-off-$config.sh" ||
    fail "$config flags-off does not remove the retry plist"
  grep -Eq '^[[:space:]]*"/Users/.*anix-rex-ttt\.plist"' \
    "$tmp_dir/post-off-$config.sh" ||
    fail "$config flags-off does not remove the ttt plist"
  grep -Eq '^[[:space:]]*"/Users/.*anix-rex-float-omo\.plist"' \
    "$tmp_dir/post-off-$config.sh" ||
    fail "$config flags-off does not remove the float-omo plist"
  bash_syntax_check "$tmp_dir/post-off-$config.sh" ||
    fail "$config flags-off postActivation has a syntax error"
  jq_cli -er --arg k "$key" '.[$k].power' "$values_off" \
    >"$tmp_dir/power-off-$config.sh" ||
    fail "could not evaluate the $config flags-off power activation"
  grep -q 'disablesleep 0' "$tmp_dir/power-off-$config.sh" ||
    fail "$config flags-off does not clear disablesleep"
  if grep -Eq 'womp 1|autorestart 1' "$tmp_dir/power-off-$config.sh"; then
    fail "$config flags-off re-arms womp or autorestart"
  fi
done

# The git flake cannot see local/, so the checks above never parse the sops
# module or the local users. The local tree copies local/ as-is; CI has no
# local/ and skips this.
if (( has_local )); then
  echo "==> nix eval (local config)"
  values_local="$tmp_dir/values-local.json"
  if [[ -e "$repo_root/local/secrets/secrets.yaml" ]]; then
    jq_cli -e '.anix.sops.names != null' "$values_local" >/dev/null ||
      fail "the secrets file exists but the sops module is not imported"
    jq_cli -e '.awsl.sops.names != null' "$values_local" >/dev/null ||
      fail "the secrets file exists but the awsl sops module is not imported"
    jq_cli -e '.amac.sopsNames != null' "$values_local" >/dev/null ||
      fail "the secrets file exists but amac does not import the sops module"
  fi
fi

echo "==> nix eval (flags on)"
for config in anix awsl; do
  [[ $(jq_cli -r ".$config.rex.enable" "$values_on") == true ]] ||
    fail "flags-on $config does not enable services.rex"
  [[ $(jq_cli -r ".$config.tailscale.enable" "$values_on") == true ]] ||
    fail "flags-on $config does not enable services.tailscale"
  [[ $(jq_cli -r ".$config.rex.socketPath" "$values_on") == "/run/rex/server.sock" ]] ||
    fail "flags-on $config does not use /run/rex/server.sock"
  [[ $(jq_cli -r ".$config.rex.tailscale.hostname" "$values_on") == "rex-$config" ]] ||
    fail "flags-on $config does not name the Rex node rex-$config"
  [[ $(jq_cli -r ".$config.rex.user" "$values_on") != "root" ]] ||
    fail "flags-on $config runs Rex as root"
  [[ $(jq_cli -r ".$config.rex.socketMode" "$values_on") == "0660" ]] ||
    fail "flags-on $config does not use socket mode 0660"
  [[ $(jq_cli -r ".$config.rex.group" "$values_on") == "rex" ]] ||
    fail "flags-on $config does not use the rex group"
  [[ $(jq_cli -r ".$config.rex.rexConfig" "$values_on") == "/etc/rex/init.lua" ]] ||
    fail "flags-on $config does not point Rex at /etc/rex/init.lua"
  [[ $(jq_cli -r ".$config.rex.allowAnonymous" "$values_on") == false ]] ||
    fail "flags-on $config allows anonymous Rex clients"
  [[ $(jq_cli -r ".$config.rex.tailnetAllowIdentified" "$values_on") == false ]] ||
    fail "flags-on $config allows identified tailnet clients"
  [[ $(jq_cli -r ".$config.rex.tailscale.allowTailnetMembers" "$values_on") == false ]] ||
    fail "flags-on $config allows tailnet members into Rex"
  jq_cli -e ".${config}.sops.names != null" "$values_on" >/dev/null ||
    fail "could not evaluate the flags-on $config sops secrets"
  jq_cli -e ".${config}.sops.names | index(\"tailscale-authkey\") != null" "$values_on" >/dev/null ||
    fail "flags-on $config does not declare sops.secrets.tailscale-authkey"
  [[ $(jq_cli -r ".$config.sops.modes[\"tailscale-authkey\"]" "$values_on") == "0400" ]] ||
    fail "flags-on $config does not set tailscale-authkey mode 0400"
  jq_cli -e ".${config}.sops.names | index(\"hcli-api-key\") != null" "$values_on" >/dev/null ||
    fail "flags-on $config does not declare sops.secrets.hcli-api-key"
  [[ $(jq_cli -r ".$config.sops.modes[\"hcli-api-key\"]" "$values_on") == "0400" ]] ||
    fail "flags-on $config does not set hcli-api-key mode 0400"
  [[ $(jq_cli -r ".$config.sops.owners[\"hcli-api-key\"]" "$values_on") == "anix" ]] ||
    fail "flags-on $config does not own hcli-api-key by anix"
  jq_cli -e ".${config}.sops.names | index(\"apify-api-key\") != null" "$values_on" >/dev/null ||
    fail "flags-on $config does not declare sops.secrets.apify-api-key"
  [[ $(jq_cli -r ".$config.sops.modes[\"apify-api-key\"]" "$values_on") == "0400" ]] ||
    fail "flags-on $config does not set apify-api-key mode 0400"
  [[ $(jq_cli -r ".$config.sops.owners[\"apify-api-key\"]" "$values_on") == "anix" ]] ||
    fail "flags-on $config does not own apify-api-key by anix"
done
[[ $(jq_cli -r '.awsl.wsl.generateResolvConf' "$values_on") == false ]] ||
  fail "flags-on awsl does not hand resolv.conf to tailscaled"
jq_cli -r '.awsl.resolvedDns[]' "$values_on" >"$tmp_dir/dns.json" ||
  fail "could not evaluate the flags-on resolved DNS"
grep -q '10.255.255.254' "$tmp_dir/dns.json" ||
  fail "flags-on awsl does not use the WSL DNS-tunnelling gateway"
grep -Eq '^const HOSTNAME: &str = "rex-amac";$' "$repo_root/pkgs/anix-cli/src/rex_mac.rs" ||
  fail "rex_mac HOSTNAME is not rex-amac"
for config in anix awsl; do
  jq_cli -r ".${config}.tailscale.extraUpFlags[]" "$values_on" >"$tmp_dir/upflags-$config.json" ||
    fail "could not evaluate the $config host Tailscale up flags"
  grep -q -- "--hostname=$config" "$tmp_dir/upflags-$config.json" ||
    fail "flags-on $config does not name the host node $config"
done
for config in anix awsl; do
  jq_cli -e --arg c "$config" '
    def rawHcli:
      ((.packageNames | map(select(
        . == "hcli" or . == "ida-hcli"
        or (test("^(ida-)?hcli-") and . != "hcli-with-sops")
      ))) | length == 0)
      and ((.packagePnames | map(select(. == "hcli" or . == "ida-hcli"))) | length == 0);
    (.[$c].hm.packageNames | index("hcli-with-sops") != null)
    and (.[$c].hm | rawHcli)
  ' "$values_on" >/dev/null ||
    fail "flags-on $config does not install only the hcli-with-sops wrapper"
done
for i in "${!mac_configs[@]}"; do
  config=${mac_configs[$i]}
  key=${mac_keys[$i]}
  jq_cli -e --arg k "$key" '.[$k].sopsNames | index("hcli-api-key") != null' \
    "$values_on" >/dev/null ||
    fail "$config flags-on does not declare sops.secrets.hcli-api-key"
  [[ $(jq_cli -r --arg k "$key" '.[$k].sopsModes["hcli-api-key"]' "$values_on") == "0400" ]] ||
    fail "$config flags-on does not set hcli-api-key mode 0400"
  [[ $(jq_cli -r --arg k "$key" '.[$k].sopsOwners["hcli-api-key"]' "$values_on") == "amac" ]] ||
    fail "$config flags-on does not own hcli-api-key by amac"
  jq_cli -e --arg k "$key" '.[$k].sopsNames | index("apify-api-key") != null' \
    "$values_on" >/dev/null ||
    fail "$config flags-on does not declare sops.secrets.apify-api-key"
  [[ $(jq_cli -r --arg k "$key" '.[$k].sopsModes["apify-api-key"]' "$values_on") == "0400" ]] ||
    fail "$config flags-on does not set apify-api-key mode 0400"
  [[ $(jq_cli -r --arg k "$key" '.[$k].sopsOwners["apify-api-key"]' "$values_on") == "amac" ]] ||
    fail "$config flags-on does not own apify-api-key by amac"
  jq_cli -e --arg k "$key" '
    def rawHcli:
      ((.packageNames | map(select(
        . == "hcli" or . == "ida-hcli"
        or (test("^(ida-)?hcli-") and . != "hcli-with-sops")
      ))) | length == 0)
      and ((.packagePnames | map(select(. == "hcli" or . == "ida-hcli"))) | length == 0);
    (.[$k].hm.packageNames | index("hcli-with-sops") != null)
    and (.[$k].hm | rawHcli)
  ' "$values_on" >/dev/null ||
    fail "$config flags-on does not install only the hcli-with-sops wrapper"
done
for config in anix awsl; do
  for key in services.rex.tailscale.authKeyFile services.tailscale.authKeyFile; do
    case $key in
      services.rex.tailscale.authKeyFile) query=".$config.rex.tailscale.authKeyFile" ;;
      services.tailscale.authKeyFile) query=".$config.tailscale.authKeyFile" ;;
    esac
    value=$(jq_cli -er "$query" "$values_on") ||
      fail "could not evaluate $config $key"
    grep -q 'tailscale-authkey' <<<"$value" ||
      fail "flags-on $config $key does not use the sops key"
  done
done
for i in "${!mac_configs[@]}"; do
  config=${mac_configs[$i]}
  key=${mac_keys[$i]}
  [[ $(jq_cli -r --arg k "$key" '.[$k].hm.allRex' "$values_on") == true ]] ||
    fail "$config flags-on does not enable programs.rex"
  for label in anix-rex-login anix-rex-retry anix-rex-ttt anix-rex-float-omo; do
    jq_cli -e --arg k "$key" --arg label "$label" \
      '.[$k].agents | index($label) != null' "$values_on" >/dev/null ||
      fail "$config flags-on does not install the Rex $label agent"
  done
  [[ $(jq_cli -r --arg k "$key" '.[$k].tailscale.enable' "$values_on") == true ]] ||
    fail "$config flags-on does not enable services.tailscale"
  [[ $(jq_cli -r --arg k "$key" '.[$k].tailscale.daemon' "$values_on") == true ]] ||
    fail "$config flags-on does not install the Tailscale launchd daemon"
  jq_cli -er --arg k "$key" '.[$k].power' "$values_on" \
    >"$tmp_dir/power-on-$config.sh" ||
    fail "could not evaluate the $config flags-on power activation"
  grep -q 'disablesleep 1' "$tmp_dir/power-on-$config.sh" ||
    fail "$config flags-on does not keep the lid awake"
  jq_cli -e --arg k "$key" '.[$k].casks | index("tailscale-app") == null' \
    "$values_on" >/dev/null ||
    fail "$config flags-on still installs the tailscale-app cask"
done

values_no_hcli_key="$tmp_dir/values-no-hcli-key.json"
echo "==> nix eval (flags on, secrets without hcli-api-key)"
for config in anix awsl; do
  jq_cli -e --arg c "$config" '
    .[$c].sops.names != null
    and (.[$c].sops.names | index("hcli-api-key") == null)
    and (.[$c].sops.names | index("apify-api-key") == null)
    and (.[$c].sops.names | index("mac-builder-key") != null)
  ' "$values_no_hcli_key" >/dev/null ||
    fail "$config declares hcli-api-key when the secrets file lacks it"
done
for i in "${!mac_configs[@]}"; do
  config=${mac_configs[$i]}
  key=${mac_keys[$i]}
  jq_cli -e --arg k "$key" '
    .[$k].sopsNames != null
    and (.[$k].sopsNames | index("hcli-api-key") == null)
    and (.[$k].sopsNames | index("apify-api-key") == null)
    and (.[$k].sopsNames | index("mac-builder-key") != null)
  ' "$values_no_hcli_key" >/dev/null ||
    fail "$config declares hcli-api-key when the secrets file lacks it"
done

# Each feature must follow its own flag, not just the both-on/both-off pair.
values_ts="$tmp_dir/values-ts.json"
echo "==> nix eval (tailscale on, rex off)"
for config in anix awsl; do
  [[ $(jq_cli -r ".$config.tailscale.enable" "$values_ts") == true ]] ||
    fail "$config tailscale=true, rex=false does not enable host Tailscale"
  [[ $(jq_cli -r ".$config.rex.enable" "$values_ts") == false ]] ||
    fail "$config tailscale=true, rex=false enables Rex"
done
for i in "${!mac_configs[@]}"; do
  config=${mac_configs[$i]}
  key=${mac_keys[$i]}
  jq_cli -e --arg k "$key" \
    '.[$k].agents | index("anix-rex-login") == null and index("anix-rex-retry") == null and index("anix-rex-ttt") == null and index("anix-rex-float-omo") == null' \
    "$values_ts" >/dev/null ||
    fail "$config tailscale=true, rex=false installs a Rex LaunchAgent"
  [[ $(jq_cli -r --arg k "$key" '.[$k].tailscale.enable' "$values_ts") == true ]] ||
    fail "$config tailscale=true, rex=false does not enable services.tailscale"
  [[ $(jq_cli -r --arg k "$key" '.[$k].tailscale.daemon' "$values_ts") == true ]] ||
    fail "$config tailscale=true, rex=false omits the Tailscale launchd daemon"
  jq_cli -e --arg k "$key" '.[$k].casks | index("tailscale-app") == null' \
    "$values_ts" >/dev/null ||
    fail "$config tailscale=true, rex=false installs the Tailscale cask"
  jq_cli -e --arg k "$key" \
    '.[$k].hm.count > 0 and (.[$k].hm.anyRex | not)' "$values_ts" >/dev/null ||
    fail "$config tailscale=true, rex=false enables programs.rex"
done
values_app="$tmp_dir/values-app.json"
echo "==> nix eval (tailscale app backend)"
for i in "${!mac_configs[@]}"; do
  config=${mac_configs[$i]}
  key=${mac_keys[$i]}
  [[ $(jq_cli -r --arg k "$key" '.[$k].tailscale.enable' "$values_app") == false ]] ||
    fail "$config app backend enables services.tailscale"
  [[ $(jq_cli -r --arg k "$key" '.[$k].tailscale.daemon' "$values_app") == false ]] ||
    fail "$config app backend installs the Tailscale launchd daemon"
  jq_cli -e --arg k "$key" '.[$k].casks | index("tailscale-app") == null' \
    "$values_app" >/dev/null ||
    fail "$config app backend still installs the tailscale-app cask"
  jq_cli -e --arg k "$key" '.[$k].sopsNames | index("tailscale-authkey") == null' \
    "$values_app" >/dev/null ||
    fail "$config app backend declares sops.secrets.tailscale-authkey"
  jq_cli -er --arg k "$key" '.[$k].power' "$values_app" \
    >"$tmp_dir/power-app-$config.sh" ||
    fail "could not evaluate the $config app power activation"
  grep -q 'disablesleep 1' "$tmp_dir/power-app-$config.sh" ||
    fail "$config app backend does not keep the lid awake"
  for label in anix-rex-login anix-rex-retry anix-rex-ttt anix-rex-float-omo; do
    jq_cli -e --arg k "$key" --arg label "$label" \
      '.[$k].agents | index($label) != null' "$values_app" >/dev/null ||
      fail "$config app backend omits the Rex $label agent"
  done
done
values_rex="$tmp_dir/values-rex.json"
echo "==> nix eval (tailscale off, rex on)"
for config in anix awsl; do
  [[ $(jq_cli -r ".$config.tailscale.enable" "$values_rex") == false ]] ||
    fail "$config tailscale=false, rex=true enables host Tailscale"
  [[ $(jq_cli -r ".$config.rex.enable" "$values_rex") == true ]] ||
    fail "$config tailscale=false, rex=true does not enable Rex"
done
for i in "${!mac_configs[@]}"; do
  config=${mac_configs[$i]}
  key=${mac_keys[$i]}
  jq_cli -e --arg k "$key" \
    '.[$k].agents | index("anix-rex-login") != null and index("anix-rex-retry") != null and index("anix-rex-ttt") != null and index("anix-rex-float-omo") != null' \
    "$values_rex" >/dev/null ||
    fail "$config tailscale=false, rex=true omits a Rex LaunchAgent"
  [[ $(jq_cli -r --arg k "$key" '.[$k].tailscale.enable' "$values_rex") == false ]] ||
    fail "$config tailscale=false, rex=true enables services.tailscale"
  [[ $(jq_cli -r --arg k "$key" '.[$k].tailscale.daemon' "$values_rex") == false ]] ||
    fail "$config tailscale=false, rex=true installs the Tailscale launchd daemon"
  jq_cli -e --arg k "$key" '.[$k].casks | index("tailscale-app") == null' \
    "$values_rex" >/dev/null ||
    fail "$config tailscale=false, rex=true installs the Tailscale cask"
  jq_cli -e --arg k "$key" '.[$k].hm.allRex' "$values_rex" >/dev/null ||
    fail "$config tailscale=false, rex=true disables programs.rex"
done

echo "==> host.toml key list"
allowed=$(sed -n '/allowed = \[/,/\];/p' "$repo_root/flake.nix")
struct=$(sed -n '/pub struct HostFlags/,/^}/p' "$repo_root/pkgs/anix-cli/src/host.rs")
[[ -n $allowed && -n $struct ]] || fail "could not read the host flag definitions"
for key in tailscale rex; do
  grep -q "\"$key\"" <<<"$allowed" ||
    fail "flake.nix allowed host flags do not include $key"
  grep -q "pub $key: bool" <<<"$struct" ||
    fail "host.rs HostFlags do not include $key"
done
grep -q '"tailscaleBackend"' <<<"$allowed" ||
  fail "flake.nix allowed host flags do not include tailscaleBackend"
grep -q 'pub tailscale_backend: Option<TailscaleBackend>' <<<"$struct" ||
  fail "host.rs HostFlags do not include tailscale_backend"

echo "==> Rex build number"
rex_build=$(sed -n 's/.*version = ".*-\([0-9][0-9]*\)";/\1/p' "$repo_root/pkgs/rex-app/default.nix" | head -n 1)
[[ -n $rex_build ]] || fail "could not read the pinned Rex build from pkgs/rex-app/default.nix"
grep -Eq "const MIN_VERSION: u(32|64) = $rex_build;" "$repo_root/pkgs/anix-cli/src/rex_mac.rs" ||
  fail "pkgs/rex-app is build $rex_build but MIN_VERSION does not match"

check_fragment() {
  local name=$1 values=$2 key=$3 field=$4 file=$5
  printf '#!/usr/bin/env bash\n' >"$file"
  jq_cli -er --arg k "$key" ".[\$k].$field" "$values" >>"$file" ||
    fail "could not evaluate the $name activation fragment"
  bash_syntax_check "$file" || fail "syntax error in the $name activation fragment"
  shellcheck_cmd -s bash "$file" || fail "shellcheck failed for the $name activation fragment"
}

# Run the generated Rex.app install block, not just its text. The first mkdir
# succeeds on a free lock; a second unconditional mkdir would exit before the
# stage path and leave every activation without an app. Run through the real
# ditto/chown/chmod/restore/mv path and require the installed Info.plist, so an
# early `exit 0` after the lock cannot pass either. With an `installed` version,
# also assert whether the version rule updates (`yes`) or leaves the app alone
# (`no`), so the "keep in step" comment is tested rather than trusted.
check_rex_lock() {
  local config=$1 fragment=$2 dir=$3
  local installed=${4-} update=${5-yes}
  local apps="$dir/rex-apps-$config" probe="$dir/rex-lock-$config.sh"
  local log="$dir/rex-lock-$config.log"
  rm -rf "$apps"
  mkdir -p "$apps"
  {
    printf '#!/usr/bin/env bash\nset -euo pipefail\napps=%q\n' "$apps"
    # Stubs for the macOS tools the block calls. `defaults` reports the
    # requested installed version (or nothing), `pgrep` says Rex is not
    # running, and `ditto` records that it ran and stages a bundle with the
    # Info.plist the activation later expects.
    if [[ -n $installed ]]; then
      printf 'defaults() { printf "%%s\\n" %q; }\n' "$installed"
    else
      printf '%s\n' 'defaults() { return 1; }'
    fi
    printf '%s\n' 'pgrep() { return 1; }'
    printf '%s\n' 'chown() { :; }'
    printf '%s\n' 'ditto() { if [ ! -d "$lock" ]; then echo "ditto ran without the staging lock" >&2; return 1; fi; mkdir -p "$2/Contents"; echo stub >"$2/Contents/Info.plist"; touch "$apps/ditto-ran"; }'
    sed -n '/^wanted=/,$p' "$fragment" |
      sed 's#/Applications#$apps#g;
           s#/usr/bin/defaults#defaults#g; s#/usr/bin/pgrep#pgrep#g;
           s#/usr/bin/ditto#ditto#g; s#/usr/bin/touch#touch#g;
           s#/usr/sbin/chown#chown#g;
           s#/bin/mkdir#mkdir#g; s#/bin/rmdir#rmdir#g;
           s#/usr/bin/find#find#g; s#/usr/bin/grep#grep#g;
           s#/usr/bin/tr#tr#g; s#/usr/bin/sort#sort#g; s#/usr/bin/tail#tail#g;
           s#/bin/chmod#chmod#g; s#/bin/mv#mv#g; s#/bin/rm#rm#g'
    if [[ $update == yes ]]; then
      printf '%s\n' '[[ -f "$apps/ditto-ran" ]] || { echo "Rex.app was not staged" >&2; exit 1; }'
      printf '%s\n' '[[ -f "$apps/Rex.app/Contents/Info.plist" ]] || { echo "Rex.app was not installed" >&2; exit 1; }'
    else
      printf '%s\n' '[[ ! -e "$apps/ditto-ran" ]] || { echo "Rex.app was staged although it is up to date" >&2; exit 1; }'
    fi
    printf '%s\n' '[[ ! -e "$apps/.Rex.app.lock" ]] || { echo "the Rex.app staging lock was left behind" >&2; exit 1; }'
    printf 'echo reached >"%s"\n' "$apps/reached"
  } >"$probe"
  bash -n "$probe" || fail "$config Rex lock probe is not valid shell"
  rm -f "$apps/reached"
  bash "$probe" >"$log" 2>&1 ||
    fail "$config Rex lock probe failed: $(tail -n 3 "$log")"
  [[ -f "$apps/reached" ]] ||
    fail "$config Rex app activation exits before acquiring the staging lock"
  if [[ $update == yes ]]; then
    [[ -f "$apps/Rex.app/Contents/Info.plist" ]] ||
      fail "$config Rex app activation did not install Rex.app"
  else
    [[ ! -e "$apps/ditto-ran" ]] ||
      fail "$config Rex app activation updated an up-to-date app"
  fi
  [[ ! -e "$apps/.Rex.app.lock" ]] ||
    fail "$config Rex app activation left the staging lock behind"
  rm -rf "$apps"
}

for i in "${!mac_configs[@]}"; do
  config=${mac_configs[$i]}
  key=${mac_keys[$i]}
  echo "==> activation fragment: $config"
  check_fragment "$config postActivation" "$values_on" "$key" postActivation \
    "$tmp_dir/macports-activation-$config.sh"
  check_fragment "$config Rex app install" "$values_on" "$key" launchd \
    "$tmp_dir/rex-app-activation-$config.sh"
  rex_fragment="$tmp_dir/rex-app-activation-$config.sh"
  grep -q 'Applications/Rex.app' "$rex_fragment" ||
    fail "$config Rex app install fragment does not install Rex.app"
  grep -q 'CFBundleVersion' "$rex_fragment" ||
    fail "$config Rex app install fragment does not compare CFBundleVersion"
  grep -Fq "tr -cs '0-9'" "$rex_fragment" ||
    fail "$config Rex app install fragment does not split the version into numbers"
  grep -Fq "grep -E '^[0-9]{1,6}$'" "$rex_fragment" ||
    fail "$config Rex app install fragment does not reject date-sized version components"
  grep -Fq 'sort -n' "$rex_fragment" ||
    fail "$config Rex app install fragment does not sort the version numerically"
  grep -Fq 'tail -n 1' "$rex_fragment" ||
    fail "$config Rex app install fragment does not take the largest version component"
  grep -Fq 'installed_text=$installed' "$rex_fragment" ||
    fail "$config Rex app install fragment does not keep the raw version for the date check"
  grep -Fq "grep -Eq '^[0-9]{7,}\$'" "$rex_fragment" ||
    fail "$config Rex app install fragment does not detect a date-sized version component"
  grep -Fq '[ "$installed" -lt 1000 ]' "$rex_fragment" ||
    fail "$config Rex app install fragment does not treat a date-sized version without a build as uninstalled"
  check_rex_lock "$config" "$rex_fragment" "$tmp_dir"
  # A date-sized component must not hide the build, and a date plus a tiny
  # suffix means no build: the first two keep the app, the third updates it.
  check_rex_lock "$config" "$rex_fragment" "$tmp_dir" "2275.20261204.1" no
  check_rex_lock "$config" "$rex_fragment" "$tmp_dir" "2275.20261204.0" no
  check_rex_lock "$config" "$rex_fragment" "$tmp_dir" "1.0.0-20261204" yes
done

# The no-key flags-on path is the needs_login fallback: sops is absent, so
# neither service may point at a nonexistent sops credential.
values_no_secrets="$tmp_dir/values-no-secrets.json"
echo "==> nix eval (flags on, no secrets)"
for config in anix awsl; do
  for key in services.rex.tailscale.authKeyFile services.tailscale.authKeyFile; do
    case $key in
      services.rex.tailscale.authKeyFile) query=".$config.rex.tailscale.authKeyFile" ;;
      services.tailscale.authKeyFile) query=".$config.tailscale.authKeyFile" ;;
    esac
    [[ $(jq_cli -r "$query" "$values_no_secrets") == null ]] ||
      fail "$config $key is set without a secrets file"
  done
  for service in services.rex.enable services.tailscale.enable; do
    case $service in
      services.rex.enable) query=".$config.rex.enable" ;;
      services.tailscale.enable) query=".$config.tailscale.enable" ;;
    esac
    [[ $(jq_cli -r "$query" "$values_no_secrets") == true ]] ||
      fail "$config $service is off without a secrets file"
  done
done
for i in "${!mac_configs[@]}"; do
  config=${mac_configs[$i]}
  key=${mac_keys[$i]}
  jq_cli -e --arg k "$key" '.[$k].hm.allRex' "$values_no_secrets" >/dev/null ||
    fail "$config flags-on disables programs.rex without a secrets file"
done

echo "==> bash -n scripts/*"
while IFS= read -r -d '' file; do
  bash -n "$file" || fail "syntax error in ${file#"$repo_root"/}"
done < <(find "$repo_root/scripts" -type f ! -name '*.ps1' ! -name '*.nix' -print0)

echo "==> bash -n .github/scripts"
while IFS= read -r -d '' file; do
  bash -n "$file" || fail "syntax error in ${file#"$repo_root"/}"
done < <(find "$repo_root/.github/scripts" -type f -name '*.sh' -print0)

echo "==> bash -n tests/e2e"
while IFS= read -r -d '' file; do
  bash -n "$file" || fail "syntax error in ${file#"$repo_root"/}"
done < <(find "$repo_root/tests/e2e" -type f \( -name '*.sh' -o -name '*.bash' -o -path '*/stubs/*' \) -print0)

echo "==> bats syntax tests/e2e"
shopt -s nullglob
bats_files=("$repo_root"/tests/e2e/*.bats)
shopt -u nullglob
(( ${#bats_files[@]} > 0 )) || fail "no tests/e2e/*.bats files found"
if command -v bats >/dev/null 2>&1; then
  for file in "${bats_files[@]}"; do
    bats --count "$file" >/dev/null || fail "bats parse error in ${file#"$repo_root"/}"
  done
else
  nix "${nix_flags[@]}" shell --inputs-from "$repo_root" "${tool_nixpkgs}#bats" -c \
    bash -c 'for file in "$@"; do bats --count "$file" >/dev/null || exit 1; done' _ \
    "${bats_files[@]}" ||
    fail "bats parse error in tests/e2e"
fi

echo "==> shellcheck home/default/rootshell/xdg-open"
shellcheck_cmd "$repo_root/home/default/rootshell/xdg-open" || fail "shellcheck failed for home/default/rootshell/xdg-open"

echo "==> shellcheck scripts/*"
while IFS= read -r -d '' file; do
  shellcheck_cmd "$file" || fail "shellcheck failed for ${file#"$repo_root"/}"
done < <(find "$repo_root/scripts" -maxdepth 2 -type f ! -name '*.ps1' ! -name '*.nix' -print0)

echo "==> shellcheck .github/scripts"
while IFS= read -r -d '' file; do
  shellcheck_cmd "$file" || fail "shellcheck failed for ${file#"$repo_root"/}"
done < <(find "$repo_root/.github/scripts" -type f -name '*.sh' -print0)

echo "==> bash -n install.sh and installer/*.sh"
bash -n "$repo_root/install.sh" || fail "syntax error in install.sh"
for file in "$repo_root/installer/install.sh" "$repo_root/installer/fallback.sh" "$repo_root/installer/stage.sh"; do
  bash -n "$file" || fail "syntax error in ${file#"$repo_root"/}"
done

echo "==> shellcheck install.sh and installer/*.sh"
for file in "$repo_root/install.sh" "$repo_root/installer/install.sh" "$repo_root/installer/fallback.sh" "$repo_root/installer/stage.sh"; do
  shellcheck_cmd "$file" || fail "shellcheck failed for ${file#"$repo_root"/}"
done

echo "==> pwsh parse install.ps1, installer/windows/stage.ps1, and .github/scripts/*.ps1"
# Only PowerShell 7 is available here. Reject the common 7-only AST nodes and
# the null-coalescing operators below; this is a heuristic, not a 5.1 runtime.
if command -v pwsh >/dev/null 2>&1; then
  pwsh_bin=pwsh
else
  pwsh_bin=""
fi
ps_parse='$files = @("install.ps1", "installer/windows/stage.ps1") + @(Get-ChildItem -Path ".github/scripts" -Filter "*.ps1" | ForEach-Object { $_.FullName }); foreach ($file in $files) { $e = $null; $t = $null; $ast = [System.Management.Automation.Language.Parser]::ParseFile((Resolve-Path $file), [ref]$t, [ref]$e); if ($e) { $e | ForEach-Object { Write-Error ($file + ": " + $_) }; exit 1 }; $bad = $ast.FindAll({ param($n) $n.GetType().Name -match "TernaryExpressionAst|PipelineChainAst|NullConditionalExpressionAst" }, $true); if ($bad) { $bad | ForEach-Object { Write-Error ("PowerShell 7-only syntax in " + $file + ": " + $_.Extent.Text) }; exit 1 } }'
if [[ -n $pwsh_bin ]]; then
  "$pwsh_bin" -NoProfile -Command "$ps_parse" ||
    fail "PowerShell parse failed for install.ps1, stage.ps1, or .github/scripts/*.ps1"
else
  nix "${nix_flags[@]}" shell --inputs-from "$repo_root" "${tool_nixpkgs}#powershell" -c \
    pwsh -NoProfile -Command "$ps_parse" ||
    fail "PowerShell parse failed for install.ps1, stage.ps1, or .github/scripts/*.ps1"
fi

# PowerShell 7's null-coalescing operators parse as ordinary binary or
# assignment nodes, so the AST filter above does not catch them.
if grep -Fq '??' "$repo_root/install.ps1" ||
  grep -Fq '??' "$repo_root/installer/windows/stage.ps1"; then
  fail "install.ps1 or stage.ps1 uses PowerShell 7-only ?? or ??= syntax"
fi

echo "==> install.ps1 elevation flags"
grep -Fq "if (\$NoTailscale) { \$forward += '-NoTailscale' }" "$repo_root/install.ps1" ||
  fail "install.ps1 drops -NoTailscale when it elevates"
grep -Fq "if (\$AuthKeyFile -and -not \$NoTailscale) { \$forward += @('-AuthKeyFile', \$AuthKeyFile) }" "$repo_root/install.ps1" ||
  fail "install.ps1 drops or forwards -AuthKeyFile under -NoTailscale when it elevates"
grep -Fq "if (\$Yes) { \$forward += '-Yes' }" "$repo_root/install.ps1" ||
  fail "install.ps1 drops -Yes when it elevates"
grep -Fq "if (\$NoMac) { \$forward += '-NoMac' }" "$repo_root/install.ps1" ||
  fail "install.ps1 drops -NoMac when it elevates"
grep -Fq 'ANIX_TAILSCALE_KEY_FILE=' "$repo_root/install.ps1" ||
  fail "install.ps1 does not pass -AuthKeyFile into the WSL install"
staging=$'if ($AuthKeyFile -and -not $NoTailscale) {\n    if (-not (Test-Path -LiteralPath $AuthKeyFile -PathType Leaf)) {\n      Fail "-AuthKeyFile $AuthKeyFile does not exist or is not a file"\n    }\n    $AuthKeyFile = (Resolve-Path -LiteralPath $AuthKeyFile).ProviderPath\n    try {\n      $stagedKey = New-RestrictedKeyFile (Read-TailscaleKeyBytes $AuthKeyFile)\n      $AuthKeyFile = $stagedKey\n    } catch {\n      Fail "could not stage the Tailscale key for elevation: $($_.Exception.Message)"\n    }\n  }'
grep -Fq "$staging" "$repo_root/install.ps1" ||
  fail "install.ps1 does not stage the key inside the elevation guard"
grep -Fq 'if ($stagedKey) { Remove-KeyFile $stagedKey }' "$repo_root/install.ps1" ||
  fail "install.ps1 does not remove the staged key after elevation"
grep -Fq "New-ScheduledTaskPrincipal -UserId \$identity.User.Value -LogonType Interactive -RunLevel Highest" "$repo_root/install.ps1" ||
  fail "install.ps1 KeepAlive task is not registered at highest run level"
grep -Fq "Enable-ScheduledTask -TaskName 'anix-wsl'" "$repo_root/install.ps1" ||
  fail "install.ps1 does not enable the anix-wsl logon task"
grep -Fq "if (\$NoTailscale) { \$install += '--no-tailscale' }" "$repo_root/install.ps1" ||
  fail "install.ps1 drops -NoTailscale from the install command"
grep -Fq '$installEnv += "ANIX_TAILSCALE_KEY_FILE=' "$repo_root/install.ps1" ||
  fail "install.ps1 drops -AuthKeyFile from the install command"
image_url=$(grep -o 'https://github.com/nix-community/NixOS-WSL/releases/download/[^"]*' \
  "$repo_root/pkgs/anix-cli/src/wsl.rs" | head -1 || true)
image_sha=$(sed -n 's/.*const IMAGE_SHA: &str = "\([0-9a-f]*\)".*/\1/p' \
  "$repo_root/pkgs/anix-cli/src/wsl.rs" || true)
[[ -n $image_url && -n $image_sha ]] || fail "wsl.rs image pin is missing"
grep -Fq "$image_url" "$repo_root/install.ps1" ||
  fail "install.ps1 image URL drifts from wsl.rs"
grep -Fq "$image_sha" "$repo_root/install.ps1" ||
  fail "install.ps1 image SHA drifts from wsl.rs"
grep -Fq '$text = if ($bytes.Length -ge 2 -and $bytes[0] -eq 0) {' "$repo_root/install.ps1" ||
  fail "install.ps1 does not detect a BOM-less big-endian UTF-16 key"
grep -Fq '[Text.Encoding]::BigEndianUnicode.GetString($bytes)' "$repo_root/install.ps1" ||
  fail "install.ps1 does not decode a BOM-less big-endian UTF-16 key"

echo "==> cargo test pkgs/brew-shim"
cargo_cli test --quiet --manifest-path "$repo_root/pkgs/brew-shim/Cargo.toml" ||
  fail "brew-shim tests failed"

echo "==> cargo test pkgs/anix-cli"
cargo_cli test --quiet --manifest-path "$repo_root/pkgs/anix-cli/Cargo.toml" ||
  fail "anix-cli tests failed"

echo "==> cargo test pkgs/rex-anix-blocks"
cargo_cli test --quiet --manifest-path "$repo_root/pkgs/rex-anix-blocks/Cargo.toml" ||
  fail "rex-anix-blocks tests failed"

echo "==> cargo test pkgs/rex-anix-blocks/vendor/rex-block"
CARGO_TARGET_DIR="$tmp_dir/rex-block-target" cargo_cli test --quiet --locked \
  --manifest-path "$repo_root/pkgs/rex-anix-blocks/vendor/rex-block/Cargo.toml" ||
  fail "rex-block tests failed"

run_docs_checks


echo "==> OpenCode plugin layout"
opencode_nix="$repo_root/home/default/opencode/default.nix"
for rel in \
  rex-status/core.js rex-status/tui.js \
  rex-resume/index.js rex-resume/osc.js rex-resume/tui.js \
  rex-session-env/core.js rex-session-env/index.js \
  scrollbar-orientation/core.js scrollbar-orientation/tui.js \
  compaction-auto-hide/core.js compaction-auto-hide/tui.js \
  herdr-opencode/tui.js; do
  grep -Fq "install_config \${./$rel}" "$opencode_nix" ||
    fail "OpenCode plugin $rel is not installed as a real file"
  ! grep -Fq "\"opencode/$rel\".source" "$opencode_nix" ||
    fail "OpenCode plugin $rel is a per-file store symlink; relative imports break"
done

echo "==> node --test pkgs/opencode-dcp-fix"
if command -v node >/dev/null 2>&1; then
  node --test "$repo_root"/pkgs/opencode-dcp-fix/test/*.test.mjs || fail "opencode-dcp-fix tests failed"
else
  nix "${nix_flags[@]}" shell --inputs-from "$repo_root" "${tool_nixpkgs}#nodejs" -c \
    node --test "$repo_root"/pkgs/opencode-dcp-fix/test/*.test.mjs || fail "opencode-dcp-fix tests failed"
fi

echo "==> node --test tests/opencode"
if command -v node >/dev/null 2>&1; then
  node --test "$repo_root"/tests/opencode/*.test.mjs || fail "OpenCode Rex tests failed"
else
  nix "${nix_flags[@]}" shell --inputs-from "$repo_root" "${tool_nixpkgs}#nodejs" -c \
    node --test "$repo_root"/tests/opencode/*.test.mjs || fail "OpenCode Rex tests failed"
fi

echo "==> apw adapter self-test"
cargo_cli run --quiet --manifest-path "$repo_root/pkgs/anix-cli/Cargo.toml" -- apw self-test ||
  fail "apw adapter self-test failed"

run_typos_check


echo "check: ok"
