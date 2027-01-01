{ config, lib, pkgs, ... }:
let
  cfg = config.anix;
  bootHealthEnabled = cfg.features.recovery.enable && (cfg.windows.enable || cfg.recovery.windowsFallback);
in
{
  config = lib.mkMerge [
    (lib.mkIf cfg.features.recovery.enable {
      # Optional recovery hardening. The initrd remote unlock, fallback
      # counter, and TPM/passphrase wiring are added in the recovery pass.
      boot.initrd.network.enable = lib.mkDefault true;
    })

    (lib.mkIf bootHealthEnabled {
      systemd.services.anix-boot-health = {
        description = "Verify Tailscale and SSH, then arm NixOS or return to Windows";
        wantedBy = [ "multi-user.target" ];
        after = [
          "network-online.target"
          "tailscaled.service"
          "sshd.service"
        ];
        wants = [ "network-online.target" ];
        path = [
          pkgs.coreutils
          pkgs.efibootmgr
          pkgs.gawk
          pkgs.jq
          pkgs.systemd
          pkgs.tailscale
        ];
        serviceConfig = {
          Type = "simple";
          RemainAfterExit = true;
        };
        script = ''
          set -u
          state=/var/lib/anix
          mkdir -p "$state"

          nixos_id=""
          windows_id=""
          entries=$(efibootmgr 2>/dev/null || true)
          if [ -n "$entries" ]; then
            nixos_id=$(printf '%s\n' "$entries" | awk '/^Boot[0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f]\*? / { id=substr($1,5,4); line=$0; sub(/^Boot[0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f]\*? /, "", line); if (line ~ /Linux Boot Manager|systemd-boot/ && line !~ /anix/) { print id; exit } }')
            windows_id=$(printf '%s\n' "$entries" | awk '/^Boot[0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f]\*? / { id=substr($1,5,4); line=$0; sub(/^Boot[0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f]\*? /, "", line); if (line ~ /Windows Boot Manager/) { print id; exit } }')
          fi

          healthy=0
          for _ in $(seq 1 60); do
            if systemctl is-active --quiet tailscaled.service && systemctl is-active --quiet sshd.service; then
              if tailscale status --json 2>/dev/null | jq -e '.BackendState == "Running" and (.Self.Online // false) == true' >/dev/null; then
                healthy=1
                break
              fi
            fi
            sleep 5
          done

          if [ "$healthy" -eq 1 ]; then
            echo "anix-boot-health: healthy (nixos=$nixos_id windows=$windows_id)"
            if [ -e "$state/promote" ] && [ -n "$nixos_id" ]; then
              order=$(efibootmgr 2>/dev/null | awk '/^BootOrder:/ { print $2 }')
              if [ -n "$order" ]; then
                new_order=$(printf '%s\n' "$order" | tr ',' '\n' | awk -v n="$nixos_id" 'BEGIN { printf "%s", n } $0 != n { printf ",%s", $0 }')
              else
                new_order="$nixos_id"
              fi
              if efibootmgr -o "$new_order" >/dev/null 2>&1; then
                current=$(efibootmgr 2>/dev/null | awk '/^BootOrder:/ { print $2 }')
                first=$(printf '%s\n' "$current" | cut -d, -f1)
                if [ "$first" = "$nixos_id" ]; then
                  efibootmgr -N >/dev/null 2>&1 || true
                  rm -f "$state/promote"
                  date -Is > "$state/promoted"
                else
                  echo "anix-boot-health: promotion did not make $nixos_id first; keeping $state/promote"
                fi
              else
                echo "anix-boot-health: efibootmgr -o failed; keeping $state/promote"
              fi
            elif [ ! -e "$state/promoted" ] && [ -n "$nixos_id" ]; then
              efibootmgr -n "$nixos_id" >/dev/null 2>&1 || true
            fi
            systemctl start boot-complete.target >/dev/null 2>&1 || true
          else
            if [ ! -e "$state/promoted" ]; then
              echo "anix-boot-health: unhealthy after 5 minutes; rebooting to Windows"
              if [ -n "$windows_id" ]; then
                efibootmgr -n "$windows_id" >/dev/null 2>&1 || true
              fi
              sync
              systemctl reboot -f
            else
              echo "anix-boot-health: unhealthy after 5 minutes; promotion complete, staying on NixOS"
            fi
          fi
        '';
      };
    })
  ];
}
