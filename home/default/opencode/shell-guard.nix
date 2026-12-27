{ config, lib, pkgs, ... }:

let
  shellGuard = pkgs.writeTextFile {
    name = "anix-opencode-shell-guard";
    destination = "/bin/anix-opencode-shell-guard";
    executable = true;
    text = ''
      #!${pkgs.bash}/bin/bash
      export PATH=${
        lib.makeBinPath [
          pkgs.coreutils
          pkgs.findutils
          pkgs.gawk
          pkgs.gnugrep
          pkgs.procps
          pkgs.util-linux
        ]
      }
      ${builtins.readFile ./shell-guard.sh}
    '';
  };
in
lib.mkIf pkgs.stdenv.hostPlatform.isLinux {
  systemd.user.services.opencode-shell-guard = {
    Unit.Description = "Guard runaway OpenCode shell commands and trim stale shell output";
    Service = {
      Type = "oneshot";
      ExecStart = "${shellGuard}/bin/anix-opencode-shell-guard all";
    };
  };

  systemd.user.timers.opencode-shell-guard = {
    Unit.Description = "Run the OpenCode shell guard periodically";
    Timer = {
      OnBootSec = "2min";
      OnUnitActiveSec = "2min";
      AccuracySec = "30s";
      Unit = "opencode-shell-guard.service";
    };
    Install.WantedBy = [ "timers.target" ];
  };
}
