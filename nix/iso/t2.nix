{ config, lib, inputs, pkgs, ... }:

{
  imports = [
    ./iso-base.nix
    ../options.nix
    ../features/t2.nix
    inputs.nixos-hardware.nixosModules.apple-t2
  ];

  config = {
    anix.profiles = lib.mkOverride 80 [ "base" "t2" ];

    image.baseName = lib.mkOverride 80 "anix-t2-installer-${config.system.nixos.label}-${pkgs.stdenv.hostPlatform.system}";
    isoImage.volumeID = lib.mkOverride 80 "ANIX_T2_INSTALLER";
    isoImage.configurationName = lib.mkOverride 80 "T2";
    isoImage.appendToMenuLabel = lib.mkOverride 80 " T2 Live Installer";
  };
}
