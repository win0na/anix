{ config, lib, pkgs, inputs, ... }:
let
  cfg = config.anix;
  enabled = cfg.features.gaming.enable;
in
{
  imports = [ inputs.heronite.nixosModules.default ];

  config = lib.mkIf enabled {
    nixpkgs.config.allowUnfree = true;
    programs.heronite.enable = true;
    programs.steam.enable = true;
    programs.gamemode.enable = true;
  };
}
