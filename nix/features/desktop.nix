{ config, lib, pkgs, ... }:
let
  cfg = config.anix;
  hasHypr = builtins.elem "desktop" cfg.profiles || builtins.elem "remote-desktop" cfg.profiles;
  autologin = if cfg.desktop.autologin != null then cfg.desktop.autologin else builtins.elem "remote-desktop" cfg.profiles;
  hyprlandSession = "${pkgs.uwsm}/bin/uwsm start -S -F hyprland-uwsm.desktop";
in
{
  config = lib.mkIf hasHypr {
    programs.hyprland = {
      enable = true;
      withUWSM = true;
    };
    xdg.portal = {
      enable = true;
      extraPortals = [
        pkgs.xdg-desktop-portal-hyprland
        pkgs.xdg-desktop-portal-gtk
      ];
      config.hyprland.default = [
        "hyprland"
        "gtk"
      ];
    };
    services.pipewire = {
      enable = true;
      alsa.enable = true;
      alsa.support32Bit = true;
      pulse.enable = true;
    };
    security.polkit.enable = true;

    services.greetd = {
      enable = true;
      settings = {
        default_session = {
          command = "${pkgs.tuigreet}/bin/tuigreet --time --remember --cmd '${hyprlandSession}'";
          user = "greeter";
        };
      } // lib.optionalAttrs autologin {
        initial_session = {
          command = hyprlandSession;
          user = cfg.primaryUser;
        };
      };
    };
  };
}
