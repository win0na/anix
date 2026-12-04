{ inputs, lib, rexEnabled, tailscaleEnabled, ... }:

let
  # Gitignored; flake and CLI refs use `path:` so this file is visible.
  sopsFile = ../../local/secrets/secrets.yaml;
  enabled = builtins.pathExists sopsFile;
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
  };
}
