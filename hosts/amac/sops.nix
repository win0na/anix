{ inputs, lib, tailscaleEnabled, tailscaleBackend, userName, ... }:

let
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
in
{
  imports = lib.optional enabled inputs.sops-nix-2605.darwinModules.sops;
}
// lib.optionalAttrs enabled {
  sops = {
    defaultSopsFile = sopsFile;
    # The host key is the durable recipient. The personal key is copied to the
    # Mac by `anix mac` as a fallback for a host key that changed after the
    # secrets file was encrypted.
    age = {
      sshKeyPaths = [ "/etc/ssh/ssh_host_ed25519_key" ];
      keyFile = "/Users/${userName}/.config/sops/age/keys.txt";
    };

    secrets."mac-login-password" = { };

    # The private half of local/mac-builder.pub. postActivation installs it
    # into the user's ~/.ssh so this Mac can drive `anix rebuild anix`.
    secrets."mac-builder-key" = {
      mode = "0400";
    };

    # Reusable key for the host tailscaled daemon. The enrollment agent reads
    # it from /run/secrets after sops-nix writes it. In app mode the key is
    # optional and the CLI decrypts local/secrets directly when present, so
    # do not declare a secret that may be absent from the bundle.
    secrets."tailscale-authkey" = lib.mkIf (tailscaleEnabled && tailscaleBackend == "daemon") {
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
  };
}
