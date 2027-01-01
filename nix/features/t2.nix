{ config, lib, pkgs, ... }:
let
  cfg = config.anix;
  enabled = builtins.elem "t2" cfg.profiles;
in
{
  config = lib.mkIf enabled {
    nixpkgs.config.allowUnfree = true;
    hardware.apple-t2 = {
      kernelChannel = "latest";
      enableIGPU = cfg.t2.enableIGPU;
      firmware = {
        enable = true;
        version = "sonoma";
      };
    };
    hardware.apple.touchBar.enable = true;
    boot.initrd.kernelModules = [
      "t2bce_dma"
      "t2bce_core"
      "t2bce_vhci"
    ];

    # Stay-awake hybrid: on AC the lid never suspends the host. On battery
    # the default is to suspend when the lid closes unless the user opts
    # in to stay awake.
    services.logind.settings.Login = {
      HandleLidSwitch = if cfg.t2.stayAwakeOnBattery then "ignore" else "suspend";
      HandleLidSwitchExternalPower = "ignore";
      HandleLidSwitchDocked = "ignore";
      IdleAction = "ignore";
    };
  };
}
