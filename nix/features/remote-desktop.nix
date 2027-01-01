{ config, lib, pkgs, inputs, ... }:
let
  cfg = config.anix;
  enabled = builtins.elem "remote-desktop" cfg.profiles;
in
{
  imports = [ inputs.punktfunk.nixosModules.default ];

  config = lib.mkIf enabled {
    services.punktfunk.host = {
      enable = true;
      users = [ cfg.primaryUser ];
      openFirewall = false;
      autoStart = true;
      # Hyprland does not reach graphical-session.target; the compositor
      # restarts punktfunk-host after importing the Wayland environment.
      desktopSession = false;
      gamestream = false;
      gamescopeHdr = true;
    };
    services.punktfunk.web = {
      enable = true;
      openFirewall = false;
      bind = "0.0.0.0";
    };
    services.punktfunk.scripting.enable = true;

    users.users.${cfg.primaryUser}.linger = true;
    networking.firewall.interfaces."tailscale0" = {
      allowedTCPPorts = [
        47990
        47992
        47993
      ];
      allowedUDPPorts = [
        9777
        9778
        5353
      ];
    };
  };
}
