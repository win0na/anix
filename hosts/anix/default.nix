{ config, lib, pkgs, inputs, ... }:

{
  imports = [
    ../common/anix.nix
    ./hardware.nix
    ./boot.nix
    ./network.nix
    ./streaming.nix
    ./initrd-unlock.nix
    ./boot-health.nix
  ];

  networking.hostName = "anix";
}
