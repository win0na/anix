{ config, lib, pkgs, userName, ... }:

{
  programs.hyprland = {
    enable = true;
    withUWSM = true;
  };

  users.users.${userName}.extraGroups = [ "input" "render" "uinput" "video" ];

  services.greetd = {
    enable = true;
    settings.initial_session = {
      command = "${pkgs.uwsm}/bin/uwsm start -S -F hyprland-uwsm.desktop";
      user = userName;
    };
  };

  services.sunshine = {
    enable = true;
    openFirewall = false;
    settings = {
      sunshine_name = "anix";
      capture = "wlr";
      output_name = "HEADLESS-0";
      encoder = "vaapi";
      audio_sink = "sunshine_sink";
      origin_web_ui_allowed = "pc";
    };
  };

  services.pipewire = {
    enable = true;
    pulse.enable = true;
    alsa.enable = true;
    extraConfig.pipewire."10-sunshine-sink" = {
      "context.objects" = [
        {
          factory = "adapter";
          args = {
            "factory.name" = "support.null-audio-sink";
            "node.name" = "sunshine_sink";
            "node.description" = "Sunshine Sink";
            "media.class" = "Audio/Sink";
            "object.linger" = true;
            "audio.position" = [ "FL" "FR" ];
          };
        }
      ];
    };
  };

  environment.systemPackages = [
    (pkgs.writeShellScriptBin "anix-display-mode" ''
      set -eu
      case "''${1:-}" in
        native) mode="2420x1668@60" ;;
        4k) mode="3840x2160@60" ;;
        *) echo "usage: anix-display-mode native|4k" >&2; exit 2 ;;
      esac
      exec ${pkgs.hyprland}/bin/hyprctl keyword monitor "HEADLESS-0,$mode,0x0,1"
    '')
  ];

  networking.firewall.extraInputRules = lib.mkAfter ''
    ip saddr 100.64.0.0/10 tcp dport { 47984-47990, 48010 } accept
    ip saddr 100.64.0.0/10 udp dport 47998-48010 accept
  '';
}
