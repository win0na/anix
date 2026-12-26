# Shared by NixOS and nix-darwin hosts. Keep it platform-neutral.
{ lib, ... }:
{
  options.anix.template.markers = lib.mkOption {
    type = lib.types.listOf lib.types.str;
    default = [ ];
    description = "Labels from the template modules a host enables.";
  };

  config.anix.template.markers = [ "base" ];
}
