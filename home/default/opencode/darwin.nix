{ config, pkgs, ... }:

let
  home = config.home.homeDirectory;
  logs = "${home}/Library/Logs";
  path = "${config.home.profileDirectory}/bin:/run/current-system/sw/bin:/usr/bin:/bin:/usr/sbin:/sbin";

  # `opencode upgrade` replaces the binary and `opencode service set` rewrites
  # service.json. Restart the supervised server on either change, but leave an
  # explicit `opencode service set --disabled` (disabled: true) alone.
  restart = pkgs.writeShellScript "opencode-restart" ''
    set -eu
    config="$HOME/.config/opencode/service.json"
    if [ -e "$config" ] && ${pkgs.jq}/bin/jq -e '.disabled == true' "$config" >/dev/null 2>&1; then
      exit 0
    fi
    label="gui/$(id -u)/anix-opencode"
    if /bin/launchctl print "$label" >/dev/null 2>&1; then
      /bin/launchctl kickstart -k "$label"
    fi
  '';
in
{
  launchd.agents.anix-opencode = {
    enable = true;
    config = {
      Label = "anix-opencode";
      ProgramArguments = [
        "${pkgs.opencode-launcher}/bin/opencode"
        "serve"
        "--service"
      ];
      RunAtLoad = true;
      # Match the Linux unit's Restart=on-failure: a successful `opencode
      # service stop` must stay stopped, while a crash restarts.
      KeepAlive = {
        SuccessfulExit = false;
      };
      ThrottleInterval = 10;
      ProcessType = "Background";
      WorkingDirectory = home;
      StandardOutPath = "${logs}/anix-opencode.log";
      StandardErrorPath = "${logs}/anix-opencode.log";
      EnvironmentVariables = {
        HOME = home;
        OPENCODE_EXPERIMENTAL_BACKGROUND_SUBAGENTS = "true";
        OPENCODE_ENABLE_EXA = "1";
        PATH = path;
      };
    };
  };

  launchd.agents.anix-opencode-restart = {
    enable = true;
    config = {
      Label = "anix-opencode-restart";
      ProgramArguments = [ "${restart}" ];
      RunAtLoad = false;
      ProcessType = "Background";
      WatchPaths = [
        "${home}/.opencode/bin/opencode"
        "${home}/.config/opencode/service.json"
        "${home}/.config/opencode/opencode.json"
      ];
      StandardOutPath = "${logs}/anix-opencode-restart.log";
      StandardErrorPath = "${logs}/anix-opencode-restart.log";
    };
  };
}
