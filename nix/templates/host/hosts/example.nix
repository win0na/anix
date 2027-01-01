{ ... }:
{
  anix = {
    hostName = "example";
    primaryUser = "alice";
    timeZone = "UTC";
    stateVersion = "26.11";

    profiles = [ "base" "desktop" "remote-desktop" "dev" ];

    sshAuthorizedKeys = [
      # "ssh-ed25519 AAAA... you@example"
    ];

    # Tailscale auth is chosen by the installer wizard. For a stored key:
    # tailscale.authMode = "authkey";
    # tailscale.storeAuthKey = true;
  };

  # Hardware and filesystem configuration detected by the installer belongs
  # here (or in a separate hardware.nix imported from this file).
  fileSystems."/" = {
    device = "/dev/disk/by-label/anix-root";
    fsType = "ext4";
  };
}
