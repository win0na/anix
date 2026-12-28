# Folded values for scripts/check.sh.
#
# One `nix eval` per tree evaluates both Linux configurations and both Mac
# configurations, so the gate does not spawn a process per value. The caller
# passes the flake ref of the tree:
# `import ./check-values.nix { root = "git+file:///abs/tree"; }`.
#
# Attributes that legitimately disappear when a flag is off (the Rex
# environment, the sops module, service options) use `or null` so a missing
# value is visible instead of an evaluation error.
{ root }:
let
  flake = builtins.getFlake root;

  homeManager =
    config:
    let
      users = config.home-manager.users;
      names = builtins.attrNames users;
    in
    {
      count = builtins.length names;
      allRex = builtins.length names > 0 && builtins.all (name: users.${name}.programs.rex.enable or false) names;
      anyRex = builtins.any (name: users.${name}.programs.rex.enable or false) names;
      packageNames = builtins.concatMap (name: map (pkg: pkg.name or "") users.${name}.home.packages) names;
      packagePnames = builtins.concatMap (name: map (pkg: pkg.pname or "") users.${name}.home.packages) names;
    };

  sopsNames =
    config:
    let
      secrets = config.sops.secrets or null;
    in
    if secrets == null then null else builtins.attrNames secrets;

  sopsModes =
    config:
    let
      secrets = config.sops.secrets or null;
    in
    if secrets == null then null else builtins.mapAttrs (_: secret: secret.mode or null) secrets;

  sopsOwners =
    config:
    let
      secrets = config.sops.secrets or null;
    in
    if secrets == null then null else builtins.mapAttrs (_: secret: secret.owner or null) secrets;

  darwin = config: {
    agents = builtins.attrNames config.launchd.user.agents;
    # nix-homebrew normalises each cask to an attrset; the checks only care
    # about the cask name.
    casks = map (cask: if builtins.isString cask then cask else cask.name or "") config.homebrew.casks;
    hm = homeManager config;
    launchd = config.system.activationScripts.launchd.text;
    postActivation = config.system.activationScripts.postActivation.text;
    power = config.system.activationScripts.power.text;
    sopsNames = sopsNames config;
    sopsModes = sopsModes config;
    sopsOwners = sopsOwners config;
    tailscale = {
      enable = config.services.tailscale.enable;
      daemon = builtins.hasAttr "anix-tailscale-up" config.launchd.daemons;
    };
  };

  linux = config:
    let
      rex = config.services.rex;
      tailscale = config.services.tailscale;
    in
    {
      hm = homeManager config;
      rex = {
        enable = rex.enable;
        socketPath = rex.socketPath or null;
        socketMode = rex.socketMode or null;
        user = rex.user or null;
        group = rex.group or null;
        rexConfig = rex.environment.REX_CONFIG or null;
        allowAnonymous = rex.allowAnonymous or null;
        tailnetAllowIdentified = rex.tailnetAllowIdentified or null;
        tailscale = {
          authKeyFile = rex.tailscale.authKeyFile or null;
          hostname = rex.tailscale.hostname or null;
          allowTailnetMembers = rex.tailscale.allowTailnetMembers or null;
        };
      };
      tailscale = {
        enable = tailscale.enable;
        authKeyFile = tailscale.authKeyFile or null;
        extraUpFlags = tailscale.extraUpFlags or [ ];
      };
      sops = {
        names = sopsNames config;
        modes = sopsModes config;
        owners = sopsOwners config;
      };
    };

  anix = flake.nixosConfigurations.anix.config;
  awsl = flake.nixosConfigurations.awsl.config;
in
{
  anix = linux anix;
  awsl = (linux awsl) // {
    wsl.generateResolvConf = awsl.wsl.wslConf.network.generateResolvConf or null;
    resolvedDns = awsl.services.resolved.settings.Resolve.DNS or null;
  };

  amac = darwin flake.darwinConfigurations.amac.config;
  amacIntel = darwin flake.darwinConfigurations."amac-intel".config;
}
