{ config, lib, pkgs, inputs, userName, tailscaleEnabled, ... }:

{
  imports = [
    inputs.nixos-wsl.nixosModules.default
    ../common/anix.nix
  ];

  networking.hostName = "awsl";

  wsl = {
    enable = true;
    defaultUser = userName;
  };

  # WSL must hand DNS to tailscaled's per-link resolver. `10.255.255.254` is
  # the gateway WSL's DNS-tunnelling mode exposes; `anix tailscale enable`
  # writes the matching `.wslconfig` switch because it needs `wsl --shutdown`.
  # nixos-wsl only disables its own resolv.conf generation here.
  wsl.wslConf.network.generateResolvConf = lib.mkIf tailscaleEnabled false;
  services.resolved = lib.mkIf tailscaleEnabled {
    enable = true;
    settings.Resolve = {
      DNS = [ "10.255.255.254" ];
      FallbackDNS = [ "1.1.1.1" "8.8.8.8" ];
    };
  };

  networking.firewall.extraInputRules = lib.mkAfter ''
    # WSL's localhost relay delivers 127.0.0.1 connections on a non-loopback
    # interface, so the lo rule does not match. Trust the source for every
    # local port: opencode's background server and Headroom use dynamic ones.
    # The rpfilter chain still drops spoofed loopback packets from outside.
    ip saddr 127.0.0.1 accept
  '';
}
