{ config, lib, modulesPath, ... }:

{
  imports = [
    (modulesPath + "/installer/netboot/netboot-base.nix")
    ./live-common.nix
  ];

  boot.initrd.compressor = lib.mkDefault "gzip";
  system.nixos.variant_id = lib.mkDefault "installer";
  system.stateVersion = lib.mkDefault "26.11";
}
