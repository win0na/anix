{ config, lib, pkgs, ... }:

let
  anixCli = pkgs.callPackage ../../cli/package.nix { };

  liveInstall = pkgs.writeShellApplication {
    name = "anix-live-install";
    runtimeInputs = [
      pkgs.coreutils
      pkgs.systemd
    ];
    text = ''
      export ANIX_LIVE=1
      export ANIX_LIVE_MODE=1

      if [ ! -e /etc/anix/live ]; then
        echo "anix-live-install: not running in the anix live installer" >&2
        exit 1
      fi

      if timeout --kill-after=30s "''${ANIX_INSTALL_TIMEOUT:-14400}" ${anixCli}/bin/anix install "$@"; then
        exit 0
      else
        status=$?
      fi
      if [ "$status" -ne 0 ] && [ "''${ANIX_INSTALL_FALLBACK:-0}" = "1" ]; then
        systemctl start --no-block anix-install-fallback.service >/dev/null 2>&1 || true
      fi
      exit "$status"
    '';
  };

  fallbackScript = pkgs.writeShellApplication {
    name = "anix-install-fallback";
    runtimeInputs = with pkgs; [
      coreutils
      efibootmgr
      gawk
      systemd
    ];
    text = builtins.readFile ../../installer/fallback.sh;
  };

  liveConfig = pkgs.writeShellApplication {
    name = "anix-live-config";
    runtimeInputs = with pkgs; [
      coreutils
      python3
      tailscale
    ];
    text = ''
      config=/run/anix/config/anix-installer.toml
      umask 077
      mkdir -p /run/anix
      rm -f /run/anix/authorized_keys /run/anix/tailscale-auth-key /run/anix/tailscale-hostname

      if [ ! -f "$config" ]; then
        echo "anix-live-config: no ANIXCFG config at $config; remote SSH/Tailscale access requires ANIXCFG" >&2
        exit 0
      fi

      if ! python3 - "$config" <<'PY'
import re
import sys
import tomllib

config_path = sys.argv[1]

try:
    with open(config_path, "rb") as handle:
        data = tomllib.load(handle)
except Exception as exc:
    print(f"anix-live-config: invalid ANIXCFG TOML: {exc}", file=sys.stderr)
    sys.exit(1)

def walk(value, path=""):
    if isinstance(value, dict):
        for key, item in value.items():
            child = f"{path}.{key}" if path else str(key)
            yield from walk(item, child)
    elif isinstance(value, list):
        for index, item in enumerate(value):
            yield from walk(item, f"{path}[{index}]")
    else:
        yield path, value

for path, value in walk(data):
    if isinstance(value, str) and "PRIVATE KEY" in value:
        print(f"anix-live-config: refusing private key material at {path}", file=sys.stderr)
        sys.exit(2)

def get_path(mapping, path):
    current = mapping
    for part in path:
        if not isinstance(current, dict) or part not in current:
            return None
        current = current[part]
    return current

def flatten_strings(value):
    if isinstance(value, str):
        return value.splitlines()
    if isinstance(value, list):
        lines = []
        for item in value:
            lines.extend(flatten_strings(item))
        return lines
    return []

ssh_lines = []
for path in (
    ("ssh_authorized_keys",),
    ("authorized_keys",),
    ("ssh_keys",),
    ("ssh", "authorized_keys"),
    ("ssh", "public_keys"),
    ("ssh", "keys"),
    ("installer", "ssh_authorized_keys"),
    ("installer", "authorized_keys"),
):
    value = get_path(data, path)
    if value is not None:
        ssh_lines.extend(flatten_strings(value))

valid_keys = []
seen = set()
for line in ssh_lines:
    stripped = line.strip()
    if not stripped or stripped.startswith("#"):
        continue
    if "PRIVATE KEY" in stripped:
        print("anix-live-config: refusing private key material in SSH keys", file=sys.stderr)
        sys.exit(2)
    parts = stripped.split()
    if len(parts) < 2 or not (parts[0].startswith("ssh-") or parts[0].startswith("sk-")):
        print("anix-live-config: ignoring invalid SSH public key line", file=sys.stderr)
        continue
    if stripped not in seen:
        seen.add(stripped)
        valid_keys.append(stripped)

tailscale_key = ""
for path in (
    ("tailscale_auth_key",),
    ("tailscale_authkey",),
    ("tailscale", "auth_key"),
    ("tailscale", "authkey"),
    ("tailscale", "installer_authkey"),
    ("tailscale", "installer_auth_key"),
    ("installer", "tailscale_auth_key"),
    ("installer", "tailscale_authkey"),
):
    value = get_path(data, path)
    if isinstance(value, str) and value.strip():
        candidate = value.strip()
        if candidate.startswith("tskey-"):
            tailscale_key = candidate
            break
        print("anix-live-config: ignoring Tailscale key that is not a tskey- token", file=sys.stderr)

host_tag = ""
for path in (
    ("host_tag",),
    ("host",),
    ("tag",),
    ("installer", "host_tag"),
    ("installer", "host"),
):
    value = get_path(data, path)
    if isinstance(value, str) and value.strip():
        host_tag = value.strip()
        break

if valid_keys:
    with open("/run/anix/authorized_keys", "w", encoding="utf-8") as handle:
        handle.write("\n".join(valid_keys) + "\n")
    print(f"anix-live-config: prepared {len(valid_keys)} SSH authorized key(s)")

if tailscale_key:
    with open("/run/anix/tailscale-auth-key", "w", encoding="utf-8") as handle:
        handle.write(tailscale_key + "\n")
    print("anix-live-config: prepared ephemeral Tailscale auth key")

if host_tag:
    clean_tag = re.sub(r"[^A-Za-z0-9._-]", "-", host_tag)[:32]
    with open("/run/anix/tailscale-hostname", "w", encoding="utf-8") as handle:
        handle.write("anix-installer-" + clean_tag + "\n")
PY
      then
        echo "anix-live-config: ANIXCFG parse failed; remote access left disabled" >&2
        exit 1
      fi

      if [ -s /run/anix/authorized_keys ]; then
        install -d -m 700 /root/.ssh
        install -m 600 /run/anix/authorized_keys /root/.ssh/authorized_keys
        shred -u -n 1 /run/anix/authorized_keys 2>/dev/null || rm -f /run/anix/authorized_keys
        echo "anix-live-config: installed ANIXCFG SSH public keys for root"
      else
        echo "anix-live-config: no SSH public keys in ANIXCFG; key-only sshd has no authorized keys" >&2
      fi

      if [ -s /run/anix/tailscale-auth-key ]; then
        auth_key_file=/run/anix/tailscale-auth-key
        hostname=anix-installer
        if [ -s /run/anix/tailscale-hostname ]; then
          hostname="$(cat /run/anix/tailscale-hostname)"
        fi
        ok=0
        echo "anix-live-config: authenticating ephemeral Tailscale node $hostname"
        for _ in 1 2 3 4 5 6; do
          if timeout 30 tailscale up --auth-key="file:$auth_key_file" --hostname="$hostname" --accept-dns=false --accept-routes=false; then
            ok=1
            break
          fi
          sleep 5
        done
        if [ "$ok" -eq 1 ]; then
          echo "anix-live-config: ephemeral Tailscale node authenticated"
        else
          echo "anix-live-config: Tailscale authentication failed; continue on console" >&2
        fi
        shred -u -n 1 "$auth_key_file" 2>/dev/null || rm -f "$auth_key_file"
        if [ -s /run/anix/tailscale-hostname ]; then
          shred -u -n 1 /run/anix/tailscale-hostname 2>/dev/null || rm -f /run/anix/tailscale-hostname
        fi
      else
        rm -f /run/anix/tailscale-hostname 2>/dev/null || true
        echo "anix-live-config: no Tailscale auth key in ANIXCFG; tailnet remote access disabled" >&2
      fi
    '';
  };
in
{
  environment.etc."anix/live".text = "anix live installer\n";

  environment.etc."profile.d/anix-live.sh".text = ''
    if [ -z "''${ANIX_LIVE_TTY_READY:-}" ]; then
      export ANIX_LIVE_TTY_READY=1
      export ANIX_LIVE=1
      export ANIX_LIVE_MODE=1
      anix_live_tty="$(tty 2>/dev/null || true)"
      case "$anix_live_tty" in
        /dev/tty1)
          if [ ! -e /run/anix/live-installer-opened ]; then
            mkdir -p /run/anix 2>/dev/null || true
            : > /run/anix/live-installer-opened 2>/dev/null || true
            printf '\n==> anix live installer (tty1)\n'
            if command -v anix-live-install >/dev/null 2>&1; then
              anix-live-install
            else
              anix install
            fi
            status=$?
            printf '\nanix install exited with status %s; tty2 is the rescue shell.\n' "$status"
          fi
          ;;
        /dev/tty2)
          printf '\n==> anix live rescue shell (tty2)\n'
          ;;
      esac
    fi
  '';

  environment.sessionVariables = {
    ANIX_LIVE = "1";
    ANIX_LIVE_MODE = "1";
  };

  users.users.root = {
    shell = lib.mkForce pkgs.bashInteractive;
    initialHashedPassword = lib.mkForce "";
  };

  services.getty = {
    autologinUser = lib.mkForce "root";
    helpLine = lib.mkForce ''
      anix live installer: tty1 runs `anix install`; tty2 is a rescue shell.
      Configure networking with nmtui or nmcli (NetworkManager).
      ANIXCFG is mounted read-only at /run/anix/config when present.
      Remote SSH/tailnet access requires ANIXCFG (anix-installer.toml)
      with public SSH keys and an ephemeral Tailscale auth key.
    '';
  };

  networking.networkmanager = {
    enable = lib.mkForce true;
    wifi.backend = lib.mkForce "wpa_supplicant";
  };
  networking.wireless.enable = lib.mkForce false;
  # No blanket LAN SSH. Live remote access is tailnet-only and requires
  # ANIXCFG keys plus an ephemeral Tailscale auth key.
  networking.firewall = {
    enable = lib.mkForce true;
    interfaces.tailscale0.allowedTCPPorts = [ 22 ];
  };

  services.openssh = {
    enable = lib.mkForce true;
    openFirewall = lib.mkForce false;
    settings = {
      PasswordAuthentication = lib.mkForce false;
      KbdInteractiveAuthentication = lib.mkForce false;
      PermitRootLogin = lib.mkForce "prohibit-password";
    };
  };

  services.tailscale = {
    enable = lib.mkForce true;
    openFirewall = lib.mkForce false;
    useRoutingFeatures = lib.mkForce "none";
    # Live tailnet identity is ephemeral and never persisted to disk.
    extraDaemonFlags = lib.mkForce [ "--state=mem:" ];
  };

  hardware.enableRedistributableFirmware = lib.mkDefault true;
  system.nixos.distroName = lib.mkDefault "anix";

  systemd.tmpfiles.rules = [
    "d /run/anix 0755 root root -"
    "d /run/anix/config 0755 root root -"
  ];

  systemd.services.anix-install-fallback = {
    description = "Anix live installer failure fallback";
    after = [ "local-fs.target" ];
    serviceConfig = {
      Type = "oneshot";
      TimeoutStartSec = 480;
      TimeoutStopSec = 30;
      KillMode = "control-group";
      ExecStart = "${fallbackScript}/bin/anix-install-fallback";
      StandardOutput = "journal+console";
      StandardError = "journal+console";
    };
  };

  systemd.services.anix-config-mount = {
    description = "Mount ANIXCFG bootstrap volume read-only";
    wantedBy = [ "multi-user.target" ];
    after = [ "local-fs.target" ];
    path = [
      pkgs.coreutils
      pkgs.util-linux
    ];
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
    };
    script = ''
      set -u
      mkdir -p /run/anix/config
      if mountpoint -q /run/anix/config; then
        exit 0
      fi
      attempts=0
      while [ "$attempts" -lt 10 ]; do
        dev="$(blkid -L ANIXCFG 2>/dev/null || true)"
        if [ -n "$dev" ]; then
          if mount -t vfat -o ro,nosuid,nodev,noexec "$dev" /run/anix/config; then
            echo "anix-config-mount: mounted $dev on /run/anix/config"
            exit 0
          fi
        fi
        attempts=$((attempts + 1))
        sleep 1
      done
      echo "anix-config-mount: no ANIXCFG volume mounted"
      exit 0
    '';
  };

  systemd.services.anix-live-config = {
    description = "Apply minimal ANIXCFG live SSH and ephemeral Tailscale credentials";
    wantedBy = [ "multi-user.target" ];
    requires = [ "anix-config-mount.service" ];
    after = [
      "anix-config-mount.service"
      "NetworkManager.service"
      "tailscaled.service"
    ];
    wants = [
      "NetworkManager.service"
      "tailscaled.service"
    ];
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
      TimeoutStartSec = 240;
      TimeoutStopSec = 30;
      ExecStart = "${liveConfig}/bin/anix-live-config";
      StandardOutput = "journal+console";
      StandardError = "journal+console";
    };
  };

  environment.systemPackages = with pkgs; [
    anixCli
    liveInstall
    age
    bashInteractive
    btrfs-progs
    cryptsetup
    curl
    dosfstools
    e2fsprogs
    efibootmgr
    ethtool
    git
    gptfdisk
    iproute2
    iw
    jq
    kexec-tools
    lvm2
    mdadm
    networkmanager
    nixos-install-tools
    nixos-install
    ntfs3g
    openssh
    parted
    pciutils
    sops
    ssh-to-age
    tailscale
    tpm2-tools
    usbutils
    util-linux
    wireless-regdb
    wpa_supplicant
    xz
    zstd
  ];
}
