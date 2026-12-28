{ config, lib, pkgs, ... }:

{
  boot.loader.systemd-boot = {
    enable = true;
    configurationLimit = 4;
    bootCounting = {
      enable = true;
      tries = 3;
    };
    memtest86.enable = false;
  };
  boot.loader.efi.canTouchEfiVariables = true;
  boot.loader.efi.efiSysMountPoint = "/boot";
  boot.loader.timeout = 0;

  boot.kernelParams = [
    "panic=10"
    "watchdog_thresh=30"
  ];

  boot.initrd.availableKernelModules = [
    "ath12k"
    "tpm"
    "tpm_tis"
    "tpm_tis_core"
    "tpm_crb"
  ];
  boot.initrd.luks.devices.cryptroot = {
    device = "/dev/disk/by-partlabel/anix-luks";
    allowDiscards = true;
    crypttabExtraOpts = [ "tpm2-device=auto" ];
  };

  fileSystems."/" = {
    device = "/dev/mapper/cryptroot";
    fsType = "btrfs";
    options = [ "subvol=@" "compress=zstd:3" "noatime" ];
  };
  fileSystems."/home" = {
    device = "/dev/mapper/cryptroot";
    fsType = "btrfs";
    options = [ "subvol=@home" "compress=zstd:3" "noatime" ];
  };
  fileSystems."/nix" = {
    device = "/dev/mapper/cryptroot";
    fsType = "btrfs";
    options = [ "subvol=@nix" "compress=zstd:3" "noatime" ];
    neededForBoot = true;
  };
  fileSystems."/var" = {
    device = "/dev/mapper/cryptroot";
    fsType = "btrfs";
    options = [ "subvol=@var" "compress=zstd:3" "noatime" ];
    neededForBoot = true;
  };
  fileSystems."/swap" = {
    device = "/dev/mapper/cryptroot";
    fsType = "btrfs";
    options = [ "subvol=@swap" "compress=no" "noatime" ];
    neededForBoot = true;
  };
  fileSystems."/boot" = {
    device = "/dev/disk/by-label/ANIXESP";
    fsType = "vfat";
    options = [ "umask=0077" ];
  };

  swapDevices = [
    { device = "/swap/swapfile"; }
  ];
}
