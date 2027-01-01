{ inputs, lib }:
{ host, modules ? [ ], users ? [ "anix" ], system ? "x86_64-linux" }:
let
  # Read the host's declarative anix options before choosing the external
  # platform modules that must be imported statically.
  preflight = lib.evalModules {
    specialArgs = { inherit inputs; };
    modules = [
      ../options.nix
      { _module.check = false; }
    ] ++ modules;
  };

  hostAnix = preflight.config.anix;
  isWsl = hostAnix.platform == "wsl";
  isT2 = builtins.elem "t2" hostAnix.profiles;

  extraModules =
    lib.optional isWsl inputs.nixos-wsl.nixosModules.default
    ++ lib.optional isWsl ../features/wsl.nix
    ++ lib.optional isT2 inputs.nixos-hardware.nixosModules.apple-t2
    ++ lib.optional isT2 ../features/t2.nix;

  flake = inputs.flake-parts.lib.mkFlake { inherit inputs; } {
    imports = [
      inputs.den.flakeModule
    ];

    systems = [ system ];

    den.hosts.${system}.${host} = {
      instantiate = { modules, ... }: inputs.nixpkgs.lib.nixosSystem {
        inherit modules;
        specialArgs = { inherit inputs; };
      };
      users = lib.genAttrs users (_: { });
    };

    den.aspects.${host}.nixos = {
      imports = [ ../module.nix ] ++ extraModules ++ modules;
    };
  };

  hostConfig = flake.nixosConfigurations.${host};
  anix = hostConfig.config.anix;
in
{
  nixosConfigurations.${host} = hostConfig;
  anixConfigurations.${host}.json = {
    hostName = anix.hostName;
    primaryUser = anix.primaryUser;
    sshAuthorizedKeys = anix.sshAuthorizedKeys;
    timeZone = anix.timeZone;
    stateVersion = anix.stateVersion;
    platform = anix.platform;
    profiles = anix.profiles;
    features = {
      gaming = anix.features.gaming.enable;
      recovery = anix.features.recovery.enable;
    };
    desktop.autologin = anix.desktop.autologin;
    tailscale = {
      authMode = anix.tailscale.authMode;
      storeAuthKey = anix.tailscale.storeAuthKey;
      authKeyFile =
        if anix.tailscale.authKeyFile == null
        then null
        else toString anix.tailscale.authKeyFile;
      authKeySecret = anix.tailscale.authKeySecret;
    };
    t2 = {
      stayAwakeOnBattery = anix.t2.stayAwakeOnBattery;
      enableIGPU = anix.t2.enableIGPU;
    };
    recovery = {
      initrdPort = anix.recovery.initrdPort;
      windowsFallback = anix.recovery.windowsFallback;
    };
    secrets.present = anix.secrets.present;
    windows.enable = anix.windows.enable;
  };
  formatter.${system} = inputs.nixpkgs.legacyPackages.${system}.nixfmt-rfc-style;
}
