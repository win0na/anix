{ config, lib, pkgs, modulesPath, ... }:

{
  imports = [
    (modulesPath + "/installer/cd-dvd/installation-cd-minimal.nix")
    ./live-common.nix
  ];

  isoImage = {
    makeBiosBootable = lib.mkForce true;
    makeEfiBootable = lib.mkForce true;
    makeUsbBootable = lib.mkForce true;
    edition = lib.mkForce "installer";
    volumeID = lib.mkOverride 90 "ANIX_INSTALLER";
    appendToMenuLabel = lib.mkOverride 90 " Live Installer";
    configurationName = lib.mkOverride 90 "Live";
    compressImage = lib.mkDefault false;
    squashfsCompression = lib.mkDefault "zstd -Xcompression-level 6";
  };

  image.baseName = lib.mkOverride 90 "anix-installer-${config.system.nixos.label}-${pkgs.stdenv.hostPlatform.system}";

  boot.kernelParams = [ "console=tty0" ];
}
