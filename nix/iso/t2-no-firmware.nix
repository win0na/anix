{ config, lib, pkgs, ... }:

{
  imports = [ ./t2.nix ];

  hardware.apple-t2.firmware.enable = lib.mkForce false;

  image.baseName = lib.mkForce "anix-t2-nofirmware-installer-${config.system.nixos.label}-${pkgs.stdenv.hostPlatform.system}";
  isoImage.volumeID = lib.mkForce "ANIX_T2_NOFW";
  isoImage.configurationName = lib.mkForce "T2 no-firmware";
  isoImage.appendToMenuLabel = lib.mkForce " T2 no-firmware Live Installer";
}
