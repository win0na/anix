{ config, lib, pkgs, ... }:

let
  secretsFile = ../../local/secrets/secrets.yaml;
  hasWifiEnv =
    builtins.pathExists secretsFile
    && import ../sops-key.nix {
      inherit lib;
      file = secretsFile;
      key = "wifi-ciaobella-env";
    };
in
{
  networking.networkmanager = {
    enable = true;
    wifi.backend = "wpa_supplicant";
    ensureProfiles = lib.mkIf hasWifiEnv {
      environmentFiles = [ config.sops.secrets."wifi-ciaobella-env".path ];
      profiles.CiaoBella = {
        connection = {
          id = "CiaoBella";
          type = "wifi";
          autoconnect = "true";
        };
        wifi = {
          mode = "infrastructure";
          ssid = "CiaoBella";
        };
        wifi-security = {
          key-mgmt = "wpa-psk";
          psk = "$WIFI_PSK";
        };
        ipv4 = { method = "auto"; };
        ipv6 = {
          "addr-gen-mode" = "stable-privacy";
          method = "auto";
        };
      };
    };
  };
}
