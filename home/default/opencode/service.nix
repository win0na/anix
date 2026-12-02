{ lib, pkgs, ... }:

{
  # Clients start this lazily, but starting it at boot keeps the shared
  # server (sessions, plugins, permissions) available before the first one.
  systemd.user.services.opencode = {
    Unit = {
      Description = "OpenCode background server";
    };
    Install = {
      WantedBy = [ "default.target" ];
    };
    Service = {
      ExecStart = "${lib.getExe pkgs.opencode} serve --service";
      Restart = "on-failure";
      RestartSec = 5;
      Environment = [
        "OPENCODE_EXPERIMENTAL_BACKGROUND_SUBAGENTS=true"
        "OPENCODE_ENABLE_EXA=1"
      ];
    };
  };
}
