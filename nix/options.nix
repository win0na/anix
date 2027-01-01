{ config, lib, ... }:
let
  inherit (lib) mkEnableOption mkOption types;
  cfg = config.anix;
in
{
  options.anix = {
    hostName = mkOption {
      type = types.str;
      default = "anix";
      description = "Network hostname for this host.";
    };
    primaryUser = mkOption {
      type = types.str;
      default = "anix";
      description = "Primary login user managed by the host configuration.";
    };
    sshAuthorizedKeys = mkOption {
      type = types.listOf types.str;
      default = [ ];
      description = "Public SSH keys authorized for the primary user.";
    };
    timeZone = mkOption {
      type = types.str;
      default = "UTC";
    };
    stateVersion = mkOption {
      type = types.str;
      default = "26.11";
    };
    platform = mkOption {
      type = types.enum [ "nixos" "wsl" ];
      default = "nixos";
      description = "anix platform adapter to apply.";
    };
    profiles = mkOption {
      type = types.listOf (types.enum [ "base" "desktop" "remote-desktop" "dev" "t2" ]);
      default = [ "base" ];
      description = "anix profile bundles enabled on this host.";
    };
    features = {
      gaming.enable = mkEnableOption "the gaming feature";
      recovery.enable = mkEnableOption "the recovery feature";
    };
    desktop.autologin = mkOption {
      type = types.nullOr types.bool;
      default = null;
      description = "Override greetd autologin. Null means remote-desktop hosts autologin and desktop-only hosts use greetd prompts.";
    };
    tailscale = {
      authMode = mkOption {
        type = types.enum [ "login" "authkey" "windows-host" ];
        default = "login";
        description = "How the host authenticates to Tailscale, or windows-host to leave tailnet ownership with Windows on WSL.";
      };
      storeAuthKey = mkOption {
        type = types.bool;
        default = false;
        description = "Whether the auth key is persisted in sops for re-authentication.";
      };
      authKeyFile = mkOption {
        type = types.nullOr types.path;
        default = null;
        description = "Path to a Tailscale auth key file used when authMode is authkey.";
      };
      authKeySecret = mkOption {
        type = types.str;
        default = "tailscale-authkey";
      };
    };
    t2 = {
      stayAwakeOnBattery = mkOption {
        type = types.bool;
        default = false;
      };
      enableIGPU = mkOption {
        type = types.bool;
        default = true;
      };
    };
    recovery = {
      initrdPort = mkOption {
        type = types.port;
        default = 4597;
      };
      windowsFallback = mkOption {
        type = types.bool;
        default = false;
      };
    };
    secrets.present = mkOption {
      type = types.attrsOf (types.listOf types.str);
      default = { };
      description = "Feature-declared optional secrets present in the encrypted store, grouped by feature.";
    };
    windows.enable = mkOption {
      type = types.bool;
      default = false;
      description = "Windows coexistence mode; requires the recovery feature.";
    };
  };

  config.assertions = [
    {
      assertion = builtins.elem "base" cfg.profiles;
      message = "anix.profiles must include \"base\"";
    }
    {
      assertion = !(cfg.features.gaming.enable && !(builtins.elem "desktop" cfg.profiles));
      message = "anix.features.gaming.enable requires the desktop profile";
    }
    {
      assertion = !(cfg.windows.enable && !cfg.features.recovery.enable);
      message = "Windows coexistence requires anix.features.recovery.enable";
    }
    {
      assertion = !(cfg.features.gaming.enable && cfg.profiles == [ ]);
      message = "anix.features.gaming.enable requires a valid profile list";
    }
  ];
}
