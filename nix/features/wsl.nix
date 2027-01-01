{ config, lib, ... }:
let
  cfg = config.anix;
  enabled = cfg.platform == "wsl";
  tailscaleInHost = cfg.tailscale.authMode != "windows-host";
in
{
  config = lib.mkIf enabled {
    wsl = {
      enable = true;
      defaultUser = cfg.primaryUser;
      wslConf.network.generateResolvConf = lib.mkIf tailscaleInHost false;
    };

    networking.networkmanager.enable = lib.mkForce false;

    services.resolved = lib.mkIf tailscaleInHost {
      enable = true;
      settings.Resolve = {
        DNS = [ "10.255.255.254" ];
        FallbackDNS = [ "1.1.1.1" "8.8.8.8" ];
      };
    };

    # WSL's localhost relay delivers 127.0.0.1 connections on a non-loopback
    # interface, so the lo rule does not match. The rpfilter chain still drops
    # spoofed loopback packets from outside.
    networking.firewall.extraInputRules = lib.mkAfter ''
      ip saddr 127.0.0.1 accept
    '';
  };
}
