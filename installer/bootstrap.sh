#!/usr/bin/env bash
# Install Nix if missing, then run `anix install` from the public flake.
set -euo pipefail
if [[ ${EUID:-$(id -u)} -eq 0 ]]; then
  echo "error: run as your user, not root" >&2
  echo "sudo puts the checkout, keys, and secrets under /root" >&2
  exit 1
fi
usage() {
  cat <<'EOF'
Usage: installer/bootstrap.sh [options]

Installs Nix when missing, then runs `anix install`; options pass through.
EOF
}
die() { printf 'error: %s\n' "$*" >&2; exit 1; }
say() { printf '\n==> %s\n' "$*"; }
install_clt() {
  local marker=/tmp/.com.apple.dt.CommandLineTools.installondemand.in-progress
  local label
  sudo touch "$marker"
  trap 'sudo rm -f "$marker"' EXIT
  label=$(sudo softwareupdate -l 2>&1 |
    awk -F'Label: ' '/^\* Label: .*Command Line Tools/ {print $2; exit}' |
    sed 's/[[:space:]]*$//')
  [[ -n $label ]] || die "no Command Line Tools update found"
  sudo softwareupdate -i "$label" --verbose --agree-to-license
  sudo rm -f "$marker"
  trap - EXIT
}
case "${1:-}" in
  -h|--help) usage; exit 0 ;;
esac
os=$(uname -s)
dry_run=0
for arg in "$@"; do
  case $arg in
    --dry-run) dry_run=1 ;;
    --yes) ;;
  esac
done
is_wsl() {
  # Require a WSL kernel marker: a stray WSL_DISTRO_NAME on a plain Linux
  # host (CI) is not WSL.
  grep -qi microsoft /proc/version 2>/dev/null && return 0
  [[ -e /dev/vsock && -e /proc/sys/fs/binfmt_misc/WSLInterop ]]
}
is_wsl2() {
  # WSL2 always exposes /dev/vsock; WSL1 never does. A stock WSL1 kernel is
  # *-Microsoft, so the distro name and interop handler cannot outvote it.
  [[ -e /dev/vsock ]] && return 0
  local release
  release=$(uname -r)
  [[ $release == *-Microsoft ]] && return 1
  # A custom WSL2 kernel still has the distro name and interop handler.
  [[ -n ${WSL_DISTRO_NAME:-} && -e /proc/sys/fs/binfmt_misc/WSLInterop ]]
}
[[ $os == Darwin || $os == Linux ]] || die "unsupported operating system: $os"

# A plain Linux host is not a target: it would get a root Nix daemon and then a
# CLI with nothing to configure. Refuse before find_nix so no daemon lands. The
# fast e2e stub job is plain Linux but sets ANIX_E2E_SOURCE, and that escape
# keeps the stub honest without weakening the gate for a real host.
if [[ $os == Linux && ! -e /etc/NIXOS ]] && ! is_wsl &&
  [[ -z ${ANIX_E2E_SOURCE:-} ]]; then
  if [[ $dry_run -eq 1 ]]; then
    say "would require WSL2, NixOS, or macOS"
    exit 0
  fi
  die "run this on WSL2, NixOS, or macOS"
fi

# WSL1 cannot run the CLI: refuse before looking for Nix, so the failure names
# the fix instead of failing late at the import inside `anix install`. A dry
# run skips the gate and still prints the plan.
if [[ $os == Linux && ! -e /etc/NIXOS ]] && is_wsl && ! is_wsl2; then
  if [[ $dry_run -eq 1 ]]; then
    say "would require WSL2 with systemd"
  else
    die "WSL2 is required; run: wsl --set-version '${WSL_DISTRO_NAME:-<distro>}' 2"
  fi
fi

# WSL2 needs systemd for `nix run` whether or not Nix is already installed.
# The check is WSL2-only, so the fast non-WSL CI job skips it.
if [[ $os == Linux && ! -e /etc/NIXOS ]] && is_wsl && is_wsl2 &&
  [[ ! -d /run/systemd/system ]]; then
  if [[ $dry_run -eq 1 ]]; then
    say "would require WSL2 with systemd"
  else
    printf '%s\n' 'add this to /etc/wsl.conf, then run wsl --shutdown from Windows and rerun:' '' '[boot]' 'systemd=true' >&2
    exit 1
  fi
fi

if [[ $os == Darwin ]] && ! xcode-select -p >/dev/null 2>&1; then
  if [[ $dry_run -eq 1 ]]; then
    say "would install the Xcode command line tools"
  else
    say "installing the Xcode command line tools"
    install_clt
    xcode-select -p >/dev/null 2>&1 ||
      die "the Xcode command line tools are still missing"
    say "the Xcode command line tools are installed"
  fi
fi
find_nix() {
  command -v nix >/dev/null 2>&1 && return 0
  local dir
  for dir in "$HOME/.nix-profile/bin" /nix/var/nix/profiles/default/bin \
    /run/current-system/sw/bin; do
    [[ -x $dir/nix ]] && { PATH="$dir:$PATH"; export PATH; return 0; }
  done
  return 1
}

cache="https://anix.cachix.org"
key="anix.cachix.org-1:/Y3ChA8woDKcAZC1vxrkRpje+Vg0vthRNM2f0XugW4k="

# The CLI's Windows interop check needs an elevated token, which a distro
# launched from a normal terminal does not carry. Warn whenever the CLI will
# run, whether Nix is already here or about to be installed. Never fatal.
if is_wsl && grep -qi '^ID=ubuntu' /etc/os-release 2>/dev/null; then
  printf '\nnote: start this distro from an elevated Windows terminal, or with gsudo,\n' >&2
  printf 'because the CLI checks Windows interop and that needs an elevated token\n' >&2
fi

if find_nix; then
  export NIX_CONFIG="experimental-features = nix-command flakes
extra-substituters = $cache
extra-trusted-public-keys = $key"
else
  if [[ $dry_run -eq 1 ]]; then
    say "would install Nix, then run anix install --dry-run"
    if [[ -n ${ANIX_FLAKE:-} ]]; then
      say "would use the flake $ANIX_FLAKE"
    elif [[ -n ${ANIX_ROOT:-} ]]; then
      say "would use the checkout at $ANIX_ROOT"
    else
      say "would clone ${ANIX_REPO_URL:-https://github.com/win0na/anix.git} to $HOME/.config/anix"
    fi
    say "anix install would detect the time zone and the host"
    exit 0
  fi

  if [[ $os == Linux ]]; then
    missing=()
    command -v curl >/dev/null 2>&1 || missing+=(curl)
    command -v xz >/dev/null 2>&1 || missing+=(xz-utils)
    if ((${#missing[@]})); then
      command -v apt-get >/dev/null 2>&1 || die "install ${missing[*]} and rerun"
      sudo apt-get update
      sudo env DEBIAN_FRONTEND=noninteractive apt-get install -y "${missing[@]}"
    fi
  fi

  say "installing Nix"
  installer=$(mktemp "${TMPDIR:-/tmp}/anix-nix-install.XXXXXX")
  conf=$(mktemp "${TMPDIR:-/tmp}/anix-nix-conf.XXXXXX")
  trap 'rm -f "${installer:-}" "${conf:-}"' EXIT
  printf 'extra-substituters = %s\nextra-trusted-public-keys = %s\n' \
    "$cache" "$key" >"$conf"
  curl --proto '=https' --tlsv1.2 -fsSL --retry 5 --retry-delay 2 https://nixos.org/nix/install \
    -o "$installer" || die "could not download the Nix installer"
  sh "$installer" --daemon --yes --nix-extra-conf-file "$conf" ||
    die "the Nix installer failed"
  rm -f "$installer" "$conf"
  find_nix || die "Nix is installed but not on PATH; open a new shell and rerun"
fi

flake=${ANIX_FLAKE:-github:win0na/anix}; flake=${flake%%#*}
export ANIX_FLAKE="$flake"
exec nix --extra-experimental-features 'nix-command flakes' \
  run "$flake#anix" -- install "$@"
