{ inputs, lib, ... }:

let
  sopsFile = ../../local/secrets/secrets.yaml;
  enabled = builtins.pathExists sopsFile;
in
{
  imports = lib.optional enabled inputs.sops-nix-2605.darwinModules.sops;
}
// lib.optionalAttrs enabled {
  sops = {
    defaultSopsFile = sopsFile;
    age.sshKeyPaths = [ "/etc/ssh/ssh_host_ed25519_key" ];

    secrets."mac-login-password" = { };
  };
}
