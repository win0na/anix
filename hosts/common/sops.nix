{ inputs, lib, rexEnabled, tailscaleEnabled, userName, ... }:

let
  # Gitignored; flake and CLI refs use `path:` so this file is visible.
  sopsFile = ../../local/secrets/secrets.yaml;
  enabled = builtins.pathExists sopsFile;
  hasHcliKey = import ../sops-key.nix {
    inherit lib;
    file = sopsFile;
    key = "hcli-api-key";
  };
  hasApifyKey = import ../sops-key.nix {
    inherit lib;
    file = sopsFile;
    key = "apify-api-key";
  };
  hasWifiKey = import ../sops-key.nix {
    inherit lib;
    file = sopsFile;
    key = "wifi-ciaobella-env";
  };
in
{
  imports = lib.optional enabled inputs.sops-nix.nixosModules.sops;
}
// lib.optionalAttrs enabled {
  sops = {
    defaultSopsFile = sopsFile;
    age.sshKeyPaths = [ "/etc/ssh/ssh_host_ed25519_key" ];

    secrets."mac-builder-key" = {
      path = "/etc/nix/mac-builder";
      mode = "0400";
    };

    secrets."cachix-token" = { };

    # One reusable key enrolls both the embedded Rex node and the host node.
    # Declared only when a feature that reads it is enabled, so a Mac-only or
    # CI tree does not fail the switch for a key it never uses.
    secrets."tailscale-authkey" = lib.mkIf (tailscaleEnabled || rexEnabled) {
      mode = "0400";
    };

    secrets."hcli-api-key" = lib.mkIf hasHcliKey {
      owner = userName;
      mode = "0400";
    };

    secrets."apify-api-key" = lib.mkIf hasApifyKey {
      owner = userName;
      mode = "0400";
    };

    secrets."wifi-ciaobella-env" = lib.mkIf hasWifiKey {
      mode = "0400";
    };
  };
}
