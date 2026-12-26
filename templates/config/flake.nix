{
  description = "anix config repository: hosts, modules, and secrets";

  inputs = {
    # The anix app provides the CLI, the Nix library, and nix-darwin.
    # Repoint this to github:win0na/anix at release.
    anix.url = "github:win0na/anix/rewrite/ios-first";
    nixpkgs.follows = "anix/nixpkgs";
  };

  outputs =
    { self, anix, nixpkgs, ... }:
    let
      lib = nixpkgs.lib;
      inventory = builtins.fromTOML (builtins.readFile ./hosts/inventory.toml);
      registry = builtins.fromTOML (builtins.readFile ./hosts/registry.toml);

      # The registry is the only place a module name maps to a path.
      modulesFor = host: map (name: ./. + "/${registry.modules.${name}}.nix") host.modules;
      byClass = classes: builtins.filter (host: builtins.elem host.class classes) inventory.hosts;

      nixosConfigurations = builtins.listToAttrs (
        map (host: {
          name = host.name;
          value = nixpkgs.lib.nixosSystem {
            inherit (host) system;
            modules = modulesFor host ++ [
              {
                networking.hostName = host.name;
                # The examples have no disk layout or boot loader yet. Replace
                # both before installing a real machine.
                fileSystems."/" = {
                  device = "/dev/disk/by-label/nixos";
                  fsType = "ext4";
                };
                boot.loader.grub.enable = false;
                # Pin the state version on first install, then leave it alone.
                system.stateVersion = lib.mkDefault "26.05";
              }
            ];
          };
        }) (byClass [ "nixos" "nixos-wsl" ])
      );

      # nix-darwin ships as an input of the anix app, against its own nixpkgs
      # channel.
      darwinConfigurations = builtins.listToAttrs (
        map (host: {
          name = host.name;
          value = anix.inputs.nix-darwin.lib.darwinSystem {
            inherit (host) system;
            modules = modulesFor host ++ [
              {
                networking.hostName = host.name;
                # nix-darwin requires an explicit state version. 7 is its
                # current schema; keep it on the release you installed.
                system.stateVersion = lib.mkDefault 7;
              }
            ];
          };
        }) (byClass [ "darwin" ])
      );

      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
        "x86_64-darwin"
      ];

      # An iOS host is a userland package, not a bootable configuration.
      iosUserland = system: host:
        nixpkgs.legacyPackages.${system}.runCommandLocal "${host.name}-ios-userland" { } ''
          mkdir -p $out
          echo ${host.name} >$out/host
        '';
    in
    {
      inherit inventory nixosConfigurations darwinConfigurations;

      # `nix run .#anix -- <command>` works from this checkout, without a
      # second app checkout. Windows hosts are provisioning targets, so they
      # have no configuration here.
      packages = lib.genAttrs systems (
        system:
        lib.optionalAttrs (builtins.hasAttr "anix" (anix.packages.${system} or { })) {
          anix = anix.packages.${system}.anix;
        }
        // builtins.listToAttrs (
          map (host: {
            name = "${host.name}-ios-userland";
            value = iosUserland system host;
          }) (builtins.filter (host: host.class == "ios" && host.system == system) inventory.hosts)
        )
      );
      apps = lib.genAttrs systems (
        system:
        lib.optionalAttrs (builtins.hasAttr "anix" (anix.apps.${system} or { })) {
          anix = anix.apps.${system}.anix // {
            meta.description = "the anix CLI";
          };
        }
      );
    };
}
