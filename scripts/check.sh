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
# The absent host.toml must genuinely disable both features; an eval alone
# would also pass if the flags were hard-coded on.
[[ $(nix "${nix_flags[@]}" eval --json \
  ".#nixosConfigurations.anix.config.services.rex.enable") == false ]] ||
  fail "flags-off anix enables services.rex"
[[ $(nix "${nix_flags[@]}" eval --json \
  ".#nixosConfigurations.anix.config.services.tailscale.enable") == false ]] ||
  fail "flags-off anix enables services.tailscale"
for config in amac amac-intel; do
  agents=$(nix "${nix_flags[@]}" eval --json \
    ".#darwinConfigurations.$config.config.launchd.user.agents")
  [[ $agents != *'"anix-rex-login":'* && $agents != *'"anix-rex-retry":'* ]] ||
    fail "$config flags-off installs a Rex LaunchAgent"
  [[ $(nix "${nix_flags[@]}" eval --json \
    --apply 'users: builtins.length (builtins.attrNames users) > 0 && builtins.all (u: !users.${u}.programs.rex.enable) (builtins.attrNames users)' \
    ".#darwinConfigurations.$config.config.home-manager.users") == true ]] ||
    fail "$config flags-off enables programs.rex"
  launchd=$(nix "${nix_flags[@]}" eval --raw \
    ".#darwinConfigurations.$config.config.system.activationScripts.launchd.text")
  [[ $launchd != *'Applications/Rex.app'* ]] ||
    fail "$config flags-off activates the Rex app"
  post=$(nix "${nix_flags[@]}" eval --raw \
    ".#darwinConfigurations.$config.config.system.activationScripts.postActivation.text")
  printf '#!/usr/bin/env bash\n%s\n' "$post" >"$tmp_dir/post-off-$config.sh"
  grep -Eq '/bin/rm -f .*anix-rex-login\.plist' "$tmp_dir/post-off-$config.sh" ||
    fail "$config flags-off does not remove the login plist"
  grep -Eq '^[[:space:]]*"/Users/.*anix-rex-retry\.plist"' \
    "$tmp_dir/post-off-$config.sh" ||
    fail "$config flags-off does not remove the retry plist"
  bash -n "$tmp_dir/post-off-$config.sh" ||
    fail "$config flags-off postActivation has a syntax error"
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

# The git flake cannot see `local/`, so every eval above runs with both host
# flags off and never forces `mkIf rexEnabled`/`tailscaleEnabled`. Evaluate a
# copy with both on; this is the fresh-install path.
echo "==> nix eval with host flags on"
flags_tree="$tmp_dir/flags-on"
mkdir -p "$flags_tree"
tar -C "$repo_root" \
  --exclude=./.git --exclude=./local --exclude=./.slim \
  --exclude=./result --exclude=./result-* --exclude='./pkgs/*/target' --exclude='./pkgs/*/target/*' \
  --exclude=./node_modules -cf - . | tar -xf - -C "$flags_tree" ||
  fail "could not copy the tree for the flags-on eval"
mkdir -p "$flags_tree/local"
printf 'tailscale = true\nrex = true\n' >"$flags_tree/local/host.toml"
# The flags-on tree deliberately has no real secrets, but the sops module is
# gated on this file. The placeholder must not be zero bytes: the runtime
# treats a zero-byte file as an interrupted write and removes it, so an empty
# fixture would test a shape production never keeps.
mkdir -p "$flags_tree/local/secrets"
printf '# flags-on evaluation placeholder; never decrypted\n' \
  >"$flags_tree/local/secrets/secrets.yaml"
for config in nixosConfigurations.anix darwinConfigurations.amac darwinConfigurations.amac-intel; do
  echo "==> nix eval path: (flags on) $config"
  nix "${nix_flags[@]}" eval --raw \
    "path:$flags_tree#$config.config.system.build.toplevel.drvPath" >/dev/null ||
    fail "$config flags-on configuration eval failed"
done
[[ $(nix "${nix_flags[@]}" eval --json \
  "path:$flags_tree#nixosConfigurations.anix.config.services.rex.enable") == true ]] ||
  fail "flags-on anix does not enable services.rex"
[[ $(nix "${nix_flags[@]}" eval --json \
  "path:$flags_tree#nixosConfigurations.anix.config.services.tailscale.enable") == true ]] ||
  fail "flags-on anix does not enable services.tailscale"
[[ $(nix "${nix_flags[@]}" eval --raw \
  "path:$flags_tree#nixosConfigurations.anix.config.services.rex.socketPath") == "/run/rex/server.sock" ]] ||
  fail "flags-on anix does not use /run/rex/server.sock"
[[ $(nix "${nix_flags[@]}" eval --raw \
  "path:$flags_tree#nixosConfigurations.anix.config.services.rex.tailscale.hostname") == "anix-rex" ]] ||
  fail "flags-on anix does not name the Rex node anix-rex"
[[ $(nix "${nix_flags[@]}" eval --raw \
  "path:$flags_tree#nixosConfigurations.anix.config.services.rex.user") != "root" ]] ||
  fail "flags-on anix runs Rex as root"
[[ $(nix "${nix_flags[@]}" eval --raw \
  "path:$flags_tree#nixosConfigurations.anix.config.services.rex.socketMode") == "0660" ]] ||
  fail "flags-on anix does not use socket mode 0660"
[[ $(nix "${nix_flags[@]}" eval --raw \
  "path:$flags_tree#nixosConfigurations.anix.config.services.rex.group") == "rex" ]] ||
  fail "flags-on anix does not use the rex group"
[[ $(nix "${nix_flags[@]}" eval --raw \
  "path:$flags_tree#nixosConfigurations.anix.config.services.rex.environment.REX_CONFIG") == "/etc/rex/init.lua" ]] ||
  fail "flags-on anix does not point Rex at /etc/rex/init.lua"
[[ $(nix "${nix_flags[@]}" eval --json \
  "path:$flags_tree#nixosConfigurations.anix.config.wsl.wslConf.network.generateResolvConf") == false ]] ||
  fail "flags-on anix does not hand resolv.conf to tailscaled"
nix "${nix_flags[@]}" eval --json \
  "path:$flags_tree#nixosConfigurations.anix.config.services.resolved.settings.Resolve.DNS" >"$tmp_dir/dns.json" ||
  fail "could not evaluate the flags-on resolved DNS"
grep -q '10.255.255.254' "$tmp_dir/dns.json" ||
  fail "flags-on anix does not use the WSL DNS-tunnelling gateway"
grep -Eq '^const HOSTNAME: &str = "amac-rex";$' "$repo_root/pkgs/anix-cli/src/rex_mac.rs" ||
  fail "rex_mac HOSTNAME is not amac-rex"
[[ $(nix "${nix_flags[@]}" eval --json \
  "path:$flags_tree#nixosConfigurations.anix.config.services.rex.allowAnonymous") == false ]] ||
  fail "flags-on anix allows anonymous Rex clients"
[[ $(nix "${nix_flags[@]}" eval --json \
  "path:$flags_tree#nixosConfigurations.anix.config.services.rex.tailnetAllowIdentified") == false ]] ||
  fail "flags-on anix allows identified tailnet clients"
[[ $(nix "${nix_flags[@]}" eval --json \
  "path:$flags_tree#nixosConfigurations.anix.config.services.rex.tailscale.allowTailnetMembers") == false ]] ||
  fail "flags-on anix allows tailnet members into Rex"
nix "${nix_flags[@]}" eval --json \
  "path:$flags_tree#nixosConfigurations.anix.config.services.tailscale.extraUpFlags" >"$tmp_dir/upflags.json" ||
  fail "could not evaluate the host Tailscale up flags"
grep -q -- '--hostname=anix' "$tmp_dir/upflags.json" ||
  fail "flags-on anix does not name the host node anix"
nix "${nix_flags[@]}" eval --json \
  "path:$flags_tree#nixosConfigurations.anix.config.sops.secrets" >"$tmp_dir/sops.json" ||
  fail "could not evaluate the flags-on sops secrets"
grep -q '"tailscale-authkey"' "$tmp_dir/sops.json" ||
  fail "flags-on anix does not declare sops.secrets.tailscale-authkey"
[[ $(nix "${nix_flags[@]}" eval --raw \
  "path:$flags_tree#nixosConfigurations.anix.config.sops.secrets.tailscale-authkey.mode") == "0400" ]] ||
  fail "flags-on anix does not set tailscale-authkey mode 0400"
for key in services.rex.tailscale.authKeyFile services.tailscale.authKeyFile; do
  nix "${nix_flags[@]}" eval --json \
    "path:$flags_tree#nixosConfigurations.anix.config.$key" >"$tmp_dir/authkey.json" ||
    fail "could not evaluate anix $key"
  grep -q 'tailscale-authkey' "$tmp_dir/authkey.json" ||
    fail "flags-on anix $key does not use the sops key"
done
for config in amac amac-intel; do
  [[ $(nix "${nix_flags[@]}" eval --json \
    --apply 'users: builtins.length (builtins.attrNames users) > 0 && builtins.all (u: users.${u}.programs.rex.enable) (builtins.attrNames users)' \
    "path:$flags_tree#darwinConfigurations.$config.config.home-manager.users") == true ]] ||
    fail "$config flags-on does not enable programs.rex"
  nix "${nix_flags[@]}" eval --json \
    "path:$flags_tree#darwinConfigurations.$config.config.launchd.user.agents" >"$tmp_dir/agents-$config.json" ||
    fail "could not evaluate $config LaunchAgents"
  for label in anix-rex-login anix-rex-retry; do
    grep -q "\"$label\"" "$tmp_dir/agents-$config.json" ||
      fail "$config flags-on does not install the Rex $label agent"
  done
  nix "${nix_flags[@]}" eval --json \
    "path:$flags_tree#darwinConfigurations.$config.config.homebrew.casks" >"$tmp_dir/casks-$config.json" ||
    fail "could not evaluate $config Homebrew casks"
  grep -q '"tailscale-app"' "$tmp_dir/casks-$config.json" ||
    fail "$config flags-on does not install the tailscale-app cask"
done

# Each feature must follow its own flag, not just the both-on/both-off pair.
printf 'tailscale = true\nrex = false\n' >"$flags_tree/local/host.toml"
[[ $(nix "${nix_flags[@]}" eval --json \
  "path:$flags_tree#nixosConfigurations.anix.config.services.tailscale.enable") == true ]] ||
  fail "tailscale=true, rex=false does not enable host Tailscale"
[[ $(nix "${nix_flags[@]}" eval --json \
  "path:$flags_tree#nixosConfigurations.anix.config.services.rex.enable") == false ]] ||
  fail "tailscale=true, rex=false enables Rex"
for config in amac amac-intel; do
  agents=$(nix "${nix_flags[@]}" eval --json \
    "path:$flags_tree#darwinConfigurations.$config.config.launchd.user.agents")
  [[ $agents != *'"anix-rex-login":'* && $agents != *'"anix-rex-retry":'* ]] ||
    fail "$config tailscale=true, rex=false installs a Rex LaunchAgent"
  casks=$(nix "${nix_flags[@]}" eval --json \
    "path:$flags_tree#darwinConfigurations.$config.config.homebrew.casks")
  [[ $casks == *'"tailscale-app"'* ]] ||
    fail "$config tailscale=true, rex=false omits the Tailscale cask"
  [[ $(nix "${nix_flags[@]}" eval --json \
    --apply 'users: builtins.length (builtins.attrNames users) > 0 && builtins.all (u: !users.${u}.programs.rex.enable) (builtins.attrNames users)' \
    "path:$flags_tree#darwinConfigurations.$config.config.home-manager.users") == true ]] ||
    fail "$config tailscale=true, rex=false enables programs.rex"
done
printf 'tailscale = false\nrex = true\n' >"$flags_tree/local/host.toml"
[[ $(nix "${nix_flags[@]}" eval --json \
  "path:$flags_tree#nixosConfigurations.anix.config.services.tailscale.enable") == false ]] ||
  fail "tailscale=false, rex=true enables host Tailscale"
[[ $(nix "${nix_flags[@]}" eval --json \
  "path:$flags_tree#nixosConfigurations.anix.config.services.rex.enable") == true ]] ||
  fail "tailscale=false, rex=true does not enable Rex"
for config in amac amac-intel; do
  agents=$(nix "${nix_flags[@]}" eval --json \
    "path:$flags_tree#darwinConfigurations.$config.config.launchd.user.agents")
  [[ $agents == *'"anix-rex-login":'* && $agents == *'"anix-rex-retry":'* ]] ||
    fail "$config tailscale=false, rex=true omits a Rex LaunchAgent"
  casks=$(nix "${nix_flags[@]}" eval --json \
    "path:$flags_tree#darwinConfigurations.$config.config.homebrew.casks")
  [[ $casks != *'"tailscale-app"'* ]] ||
    fail "$config tailscale=false, rex=true installs the Tailscale cask"
  [[ $(nix "${nix_flags[@]}" eval --json \
    --apply 'users: builtins.length (builtins.attrNames users) > 0 && builtins.all (u: users.${u}.programs.rex.enable) (builtins.attrNames users)' \
    "path:$flags_tree#darwinConfigurations.$config.config.home-manager.users") == true ]] ||
    fail "$config tailscale=false, rex=true disables programs.rex"
done
printf 'tailscale = true\nrex = true\n' >"$flags_tree/local/host.toml"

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

echo "==> Rex build number"
rex_build=$(sed -n 's/.*version = ".*-\([0-9][0-9]*\)";/\1/p' "$repo_root/pkgs/rex-app/default.nix" | head -n 1)
[[ -n $rex_build ]] || fail "could not read the pinned Rex build from pkgs/rex-app/default.nix"
grep -Eq "const MIN_VERSION: u(32|64) = $rex_build;" "$repo_root/pkgs/anix-cli/src/rex_mac.rs" ||
  fail "pkgs/rex-app is build $rex_build but MIN_VERSION does not match"

# nix-darwin runs the activation script under `stdenv.shell` (nixpkgs bash),
# not macOS `/bin/bash` 3.2, so parse with the same modern bash the script is
# actually executed with.
bash_syntax_check() {
  bash -n "$1"
}
check_fragment() {
  local name=$1 expr=$2 file=$3
  printf '#!/usr/bin/env bash\n' >"$file"
  nix "${nix_flags[@]}" eval --raw "path:$flags_tree#$expr" >>"$file" ||
    fail "could not evaluate the $name activation fragment"
  bash_syntax_check "$file" || fail "syntax error in the $name activation fragment"
  if command -v shellcheck >/dev/null 2>&1; then
    shellcheck -s bash "$file" || fail "shellcheck failed for the $name activation fragment"
  else
    nix "${nix_flags[@]}" shell --inputs-from "$repo_root" nixpkgs#shellcheck -c \
      shellcheck -s bash "$file" || fail "shellcheck failed for the $name activation fragment"
  fi
}

# Run the generated Rex.app install block, not just its text. The first mkdir
# succeeds on a free lock; a second unconditional mkdir would exit before the
# stage path and leave every activation without an app. Run through the real
# ditto/chown/chmod/restore/mv path and require the installed Info.plist, so an
# early `exit 0` after the lock cannot pass either.
check_rex_lock() {
  local config=$1 fragment=$2 dir=$3
  local apps="$dir/rex-apps-$config" probe="$dir/rex-lock-$config.sh"
  local log="$dir/rex-lock-$config.log"
  rm -rf "$apps"
  mkdir -p "$apps"
  {
    printf '#!/usr/bin/env bash\nset -eu\napps=%q\n' "$apps"
    # Stubs for the macOS tools the block calls. `defaults` reports no
    # installed version, `pgrep` says Rex is not running, and `ditto` stages a
    # bundle with the Info.plist the activation later expects.
    printf '%s\n' 'defaults() { return 1; }'
    printf '%s\n' 'pgrep() { return 1; }'
    printf '%s\n' 'chown() { :; }'
    printf '%s\n' 'ditto() { mkdir -p "$2/Contents"; echo stub >"$2/Contents/Info.plist"; }'
    sed -n '/^wanted=/,$p' "$fragment" |
      sed 's#/Applications#$apps#g;
           s#/usr/bin/defaults#defaults#g; s#/usr/bin/pgrep#pgrep#g;
           s#/usr/bin/ditto#ditto#g; s#/usr/bin/touch#touch#g;
           s#/usr/sbin/chown#chown#g;
           s#/bin/mkdir#mkdir#g; s#/bin/rmdir#rmdir#g;
           s#/usr/bin/find#find#g; s#/usr/bin/grep#grep#g;
           s#/usr/bin/tr#tr#g; s#/usr/bin/sort#sort#g; s#/usr/bin/tail#tail#g;
           s#/bin/chmod#chmod#g; s#/bin/mv#mv#g; s#/bin/rm#rm#g'
    printf '%s\n' '[[ -f "$apps/Rex.app/Contents/Info.plist" ]] || { echo "Rex.app was not installed" >&2; exit 1; }'
    printf '%s\n' '[[ ! -e "$apps/.Rex.app.lock" ]] || { echo "the Rex.app staging lock was left behind" >&2; exit 1; }'
    printf 'echo reached >"%s"\n' "$apps/reached"
  } >"$probe"
  bash -n "$probe" || fail "$config Rex lock probe is not valid shell"
  rm -f "$apps/reached"
  bash "$probe" >"$log" 2>&1 ||
    fail "$config Rex lock probe failed: $(tail -n 3 "$log")"
  [[ -f "$apps/reached" ]] ||
    fail "$config Rex app activation exits before acquiring the staging lock"
  [[ -f "$apps/Rex.app/Contents/Info.plist" ]] ||
    fail "$config Rex app activation did not install Rex.app"
  [[ ! -e "$apps/.Rex.app.lock" ]] ||
    fail "$config Rex app activation left the staging lock behind"
  rm -rf "$apps"
}

for config in amac amac-intel; do
  echo "==> activation fragment: $config"
  check_fragment "$config postActivation" \
    "darwinConfigurations.$config.config.system.activationScripts.postActivation.text" \
    "$tmp_dir/macports-activation-$config.sh"
  check_fragment "$config Rex app install" \
    "darwinConfigurations.$config.config.system.activationScripts.launchd.text" \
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
  check_rex_lock "$config" "$rex_fragment" "$tmp_dir"
done

# The no-key flags-on path is the needs_login fallback: sops is absent, so
# neither service may point at a nonexistent sops credential.
rm -f "$flags_tree/local/secrets/secrets.yaml"
nix "${nix_flags[@]}" eval --raw \
  "path:$flags_tree#nixosConfigurations.anix.config.system.build.toplevel.drvPath" >/dev/null ||
  fail "anix flags-on eval without secrets failed"
for key in services.rex.tailscale.authKeyFile services.tailscale.authKeyFile; do
  [[ $(nix "${nix_flags[@]}" eval --json \
    "path:$flags_tree#nixosConfigurations.anix.config.$key") == null ]] ||
    fail "anix $key is set without a secrets file"
done
for service in services.rex.enable services.tailscale.enable; do
  [[ $(nix "${nix_flags[@]}" eval --json \
    "path:$flags_tree#nixosConfigurations.anix.config.$service") == true ]] ||
    fail "anix $service is off without a secrets file"
done
for config in amac amac-intel; do
  nix "${nix_flags[@]}" eval --raw \
    "path:$flags_tree#darwinConfigurations.$config.config.system.build.toplevel.drvPath" >/dev/null ||
    fail "$config flags-on eval without secrets failed"
  [[ $(nix "${nix_flags[@]}" eval --json --apply \
    'users: builtins.length (builtins.attrNames users) > 0 && builtins.all (u: users.${u}.programs.rex.enable) (builtins.attrNames users)' \
    "path:$flags_tree#darwinConfigurations.$config.config.home-manager.users") == true ]] ||
    fail "$config flags-on disables programs.rex without a secrets file"
done

echo "==> bash -n scripts/*"
while IFS= read -r -d '' file; do
  bash -n "$file" || fail "syntax error in ${file#"$repo_root"/}"
done < <(find "$repo_root/scripts" -type f ! -name '*.ps1' -print0)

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
  nix "${nix_flags[@]}" shell --inputs-from "$repo_root" nixpkgs#bats -c \
    bash -c 'for file in "$@"; do bats --count "$file" >/dev/null || exit 1; done' _ \
    "${bats_files[@]}" ||
    fail "bats parse error in tests/e2e"
fi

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
# Only PowerShell 7 is available here. Reject the common 7-only AST nodes and
# the null-coalescing operators below; this is a heuristic, not a 5.1 runtime.
if command -v pwsh >/dev/null 2>&1; then
  pwsh_bin=pwsh
else
  pwsh_bin=""
fi
ps_parse='$e = $null; $t = $null; $ast = [System.Management.Automation.Language.Parser]::ParseFile((Resolve-Path "install.ps1"), [ref]$t, [ref]$e); if ($e) { $e | ForEach-Object { Write-Error $_ }; exit 1 }; $bad = $ast.FindAll({ param($n) $n.GetType().Name -match "TernaryExpressionAst|PipelineChainAst|NullConditionalExpressionAst" }, $true); if ($bad) { $bad | ForEach-Object { Write-Error "PowerShell 7-only syntax: $($_.Extent.Text)" }; exit 1 }'
if [[ -n $pwsh_bin ]]; then
  "$pwsh_bin" -NoProfile -Command "$ps_parse" ||
    fail "PowerShell parse failed for install.ps1"
else
  nix "${nix_flags[@]}" shell --inputs-from "$repo_root" nixpkgs#powershell -c \
    pwsh -NoProfile -Command "$ps_parse" ||
    fail "PowerShell parse failed for install.ps1"
fi

# PowerShell 7's null-coalescing operators parse as ordinary binary or
# assignment nodes, so the AST filter above does not catch them.
if grep -Fq '??' "$repo_root/install.ps1"; then
  fail "install.ps1 uses PowerShell 7-only ?? or ??= syntax"
fi

echo "==> install.ps1 elevation flags"
grep -Fq "if (\$NoTailscale) { \$forward += '-NoTailscale' }" "$repo_root/install.ps1" ||
  fail "install.ps1 drops -NoTailscale when it elevates"
grep -Fq "if (\$AuthKeyFile -and -not \$NoTailscale) { \$forward += @('-AuthKeyFile', \$AuthKeyFile) }" "$repo_root/install.ps1" ||
  fail "install.ps1 drops or forwards -AuthKeyFile under -NoTailscale when it elevates"
grep -Fq "if (\$Yes) { \$forward += '-Yes' }" "$repo_root/install.ps1" ||
  fail "install.ps1 drops -Yes when it elevates"
grep -Fq "if (\$Migrate) { \$forward += '-Migrate' }" "$repo_root/install.ps1" ||
  fail "install.ps1 drops -Migrate when it elevates"
grep -Fq "if (\$NoMac) { \$forward += '-NoMac' }" "$repo_root/install.ps1" ||
  fail "install.ps1 drops -NoMac when it elevates"
grep -Fq 'ANIX_TAILSCALE_KEY_FILE=' "$repo_root/install.ps1" ||
  fail "install.ps1 does not pass -AuthKeyFile into the WSL install"
staging=$'if ($AuthKeyFile -and -not $NoTailscale) {\n    if (-not (Test-Path -LiteralPath $AuthKeyFile -PathType Leaf)) {\n      Fail "-AuthKeyFile $AuthKeyFile does not exist or is not a file"\n    }\n    $AuthKeyFile = (Resolve-Path -LiteralPath $AuthKeyFile).ProviderPath\n    try {\n      $stagedKey = New-RestrictedKeyFile (Read-TailscaleKeyBytes $AuthKeyFile)\n      $AuthKeyFile = $stagedKey\n    } catch {\n      Fail "could not stage the Tailscale key for elevation: $($_.Exception.Message)"\n    }\n  }'
grep -Fq "$staging" "$repo_root/install.ps1" ||
  fail "install.ps1 does not stage the key inside the elevation guard"
grep -Fq 'if ($stagedKey) { Remove-KeyFile $stagedKey }' "$repo_root/install.ps1" ||
  fail "install.ps1 does not remove the staged key after elevation"
grep -Fq "if (\$NoTailscale) { \$flags += ' --no-tailscale' }" "$repo_root/install.ps1" ||
  fail "install.ps1 drops -NoTailscale from the migrate command"
grep -Fq '$keyEnv = " ANIX_TAILSCALE_KEY_FILE=' "$repo_root/install.ps1" ||
  fail "install.ps1 drops -AuthKeyFile from the migrate command"
grep -Fq '$text = if ($bytes.Length -ge 2 -and $bytes[0] -eq 0) {' "$repo_root/install.ps1" ||
  fail "install.ps1 does not detect a BOM-less big-endian UTF-16 key"
grep -Fq '[Text.Encoding]::BigEndianUnicode.GetString($bytes)' "$repo_root/install.ps1" ||
  fail "install.ps1 does not decode a BOM-less big-endian UTF-16 key"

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
docs/install.md 65 630
docs/migration.md 60 500
docs/operate.md 95 550
docs/editor.md 75 450
docs/troubleshooting.md 110 660
docs/how-it-works.md 200 1400
docs/rex.md 182 1400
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
