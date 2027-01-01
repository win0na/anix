{ config, lib, pkgs, inputs, ... }:
let
  cfg = config.anix;
  isWsl = cfg.platform == "wsl";
  tailscaleInHost = cfg.tailscale.authMode != "windows-host";
in
{
  imports = [ ];

  config = {
    nixpkgs.hostPlatform = "x86_64-linux";
    nixpkgs.overlays = [
      inputs.rust-overlay.overlays.default
      (import ../../pkgs/overlays/default.nix)
    ];

    system.stateVersion = cfg.stateVersion;
    networking.hostName = cfg.hostName;
    time.timeZone = cfg.timeZone;

    programs.zsh.enable = true;
    users.mutableUsers = true;
    users.users.${cfg.primaryUser} = {
      isNormalUser = true;
      shell = pkgs.zsh;
      linger = true;
      extraGroups = [ "wheel" ] ++ lib.optional (!isWsl) "networkmanager";
      openssh.authorizedKeys.keys = cfg.sshAuthorizedKeys;
    };
    security.sudo.wheelNeedsPassword = false;

    nix.settings = {
      experimental-features = [ "nix-command" "flakes" ];
      extra-substituters = [ "https://anix.cachix.org" ];
      extra-trusted-public-keys = [
        "anix.cachix.org-1:/Y3ChA8woDKcAZC1vxrkRpje+Vg0vthRNM2f0XugW4k="
      ];
      auto-optimise-store = true;
      build-dir = "/var/lib/anix-build";
      trusted-users = [ "root" cfg.primaryUser ];
      builders-use-substitutes = true;
    };
    nix.gc = {
      automatic = true;
      dates = "hourly";
      options = "--delete-older-than 3d";
    };
    systemd.tmpfiles.rules = [
      "d /var/lib/anix-build 0755 root root -"
      "d /var/lib/anix-tmp 0700 root root -"
    ];
    systemd.services.nix-daemon.environment.TMPDIR = "/var/lib/anix-tmp";

    boot.loader.systemd-boot = lib.mkIf (!isWsl) {
      enable = lib.mkDefault true;
      configurationLimit = lib.mkDefault 4;
      memtest86.enable = lib.mkDefault false;
      bootCounting = {
        enable = lib.mkDefault true;
        tries = lib.mkDefault 3;
      };
    };
    boot.loader.efi.canTouchEfiVariables = lib.mkIf (!isWsl) (lib.mkDefault true);
    boot.loader.efi.efiSysMountPoint = lib.mkIf (!isWsl) (lib.mkDefault "/boot");
    boot.loader.timeout = lib.mkIf (!isWsl) (lib.mkDefault 0);
    boot.kernelParams = lib.mkIf (!isWsl) [ "panic=10" "watchdog_thresh=30" ];

    hardware.graphics = lib.mkIf (!isWsl) {
      enable = lib.mkDefault true;
      extraPackages = with pkgs; [
        libva
        libva-utils
        mesa
        intel-media-driver
      ];
    };
    hardware.enableRedistributableFirmware = lib.mkIf (!isWsl) true;
    hardware.firmware = lib.mkIf (!isWsl) [ pkgs.linux-firmware ];
    hardware.cpu.amd.updateMicrocode = lib.mkIf (!isWsl) (lib.mkDefault true);
    hardware.cpu.intel.updateMicrocode = lib.mkIf (!isWsl) (lib.mkDefault true);
    zramSwap = lib.mkIf (!isWsl) {
      enable = lib.mkDefault true;
      algorithm = "zstd";
      memoryPercent = 50;
    };

    networking.networkmanager.enable = lib.mkIf (!isWsl) true;
    networking.firewall.enable = true;
    networking.firewall.interfaces."tailscale0" = lib.mkIf tailscaleInHost {
      allowedTCPPorts = [ 22 ];
    };
    services.openssh = {
      enable = true;
      openFirewall = false;
      settings = {
        PasswordAuthentication = false;
        KbdInteractiveAuthentication = false;
        PermitRootLogin = "no";
      };
    };

    services.tailscale = lib.mkIf tailscaleInHost (lib.mkMerge [
      {
        enable = true;
        openFirewall = false;
        useRoutingFeatures = "none";
        extraUpFlags = [
          "--hostname=${cfg.hostName}"
          "--accept-dns=true"
          "--accept-routes=false"
          "--operator=${cfg.primaryUser}"
        ];
        extraSetFlags = [
          "--accept-dns=true"
          "--accept-routes=false"
          "--operator=${cfg.primaryUser}"
        ];
      }
      (lib.mkIf (cfg.tailscale.authMode == "authkey" && cfg.tailscale.authKeyFile != null) {
        authKeyFile = cfg.tailscale.authKeyFile;
      })
    ]);

    environment.systemPackages = with pkgs; [
      git
      curl
      jq
    ];
  };
}
