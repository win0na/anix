{ config, lib, pkgs, ... }:

let
  installScript = pkgs.writeShellApplication {
    name = "anix-install";
    runtimeInputs = with pkgs; [
      btrfs-progs
      coreutils
      cryptsetup
      curl
      dosfstools
      efibootmgr
      gawk
      gnugrep
      gnutar
      gptfdisk
      jq
      networkmanager
      nix
      nixos-install-tools
      ntfs3g
      parted
      sops
      ssh-to-age
      systemd
      tailscale
      util-linux
    ];
    text = builtins.readFile ./install.sh;
  };
  fallbackScript = pkgs.writeShellApplication {
    name = "anix-install-fallback";
    runtimeInputs = with pkgs; [
      coreutils
      efibootmgr
      gawk
      systemd
    ];
    text = builtins.readFile ./fallback.sh;
  };
  squashfs = pkgs.callPackage (pkgs.path + "/nixos/lib/make-squashfs.nix") {
    storeContents = [ config.system.build.toplevel ];
    comp = "zstd -Xcompression-level 6";
  };
  staging = pkgs.runCommand "anix-installer-staging" { } ''
    mkdir -p $out/EFI/BOOT $out/EFI/systemd $out/loader/entries $out/EFI/anix $out/anix
    cp ${pkgs.systemd}/lib/systemd/boot/efi/systemd-bootx64.efi $out/EFI/BOOT/BOOTX64.EFI
    cp ${pkgs.systemd}/lib/systemd/boot/efi/systemd-bootx64.efi $out/EFI/systemd/systemd-bootx64.efi
    cp ${config.boot.kernelPackages.kernel}/${config.system.boot.loader.kernelFile} $out/EFI/anix/vmlinuz
    cp ${config.system.build.initialRamdisk}/${config.system.boot.loader.initrdFile} $out/EFI/anix/initrd
    cp ${squashfs} $out/anix/nix-store.squashfs
    cat > $out/loader/loader.conf <<EOF
default anix-installer.conf
timeout 0
editor no
EOF
    cat > $out/loader/entries/anix-installer.conf <<EOF
title Anix installer
linux /EFI/anix/vmlinuz
initrd /EFI/anix/initrd
options init=${config.system.build.toplevel}/init ${lib.concatStringsSep " " config.boot.kernelParams}
EOF
  '';
in
{
  system.build.anixInstallerSquashfs = squashfs;
  system.build.anixInstallerStaging = staging;

  system.stateVersion = "26.11";
  networking.hostName = "anix-installer";

  boot.loader.grub.enable = false;
  boot.loader.systemd-boot.enable = false;

  boot.kernelParams = [ "console=tty0" ];
  boot.initrd.availableKernelModules = [
    "ahci"
    "ath12k"
    "dm_crypt"
    "loop"
    "nls_ascii"
    "nls_cp437"
    "nls_iso8859_1"
    "nvme"
    "overlay"
    "sd_mod"
    "squashfs"
    "tpm"
    "tpm_crb"
    "tpm_tis"
    "tpm_tis_core"
    "uas"
    "usb_storage"
    "usbhid"
    "vfat"
    "xhci_pci"
  ];
  boot.initrd.kernelModules = [ "loop" "overlay" ];
  boot.initrd.supportedFilesystems = [ "vfat" ];
  boot.initrd.systemd.emergencyAccess = true;
  boot.initrd.systemd.initrdBin = [ config.boot.initrd.systemd.package.util-linux ];

  hardware.enableRedistributableFirmware = true;
  hardware.firmware = [ pkgs.linux-firmware ];

  fileSystems."/" = {
    fsType = "tmpfs";
    options = [ "mode=0755" ];
  };
  fileSystems."/iso" = {
    device = "/dev/disk/by-label/ANIXSTAGE";
    fsType = "vfat";
    neededForBoot = true;
    noCheck = true;
  };
  fileSystems."/nix/.ro-store" = {
    fsType = "squashfs";
    device = "/sysroot/iso/anix/nix-store.squashfs";
    options = [ "loop" ];
    neededForBoot = true;
  };
  fileSystems."/nix/.rw-store" = {
    fsType = "tmpfs";
    options = [ "mode=0755" ];
    neededForBoot = true;
  };
  fileSystems."/nix/store" = {
    overlay = {
      lowerdir = [ "/nix/.ro-store" ];
      upperdir = "/nix/.rw-store/store";
      workdir = "/nix/.rw-store/work";
    };
  };
  swapDevices = [ ];

  nix.settings = {
    experimental-features = [ "nix-command" "flakes" ];
    extra-substituters = [ "https://anix.cachix.org" ];
    extra-trusted-public-keys = [
      "anix.cachix.org-1:/Y3ChA8woDKcAZC1vxrkRpje+Vg0vthRNM2f0XugW4k="
    ];
  };

  systemd.services.register-nix-paths = {
    description = "Register Nix Store Paths";
    unitConfig.DefaultDependencies = false;
    wantedBy = [ "sysinit.target" ];
    before = [
      "sysinit.target"
      "shutdown.target"
      "nix-daemon.socket"
      "nix-daemon.service"
    ];
    after = [ "local-fs.target" ];
    conflicts = [ "shutdown.target" ];
    restartIfChanged = false;
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
    };
    script = ''
      ${lib.getExe' config.nix.package.out "nix-store"} --load-db < /nix/store/nix-path-registration
      touch /etc/NIXOS
      ${lib.getExe' config.nix.package.out "nix-env"} -p /nix/var/nix/profiles/system --set /run/current-system
    '';
  };

  networking.networkmanager = {
    enable = true;
    wifi.backend = "wpa_supplicant";
  };
  networking.firewall.enable = false;

  services.openssh = {
    enable = true;
    settings = {
      PasswordAuthentication = false;
      PermitRootLogin = "prohibit-password";
    };
  };
  services.tailscale = {
    enable = true;
    # tailscaled mem: state registers the live node as ephemeral.
    extraDaemonFlags = [ "--state=mem:" ];
  };
  services.getty.autologinUser = "root";

  users.users.root = {
    shell = pkgs.bashInteractive;
  };

  environment.systemPackages = with pkgs; [
    age
    bashInteractive
    btrfs-progs
    cryptsetup
    curl
    dosfstools
    efibootmgr
    gptfdisk
    jq
    nixos-install-tools
    ntfs3g
    openssh
    parted
    sops
    ssh-to-age
    tailscale
    util-linux
    wpa_supplicant
  ];

  systemd.services.anix-installer-keys = {
    description = "Install live-installer SSH authorized keys";
    wantedBy = [ "multi-user.target" ];
    before = [ "sshd.service" ];
    path = [ pkgs.coreutils ];
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
    };
    script = ''
      if [ -f /iso/anix/authorized_keys ]; then
        install -d -m 700 /root/.ssh
        install -m 600 /iso/anix/authorized_keys /root/.ssh/authorized_keys
      fi
    '';
  };

  systemd.services.anix-install-fallback = {
    description = "Anix installer failure fallback";
    after = [ "local-fs.target" ];
    serviceConfig = {
      Type = "oneshot";
      TimeoutStartSec = 480;
      ExecStart = "${fallbackScript}/bin/anix-install-fallback";
      StandardOutput = "journal+console";
      StandardError = "journal+console";
    };
  };

  systemd.services.anix-install = {
    description = "Anix bare-metal installer";
    wantedBy = [ "multi-user.target" ];
    onFailure = [ "anix-install-fallback.service" ];
    after = [
      "NetworkManager.service"
      "anix-installer-keys.service"
      "local-fs.target"
      "tailscaled.service"
    ];
    wants = [
      "NetworkManager.service"
      "anix-installer-keys.service"
      "tailscaled.service"
    ];
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
      TimeoutStartSec = 14400;
      TimeoutStopSec = 30;
      KillMode = "control-group";
      StandardOutput = "journal+console";
      StandardError = "journal+console";
      ExecStart = "${installScript}/bin/anix-install";
    };
  };
}
