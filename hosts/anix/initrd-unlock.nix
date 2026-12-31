{ config, lib, pkgs, userName, ... }:

let
  initrdKey = ../../local/initrd_ssh_host_ed25519_key;
  initrdKeys = ../../local/authorized_keys;
  wpaConf = ../../local/initrd-wpa.conf;
  tsKey = ../../local/initrd-tailscale-authkey;
  sshReady = builtins.pathExists initrdKey && builtins.pathExists initrdKeys;
  wpaReady = builtins.pathExists wpaConf;
  tsReady = builtins.pathExists tsKey;
  wpaStart = pkgs.writeShellScript "anix-initrd-wpa-start" ''
    mkdir -p /run/wpa_supplicant
    for _ in $(seq 1 30); do
      for path in /sys/class/net/*; do
        if [ -d "$path/wireless" ]; then
          iface=''${path##*/}
          exec ${pkgs.wpa_supplicant}/bin/wpa_supplicant -i "$iface" -c /etc/anix/wpa_supplicant.conf -D nl80211
        fi
      done
      ${pkgs.coreutils}/bin/sleep 1
    done
    echo "anix-initrd: no wireless interface found" >&2
    exit 1
  '';
  initrdFallback = pkgs.writeShellScript "anix-initrd-fallback" ''
    ${pkgs.coreutils}/bin/sleep 300
    windows_id=$({
      ${pkgs.coreutils}/bin/timeout 10 ${pkgs.efibootmgr}/bin/efibootmgr 2>/dev/null || true
    } | ${pkgs.gawk}/bin/awk '/^Boot[0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f]\*?[[:space:]].*Windows Boot Manager/ { print substr($0, 5, 4); exit }')
    case "$windows_id" in
      [0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f]) ;;
      *) windows_id="" ;;
    esac
    if [ -n "$windows_id" ]; then
      ${pkgs.coreutils}/bin/timeout 10 ${pkgs.efibootmgr}/bin/efibootmgr -n "$windows_id" >/dev/null 2>&1 || true
      ${pkgs.coreutils}/bin/timeout 10 ${pkgs.coreutils}/bin/sync || true
      ${pkgs.coreutils}/bin/timeout 30 ${pkgs.systemd}/bin/systemctl reboot -ff || true
      exit 0
    fi
    mount_point=/run/anix-initrd-esp
    counter="$mount_point/anix-initrd-fallback-count"
    ${pkgs.coreutils}/bin/mkdir -p "$mount_point"
    if ! ${pkgs.coreutils}/bin/timeout 15 ${pkgs.util-linux}/bin/mount -t vfat -o rw /dev/disk/by-label/ANIXESP "$mount_point"; then
      echo "anix-initrd: no Windows Boot Manager entry and ANIXESP mount failed; staying up" >&2
      exit 0
    fi
    attempts=0
    if [ -f "$counter" ]; then
      raw_attempts=$(${pkgs.coreutils}/bin/cat "$counter" 2>/dev/null || true)
      case "$raw_attempts" in
        ""|*[!0-9]*) attempts=0 ;;
        *) attempts=$raw_attempts ;;
      esac
    fi
    if [ "$attempts" -lt 1 ]; then
      next_attempt=$((attempts + 1))
      if printf '%s\n' "$next_attempt" > "$counter"; then
        ${pkgs.coreutils}/bin/timeout 10 ${pkgs.coreutils}/bin/sync || true
        ${pkgs.coreutils}/bin/timeout 10 ${pkgs.util-linux}/bin/umount "$mount_point" >/dev/null 2>&1 || true
        ${pkgs.coreutils}/bin/timeout 30 ${pkgs.systemd}/bin/systemctl reboot -ff || true
        exit 0
      fi
      echo "anix-initrd: failed to write ANIXESP fallback counter; staying up" >&2
    else
      echo "anix-initrd: no Windows Boot Manager entry and fallback already attempted once; staying up" >&2
    fi
    ${pkgs.coreutils}/bin/timeout 10 ${pkgs.util-linux}/bin/umount "$mount_point" >/dev/null 2>&1 || true
    exit 0
  '';
in
{
  boot.initrd.network.enable = true;
  boot.initrd.network.ssh = lib.mkIf sshReady {
    enable = true;
    port = 4597;
    hostKeys = [ initrdKey ];
    authorizedKeyFiles = [ initrdKeys ];
  };

  boot.initrd.systemd.network.enable = true;
  boot.initrd.systemd.network.networks."10-wlan" = {
    matchConfig.Type = "wlan";
    networkConfig.DHCP = "yes";
  };

  boot.initrd.availableKernelModules = [ "tun" "vfat" "nls_cp437" "nls_iso8859_1" ];
  boot.initrd.systemd.storePaths = [
    "${pkgs.wpa_supplicant}"
    "${pkgs.tailscale}"
    "${pkgs.cacert}"
    "${pkgs.coreutils}"
    "${pkgs.gawk}"
    "${pkgs.util-linux}"
    "${wpaStart}"
    "${initrdFallback}"
    "${pkgs.efibootmgr}"
    "${pkgs.systemd}"
  ];

  boot.initrd.systemd.contents =
    {
      "/etc/resolv.conf".text = "nameserver 1.1.1.1\nnameserver 9.9.9.9\n";
      "/etc/ssl/certs/ca-certificates.crt".source = "${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt";
      "/etc/ssl/certs/ca-bundle.crt".source = "${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt";
    }
    // lib.optionalAttrs wpaReady {
      "/etc/anix/wpa_supplicant.conf".source = wpaConf;
    }
    // lib.optionalAttrs tsReady {
      "/etc/anix/initrd-tailscale-authkey".source = tsKey;
    };

  boot.initrd.systemd.services.anix-initrd-fallback = {
    description = "Return to Windows if root unlock stalls";
    wantedBy = [ "sysinit.target" ];
    unitConfig.DefaultDependencies = false;
    serviceConfig = {
      Type = "simple";
      ExecStart = "${initrdFallback}";
    };
  };

  boot.initrd.systemd.services.wpa_supplicant = lib.mkIf wpaReady {
    description = "Wi-Fi association for initrd remote unlock";
    wantedBy = [ "initrd.target" ];
    before = [ "systemd-networkd.service" "network.target" ];
    unitConfig.DefaultDependencies = false;
    serviceConfig = {
      Type = "simple";
      ExecStart = "${wpaStart}";
      Restart = "on-failure";
      RestartSec = "2s";
    };
  };

  boot.initrd.systemd.services.tailscaled = lib.mkIf tsReady {
    description = "Tailscale in initrd";
    wantedBy = [ "initrd.target" ];
    after = [ "wpa_supplicant.service" "systemd-networkd.service" ];
    wants = [ "wpa_supplicant.service" ];
    unitConfig.DefaultDependencies = false;
    preStart = "mkdir -p /run/tailscale";
    serviceConfig = {
      Type = "simple";
      Environment = "SSL_CERT_FILE=${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt";
      # tailscaled mem: state registers the initrd node as ephemeral.
      ExecStart = "${pkgs.tailscale}/bin/tailscaled --state=mem: --socket=/run/tailscale/tailscaled.sock";
      Restart = "on-failure";
      RestartSec = "2s";
    };
  };

  boot.initrd.systemd.services.tailscale-up = lib.mkIf tsReady {
    description = "Join Tailscale in initrd";
    wantedBy = [ "initrd.target" ];
    after = [ "tailscaled.service" ];
    requires = [ "tailscaled.service" ];
    unitConfig.DefaultDependencies = false;
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
      TimeoutStartSec = "0";
      Environment = [
        "SSL_CERT_FILE=${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt"
        "PATH=${pkgs.coreutils}/bin"
      ];
      ExecStart = "${pkgs.bash}/bin/bash -c 'for i in $(seq 1 30); do ${pkgs.tailscale}/bin/tailscale --socket=/run/tailscale/tailscaled.sock status >/dev/null 2>&1 && break; sleep 1; done; for i in $(seq 1 30); do ${pkgs.coreutils}/bin/timeout 30 ${pkgs.tailscale}/bin/tailscale --socket=/run/tailscale/tailscaled.sock up --auth-key=file:/etc/anix/initrd-tailscale-authkey --hostname=anix-initrd --accept-dns=false --accept-routes=false --operator=root && exit 0; sleep 5; done; exit 1'";
    };
  };
}
