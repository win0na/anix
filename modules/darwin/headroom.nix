{
  config,
  pkgs,
  userName,
  ...
}:

let
  home = "/Users/${userName}";
  logs = "${home}/Library/Logs";
  port = 8787;
in
{
  launchd.user.agents.anix-headroom = {
    command = "${pkgs.anix-headroom}/bin/anix-headroom";
    serviceConfig = {
      Label = "anix-headroom";
      RunAtLoad = true;
      KeepAlive = true;
      ThrottleInterval = 30;
      ProcessType = "Background";
      LimitLoadToSessionType = "Aqua";
      WorkingDirectory = home;
      StandardOutPath = "${logs}/anix-headroom.log";
      StandardErrorPath = "${logs}/anix-headroom.log";
      EnvironmentVariables = {
        HOME = home;
        HEADROOM_PORT = toString port;
        HEADROOM_HOST = "127.0.0.1";
        HEADROOM_MODE = "cache";
        HEADROOM_BACKEND = "anthropic";
        HEADROOM_EMBEDDER_RUNTIME = "cpu";
        HEADROOM_KOMPRESS_BACKEND = "onnx";
        HEADROOM_ALLOW_UNAUTHENTICATED_BIND = "1";
        PATH = "/run/current-system/sw/bin:/etc/profiles/per-user/${userName}/bin:${home}/.nix-profile/bin:/usr/bin:/bin:/usr/sbin:/sbin";
      };
    };
  };
}
