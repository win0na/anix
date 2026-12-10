{
  lib,
  pkgs,
  userName,
  ...
}:

let
  home = "/Users/${userName}";
  logs = "${home}/Library/Logs";
  code = "/Applications/Visual Studio Code.app/Contents/Resources/app/bin/code";

  extensionIds = lib.filter (line: line != "" && !lib.hasPrefix "#" line) (
    lib.splitString "\n" (builtins.readFile ../../home/default/editors/extensions-remote.txt)
  );
  extensionArgs = lib.escapeShellArgs (
    lib.concatMap (id: [
      "--install-extension"
      id
    ]) extensionIds
  );

  # `code tunnel` holds the login token in ~/.vscode/cli and prints a device
  # code on first run. The agent stays loaded so a reboot resumes the tunnel;
  # a missing VS Code app is a quiet no-op rather than a failing service.
  tunnel = pkgs.writeShellScript "anix-code-tunnel" ''
    set -eu
    if [ ! -x ${lib.escapeShellArg code} ]; then
      echo "anix: VS Code is not installed at ${code}" >&2
      exit 0
    fi
    exec ${lib.escapeShellArg code} tunnel \
      --accept-server-license-terms --disable-telemetry --name amac ${extensionArgs}
  '';
in
{
  launchd.user.agents.anix-code-tunnel = {
    command = "${tunnel}";
    serviceConfig = {
      Label = "anix-code-tunnel";
      RunAtLoad = true;
      KeepAlive = true;
      ThrottleInterval = 30;
      ProcessType = "Background";
      LimitLoadToSessionType = "Aqua";
      WorkingDirectory = home;
      StandardOutPath = "${logs}/anix-code-tunnel.log";
      StandardErrorPath = "${logs}/anix-code-tunnel.log";
      EnvironmentVariables = {
        HOME = home;
        PATH = "/run/current-system/sw/bin:/etc/profiles/per-user/${userName}/bin:${home}/.nix-profile/bin:/usr/bin:/bin:/usr/sbin:/sbin";
      };
    };
  };
}
