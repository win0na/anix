{ inputs, self, lib, ... }:

let
  # Self-contained module export: close over anix's flake inputs without
  # requiring callers to pass specialArgs.inputs or using _module.args during
  # imports (which would recurse).
  withInputs = file: args@{ config, lib, pkgs, ... }:
    (import file) (args // { inherit inputs; });

  anixModule = { lib, ... }: {
    imports = [
      ./options.nix
      (withInputs ./features/base.nix)
      (withInputs ./features/desktop.nix)
      (withInputs ./features/remote-desktop.nix)
      (withInputs ./features/dev.nix)
      (withInputs ./features/gaming.nix)
      (withInputs ./features/recovery.nix)
      inputs.sops-nix.nixosModules.sops
    ];

    config.sops = {
      age.keyFile = lib.mkDefault "/var/lib/anix/secrets/age.key";
    };
  };

  mkInstallerSystem = modules:
    inputs.nixpkgs.lib.nixosSystem {
      system = "x86_64-linux";
      specialArgs = { inherit inputs self; };
      modules = modules;
    };

  isoSystem = mkInstallerSystem [ ./iso/iso-base.nix ];
  t2IsoSystem = mkInstallerSystem [ ./iso/t2.nix ];
  t2NoFirmwareIsoSystem = mkInstallerSystem [ ./iso/t2-no-firmware.nix ];
  netbootSystem = mkInstallerSystem [ ./iso/netboot.nix ];
in

{
  systems = [ "x86_64-linux" ];

  den.default.nixos._module.args.inputs = inputs;

  flake.lib.mkHostFlake = import ./lib/mk-host-flake.nix {
    inherit inputs;
    lib = inputs.nixpkgs.lib;
  };

  flake.nixosModules.default = anixModule;
  flake.nixosModules.anix = anixModule;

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
    packages = {
      anix = pkgs.callPackage ../cli/package.nix { };

      iso = isoSystem.config.system.build.isoImage;
      t2-iso = t2IsoSystem.config.system.build.isoImage;
      t2-iso-no-firmware = t2NoFirmwareIsoSystem.config.system.build.isoImage;
      netboot-ipxe = netbootSystem.config.system.build.netbootIpxeScript;
      netboot-kernel = pkgs.runCommand "anix-netboot-kernel" { } ''
        mkdir -p "$out"
        cp ${netbootSystem.config.system.build.kernel}/${netbootSystem.config.system.boot.loader.kernelFile} "$out/bzImage"
      '';
      netboot-initrd = pkgs.runCommand "anix-netboot-initrd" { } ''
        mkdir -p "$out"
        cp ${netbootSystem.config.system.build.netbootRamdisk}/initrd "$out/initrd"
        ln -s initrd "$out/initrd.gz"
      '';
    };
  };
}
