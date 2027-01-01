{ inputs, lib, ... }:
{
  imports = [
    ./options.nix
    ./features/base.nix
    ./features/desktop.nix
    ./features/remote-desktop.nix
    ./features/dev.nix
    ./features/gaming.nix
    ./features/recovery.nix
    inputs.sops-nix.nixosModules.sops
  ];

  config.sops = {
    age.keyFile = lib.mkDefault "/var/lib/anix/secrets/age.key";
  };
}
