{ inputs, self, lib, ... }:
{
  systems = [ "x86_64-linux" ];

  den.default.nixos._module.args.inputs = inputs;

  flake.lib.mkHostFlake = import ./lib/mk-host-flake.nix {
    inherit inputs;
    lib = inputs.nixpkgs.lib;
  };

  flake.templates.host = {
    path = ./templates/host;
    description = "anix per-host configuration for /etc/anix";
  };

  den.hosts.x86_64-linux.ci-base = {
    instantiate = { modules, ... }: inputs.nixpkgs.lib.nixosSystem {
      inherit modules;
      specialArgs = { inherit inputs; };
    };
  };

  den.aspects.ci-base.nixos = {
    imports = [ ./module.nix ];
    fileSystems."/" = {
      device = "/dev/disk/by-label/anix-root";
      fsType = "ext4";
    };
    anix = {
      hostName = "ci-base";
      primaryUser = "anix";
      profiles = [ "base" ];
      sshAuthorizedKeys = [
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAICiBaseTestKeyReplaceMe ci-base"
      ];
    };
  };

  den.hosts.x86_64-linux.ci-server = {
    instantiate = { modules, ... }: inputs.nixpkgs.lib.nixosSystem {
      inherit modules;
      specialArgs = { inherit inputs; };
    };
  };

  den.aspects.ci-server.nixos = {
    imports = [ ./module.nix ];
    fileSystems."/" = {
      device = "/dev/disk/by-label/anix-root";
      fsType = "ext4";
    };
    anix = {
      hostName = "ci-server";
      primaryUser = "anix";
      profiles = [ "base" "desktop" "remote-desktop" "dev" ];
      features = {
        gaming.enable = true;
        recovery.enable = true;
      };
      windows.enable = true;
      sshAuthorizedKeys = [
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAICiServerTestKeyReplaceMe ci-server"
      ];
    };
  };

  den.hosts.x86_64-linux.ci-t2 = {
    instantiate = { modules, ... }: inputs.nixpkgs.lib.nixosSystem {
      inherit modules;
      specialArgs = { inherit inputs; };
    };
  };

  den.aspects.ci-t2.nixos = {
    imports = [
      inputs.nixos-hardware.nixosModules.apple-t2
      ./features/t2.nix
      ./module.nix
    ];
    fileSystems."/" = {
      device = "/dev/disk/by-label/anix-root";
      fsType = "ext4";
    };
    anix = {
      hostName = "ci-t2";
      primaryUser = "anix";
      profiles = [ "base" "desktop" "remote-desktop" "dev" "t2" ];
      features = {
        gaming.enable = true;
        recovery.enable = true;
      };
      sshAuthorizedKeys = [
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAICiT2TestKeyReplaceMe ci-t2"
      ];
    };
  };

  den.hosts.x86_64-linux.ci-wsl = {
    instantiate = { modules, ... }: inputs.nixpkgs.lib.nixosSystem {
      inherit modules;
      specialArgs = { inherit inputs; };
    };
  };

  den.aspects.ci-wsl.nixos = {
    imports = [
      inputs.nixos-wsl.nixosModules.default
      ./features/wsl.nix
      ./module.nix
    ];
    fileSystems."/" = {
      device = "/dev/disk/by-label/anix-root";
      fsType = "ext4";
    };
    anix = {
      hostName = "ci-wsl";
      primaryUser = "anix";
      platform = "wsl";
      profiles = [ "base" "dev" ];
      sshAuthorizedKeys = [
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAICiWslTestKeyReplaceMe ci-wsl"
      ];
    };
  };

  perSystem = { pkgs, ... }: {
    packages.anix = pkgs.callPackage ../cli/package.nix { };
  };
}
