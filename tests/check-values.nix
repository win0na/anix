# Folded values for the current CI hosts and flake outputs.
#
# Pass the flake reference of the tree:
# `import ./check-values.nix { root = "git+file:///abs/tree"; }`.
# Attributes that may legitimately be absent use `or null` so a missing value
# is visible instead of an evaluation error.
{ root }:
let
  flake = builtins.getFlake root;

  hostNames = [
    "ci-base"
    "ci-wsl"
    "ci-server"
    "ci-t2"
  ];

  packageNames = [
    "anix"
    "iso"
    "t2-iso"
    "t2-iso-no-firmware"
    "netboot-kernel"
    "netboot-initrd"
    "netboot-ipxe"
  ];

  packageDrvPath =
    name:
    let
      pkg = flake.packages.x86_64-linux.${name} or null;
    in
    if pkg == null then null else pkg.drvPath;

  host =
    name:
    let
      config = flake.nixosConfigurations.${name}.config;
    in
    {
      drvPath = config.system.build.toplevel.drvPath;
      hostName = config.anix.hostName or null;
      platform = config.anix.platform or null;
      profiles = config.anix.profiles or [ ];
      features = {
        gaming = config.anix.features.gaming.enable or false;
        recovery = config.anix.features.recovery.enable or false;
      };
      windows = config.anix.windows.enable or false;
      tailscaleAuthMode = config.anix.tailscale.authMode or null;
    };
in
{
  hosts = builtins.listToAttrs (
    map (name: {
      inherit name;
      value = host name;
    }) hostNames
  );
  packages = builtins.listToAttrs (
    map (name: {
      inherit name;
      value = packageDrvPath name;
    }) packageNames
  );
  nixosModules = builtins.attrNames flake.nixosModules;
}
