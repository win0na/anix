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

  # Python 3.13 is the newest runtime with Headroom's ONNX backends on macOS;
  # 3.14 drops them. uvx keeps the tool env outside the store and out of the
  # checkout.
  headroom = pkgs.writeShellScript "anix-headroom" ''
    exec ${pkgs.uv}/bin/uvx --python 3.13 \
      --from 'headroom-ai[all]==0.42.0' \
      headroom proxy --host 127.0.0.1 --port ${toString port}
  '';
in
{
  launchd.user.agents.anix-headroom = {
    command = "${headroom}";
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
        HEADROOM_MODE = "token";
        HEADROOM_BACKEND = "anthropic";
        HEADROOM_EMBEDDER_RUNTIME = "cpu";
        HEADROOM_KOMPRESS_BACKEND = "onnx";
        HEADROOM_ALLOW_UNAUTHENTICATED_BIND = "1";
        PATH = "/run/current-system/sw/bin:/etc/profiles/per-user/${userName}/bin:${home}/.nix-profile/bin:/usr/bin:/bin:/usr/sbin:/sbin";
      };
    };
  };
}
