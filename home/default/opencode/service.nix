{ config, lib, pkgs, ... }:

lib.mkIf pkgs.stdenv.hostPlatform.isLinux {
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
      ExecStart = "${pkgs.opencode-launcher}/bin/opencode serve --service";
      Restart = "on-failure";
      RestartSec = 5;
      Environment = [
        "OPENCODE_EXPERIMENTAL_BACKGROUND_SUBAGENTS=true"
        "OPENCODE_ENABLE_EXA=1"
        "PATH=${config.home.profileDirectory}/bin:/run/current-system/sw/bin:/run/wrappers/bin:/usr/bin:/bin"
      ];
    };
  };

  # `opencode upgrade` replaces the binary and `opencode service set` rewrites
  # service.json after stopping the server. Restart the supervised service when
  # either changes; the guard leaves `service stop` and `disabled: true` alone.
  # opencode.json is watched because plugins load there. install_config skips an
  # unchanged file, so a switch with identical config does not touch it; a real
  # change restarts the shared server and can interrupt running sessions.
  systemd.user.paths.opencode-restart = {
    Unit = {
      Description = "Watch the OpenCode binary and service configuration";
    };
    Path = {
      PathChanged = [
        "%h/.opencode/bin/opencode"
        "%h/.config/opencode/service.json"
        "%h/.config/opencode/opencode.json"
      ];
      Unit = "opencode-restart.service";
    };
    Install = {
      WantedBy = [ "default.target" ];
    };
  };

  systemd.user.services.opencode-restart = {
    Unit = {
      Description = "Restart OpenCode after a binary or configuration change";
    };
    Service = {
      Type = "oneshot";
      ExecStart = "${pkgs.writeShellScript "opencode-restart" ''
        set -eu

        config="$HOME/.config/opencode/service.json"
        if [ -e "$config" ] && ${pkgs.jq}/bin/jq -e '.disabled == true' "$config" >/dev/null 2>&1; then
          exit 0
        fi
        if [ "$(${pkgs.systemd}/bin/systemctl --user is-enabled opencode.service 2>/dev/null)" != "enabled" ]; then
          exit 0
        fi
        ${pkgs.systemd}/bin/systemctl --user --no-block restart opencode.service
      ''}";
    };
  };
}
