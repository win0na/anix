{ config, lib, pkgs, inputs, ... }:
let
  cfg = config.anix;
  enabled = builtins.elem "dev" cfg.profiles;

  rexFloatOmo = pkgs.replaceVars ../modules/rex/float-omo.lua {
    opencode = "${pkgs.opencode-launcher}/bin/opencode";
    timeout = "${pkgs.coreutils}/bin/timeout";
  };
  rexInit = pkgs.replaceVars ../modules/rex/init.lua {
    rexTttLib = "/etc/rex/rex-ttt-lib.lua";
    tttBin = "${pkgs.ttt}/bin";
    opencode = "${pkgs.opencode-launcher}/bin/opencode";
    rexBlocks = "${pkgs.rex-anix-blocks}/bin/rex-anix-blocks";
    rexCli = lib.getExe config.services.rex.package;
    gitBin = "${pkgs.git}/bin/git";
    rexMagick = "${pkgs.imagemagick}/bin/magick";
    rexResvg = "${pkgs.resvg}/bin/resvg";
    rexHeifDec = "${pkgs.libheif.bin}/bin/heif-dec";
    rexAvifDec = "${pkgs.libavif}/bin/avifdec";
    rexSips = "";
    mkdir = "${pkgs.coreutils}/bin/mkdir";
    chmod = "${pkgs.coreutils}/bin/chmod";
    test = "${pkgs.coreutils}/bin/test";
  };
  rexTtt = pkgs.replaceVars ../modules/rex/ttt.lua {
    rexTttLib = "/etc/rex/rex-ttt-lib.lua";
  };
  rexTttLib = ../modules/rex/ttt-lib.lua;
in
{
  imports = [
    inputs.home-manager.nixosModules.home-manager
    inputs.rex.nixosModules.default
  ];

  config = lib.mkIf enabled {
    home-manager = {
      useGlobalPkgs = true;
      useUserPackages = true;
      backupFileExtension = "hm-backup";
      extraSpecialArgs = {
        inherit inputs;
        userName = cfg.primaryUser;
        anixHost = cfg.hostName;
        anixUser = cfg.primaryUser;
        projectsDir = "src";
        projectsPath = null;
        rexEnabled = true;
      };
      sharedModules = [
        {
          home.stateVersion = lib.mkDefault cfg.stateVersion;
          home.enableNixpkgsReleaseCheck = false;
        }
      ];
      users.${cfg.primaryUser} = ../home/default;
    };

    users.groups.rex = { };
    users.users.${cfg.primaryUser}.extraGroups = [ "rex" "systemd-journal" ];

    services.rex = {
      enable = true;
      user = cfg.primaryUser;
      group = "rex";
      installClient = true;
      socketPath = "/run/rex/server.sock";
      socketMode = "0660";
      allowAnonymous = false;
      tailnetAllowIdentified = false;
      environment.REX_CONFIG = "/etc/rex/init.lua";
      tailscale = {
        enable = true;
        hostname = "rex-${cfg.hostName}";
        allowTailnetMembers = false;
        authKeyFile = lib.mkIf (cfg.tailscale.authMode == "authkey" && cfg.tailscale.authKeyFile != null) cfg.tailscale.authKeyFile;
      };
    };

    systemd.services.rex = {
      reloadTriggers = [
        config.environment.etc."rex/init.lua".source
        rexTttLib
      ];
      serviceConfig = {
        Restart = lib.mkForce "always";
        RestartSteps = 5;
        RestartMaxDelaySec = "120s";
        ExecReload = "${pkgs.coreutils}/bin/env REX_SERVER=${config.services.rex.socketPath} ${lib.getExe config.services.rex.package} config reload";
      };
    };

    systemd.user.tmpfiles.rules = [ "e %h/.cache/anix/ttt - - - 90d" ];

    environment.etc."rex/init.lua" = {
      source = rexInit;
      mode = "0444";
    };
    environment.etc."rex/ttt.lua" = {
      source = rexTtt;
      mode = "0444";
    };
    environment.etc."rex/rex-ttt-lib.lua" = {
      source = rexTttLib;
      mode = "0444";
    };
    environment.etc."rex/float-omo.lua" = {
      source = rexFloatOmo;
      mode = "0444";
    };

    systemd.user.services.rex-float-omo = {
      description = "Float and label OMO slim panes in Rex";
      wantedBy = [ "default.target" ];
      restartTriggers = [ rexFloatOmo ];
      startLimitIntervalSec = 0;
      serviceConfig = {
        ExecStart = "${config.services.rex.package}/bin/rex do --all --autostart=false /etc/rex/float-omo.lua";
        Environment = [ "REX_SERVER=/run/rex/server.sock" ];
        Restart = "always";
        RestartSec = 10;
        RestartSteps = 5;
        RestartMaxDelaySec = "120s";
      };
    };

    systemd.user.services.rex-ttt = {
      description = "Rebuild ttt IDE layout in Rex";
      wantedBy = [ "default.target" ];
      restartTriggers = [ rexTtt rexTttLib ];
      startLimitIntervalSec = 0;
      serviceConfig = {
        ExecStart = "${config.services.rex.package}/bin/rex do --all --autostart=false /etc/rex/ttt.lua";
        Environment = [ "REX_SERVER=/run/rex/server.sock" ];
        Restart = "always";
        RestartSec = 10;
        RestartSteps = 5;
        RestartMaxDelaySec = "120s";
      };
    };

    environment.sessionVariables.REX_SERVER = "/run/rex/server.sock";
  };
}
