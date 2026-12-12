{ config, lib, pkgs, ... }:

let
  cfg = config.anix.simbox;
in
{
  options.anix.simbox = {
    enable = lib.mkEnableOption "the simbox Apple simulator toolchain";
  };

  config = lib.mkIf cfg.enable {
    # simbox manages the x86sim engine, xtool, and the Swift SDK under
    # SIMBOX_HOME, so only the CLI and the probe it shells out to are
    # declared here. `anix ios setup` installs the rest.
    environment.systemPackages = [
      pkgs.simbox
      pkgs.vulkan-tools
    ];

    # Rootless Darling needs user namespaces. The NixOS default already
    # allows them; the assertion keeps a hardened host from failing later
    # with an opaque simulator error.
    assertions = [
      {
        assertion = config.security.allowUserNamespaces;
        message = "anix.simbox needs security.allowUserNamespaces for the Darling runtime";
      }
    ];
  };
}
