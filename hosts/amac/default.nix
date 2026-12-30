{ config, lib, pkgs, inputs, userName, macHost, anixHost, anixUser, hostSystem, projectsDir, builderKey, rexEnabled, tailscaleEnabled, tailscaleBackend, timeZone, ... }:

let
  # The app owns the system extension and backend; the nix-darwin service is
  # only enabled for the daemon backend. The flake cannot inspect /Applications
  # in pure eval, so local/host.toml carries the explicit choice.
  tailscaleDaemon = tailscaleEnabled && tailscaleBackend != "app";
  secretsFile = ../../local/secrets/secrets.yaml;
  projectsName = baseNameOf (lib.removeSuffix "/" projectsDir);
  mountPoint = "/Users/${userName}/${projectsName}";
  extensionLines = lib.filter
    (line: line != "" && !(lib.hasPrefix "#" line))
    (lib.splitString "\n" (builtins.readFile ../../home/default/editors/extensions.txt));
  rexPkg = if hostSystem == "aarch64-darwin" then inputs.rex.packages.${hostSystem}.rex else null;
  rexBin = if rexPkg != null then "${rexPkg}/bin/rex" else "/Applications/Rex.app/Contents/Helpers/Rex Server.rex/Contents/MacOS/rex";
  rexVersion = lib.getVersion pkgs.rex-app;
  rexBuild = let
    matched = builtins.match ".*-([0-9]+)$" rexVersion;
  in if matched == null then rexVersion else builtins.head matched;
  # One shared Lua source for both hosts, with absolute store paths substituted
  # so the Mac app and its Aqua listeners load the same ttt library.
  rexTttLib = ../../modules/rex/ttt-lib.lua;
  # Unstable Nixpkgs dropped x86_64-darwin, so Apple Silicon takes the image
  # tools from the unstable pin (fixed ImageMagick and resvg) while that host
  # keeps the 26.05 packages from `pkgs`.
  imagePkgs =
    if hostSystem == "x86_64-darwin" then
      pkgs
    else
      inputs.nixpkgs.legacyPackages.${hostSystem};
  rexInit = pkgs.replaceVars ../../modules/rex/init.lua {
    rexTttLib = "${rexTttLib}";
    tttBin = "${pkgs.ttt}/bin";
    opencode = "${pkgs.opencode-launcher}/bin/opencode";
    rexBlocks = "${pkgs.rex-anix-blocks}/bin/rex-anix-blocks";
    rexCli = rexBin;
    gitBin = "${pkgs.git}/bin/git";
    rexMagick = "${imagePkgs.imagemagick}/bin/magick";
    rexResvg = "${imagePkgs.resvg}/bin/resvg";
    rexHeifDec = "${imagePkgs.libheif.bin}/bin/heif-dec";
    rexAvifDec = "${imagePkgs.libavif}/bin/avifdec";
    rexSips = "/usr/bin/sips";
    mkdir = "${pkgs.coreutils}/bin/mkdir";
    chmod = "${pkgs.coreutils}/bin/chmod";
    test = "${pkgs.coreutils}/bin/test";
  };
  rexTtt = pkgs.replaceVars ../../modules/rex/ttt.lua {
    rexTttLib = "${rexTttLib}";
  };
  rexFloatOmo = pkgs.replaceVars ../../modules/rex/float-omo.lua {
    opencode = "${pkgs.opencode-launcher}/bin/opencode";
    timeout = "${pkgs.coreutils}/bin/timeout";
  };
  agentPath = lib.concatStringsSep ":" (
    [
      "/run/current-system/sw/bin"
      "/etc/profiles/per-user/${userName}/bin"
      "/Users/${userName}/.nix-profile/bin"
      "/usr/bin"
      "/bin"
      "/usr/sbin"
      "/sbin"
      "${pkgs.sops}/bin"
    ]
    ++ lib.optional (rexPkg != null) "${rexPkg}/bin"
  );
  rexAppInstall = lib.optionalString rexEnabled ''
    wanted=${rexBuild}
    case "$wanted" in
      '''|*[!0-9]*) echo "warning: cannot parse the Rex build from ${rexVersion}; not updating" >&2; wanted=0 ;;
    esac
    installed=$(/usr/bin/defaults read "/Applications/Rex.app/Contents/Info.plist" CFBundleVersion 2>/dev/null || true)
    # The build is not always the last run (`2275.1` and `1.0.0-2275` both
    # occur), so compare the largest numeric component below one million. A
    # date-based version such as `20261204.2275` must not mask the build. A
    # date with only a tiny suffix (`1.0.0-20261204`) carries no build at all,
    # so when a date is present, a maximum below 1000 means "no build".
    # Keep this in step with parse_bundle_version in rex_mac.rs.
    installed_text=$installed
    installed=$(printf '%s\n' "$installed" | /usr/bin/tr -cs '0-9' '\n' | /usr/bin/grep -E '^[0-9]{1,6}$' | /usr/bin/sort -n | /usr/bin/tail -n 1 || true)
    case "$installed" in
      '''|*[!0-9]*) installed=0 ;;
    esac
    if [ "$installed" -lt 1000 ] && printf '%s\n' "$installed_text" | /usr/bin/tr -cs '0-9' '\n' | /usr/bin/grep -Eq '^[0-9]{7,}$'; then
      installed=0
    fi
    if [ "$installed" -lt "$wanted" ]; then
      if /usr/bin/pgrep -x Rex >/dev/null 2>&1; then
        echo "Rex is running; deferring the app update" >&2
      else
        (
          stage="/Applications/.Rex.app.new"
          old="/Applications/.Rex.app.old"
          lock="/Applications/.Rex.app.lock"
          # Two activations (an interrupted switch plus a manual retry) must
          # not delete each other's staging paths. A stale lock from a killed
          # run is cleared after an hour.
          if ! /bin/mkdir "$lock" 2>/dev/null; then
            if /usr/bin/find "$lock" -maxdepth 0 -mmin +60 2>/dev/null | /usr/bin/grep -q .; then
              /bin/rmdir "$lock" 2>/dev/null || true
            fi
            if ! /bin/mkdir "$lock" 2>/dev/null; then
              echo "another Rex.app update is running; leaving the current app" >&2
              exit 0
            fi
          fi
          trap '/bin/rm -rf "$stage"; /bin/rmdir "$lock" 2>/dev/null || true' EXIT
          # A previous activation killed mid-swap can leave the old bundle
          # behind. Restore it only when the app is missing, otherwise clear
          # both fixed staging paths before starting.
          if [ ! -e /Applications/Rex.app ] && [ -e "$old" ]; then
            /bin/mv "$old" /Applications/Rex.app
          fi
          /bin/rm -rf "$stage" "$old"
          if /usr/bin/ditto "${pkgs.rex-app}/Applications/Rex.app" "$stage"; then
            /usr/bin/touch "$stage"
            /usr/sbin/chown -R ${lib.escapeShellArg userName} "$stage"
            /bin/chmod -R u+w,go-w "$stage"
            if [ -e /Applications/Rex.app ]; then
              /bin/rm -rf "$old"
              /bin/mv /Applications/Rex.app "$old"
            fi
            if /bin/mv "$stage" /Applications/Rex.app; then
              /bin/rm -rf "$old"
            else
              if [ -e "$old" ] && /bin/mv "$old" /Applications/Rex.app; then
                echo "warning: could not replace Rex.app; the previous app was restored" >&2
              else
                echo "warning: could not replace Rex.app; the previous app may be at $old" >&2
              fi
            fi
          else
            echo "warning: could not stage Rex.app" >&2
          fi
        )
      fi
    fi
  '';
in
{
  imports = [
    ../../modules/darwin
    ../../modules/darwin/macports.nix
    inputs.home-manager-2605.darwinModules.home-manager
    inputs.nix-homebrew.darwinModules.nix-homebrew
  ] ++ lib.optional (builtins.pathExists secretsFile) ./sops.nix;

  nixpkgs.hostPlatform = hostSystem;
  nixpkgs.config.allowUnfree = true;
  nixpkgs.overlays = [
    inputs.rust-overlay.overlays.default
    (import ../../overlays/herdr.nix { inherit (inputs) herdr-src; })
    (import ../../overlays/herdr-plugins.nix {
      inherit (inputs) herdr-bar-src ttt-editor-src;
    })
    (import ../../overlays/default.nix)
  ];

  networking.hostName = "amac";
  networking.computerName = "amac";
  networking.localHostName = "amac";
  # tailscaled sets DNS per service; nix-darwin needs the service names.
  networking.knownNetworkServices = [ "Wi-Fi" "Ethernet" ];
  time.timeZone = timeZone;
  system.stateVersion = 7;

  system.primaryUser = userName;

  # macOS gives the first account uid 501. This is not in users.knownUsers,
  # so nix-darwin does not create or delete the account; Home Manager and the
  # HM NixOS common module read the home path from here.
  users.users.${userName} = {
    uid = 501;
    home = "/Users/${userName}";
  };

  environment.systemPackages = with pkgs; [
    age
    basedpyright
    curl
    fff-mcp
    gh
    git
    gnupg
    go
    gopls
    herdr
    (hunspell.withDicts (dicts: [ dicts.en_US ]))
    iina
    jq
    marksman
    nil
    nixfmt
    nuvio
    python3
    rust-analyzer
    shellcheck
    sops
    ssh-to-age
    tmux
    tsshd
    ttt
    typos
    typescript-language-server
  ] ++ [
    imagePkgs.imagemagick
    imagePkgs.resvg
    imagePkgs.libheif.bin
    imagePkgs.libavif
  ] ++ lib.optional (hostSystem == "x86_64-darwin") pkgs.brew-shim;

  nix.settings = {
    experimental-features = [ "nix-command" "flakes" ];
    trusted-users = [ userName ];
  };

  # nix-darwin rejects auto-optimise-store; the scheduled optimiser is the
  # supported equivalent. The Mac stays awake, so an hourly calendar job runs.
  nix.gc = {
    automatic = true;
    interval = [ { Minute = 0; } ];
    options = "--delete-older-than 3d";
  };
  nix.optimise.automatic = true;

  nix-homebrew = {
    enable = true;
    user = userName;
  };

  # nix-homebrew's setup runs as root and only repairs directories that root
  # cannot write, so pre-existing root-owned /usr/local directories (such as
  # the Tailscale man page directory) stay unwritable by the user. Claim every
  # existing prefix directory for the user before Homebrew runs on Intel.
  system.activationScripts.homebrew.text =
    lib.mkIf (hostSystem == "x86_64-darwin") (lib.mkBefore ''
      if [ -d /usr/local ]; then
        /usr/bin/find /usr/local -mindepth 1 -type d \
          -exec /usr/sbin/chown ${lib.escapeShellArg userName}:admin {} + 2>/dev/null || true
        /usr/bin/find /usr/local -mindepth 1 -type d \
          -exec /bin/chmod u+rwx {} + 2>/dev/null || true
      fi
    '');

  homebrew = {
    enable = true;
    onActivation.cleanup = "none";
    # Homebrew publishes no Intel bottle for xcodes; casks are universal.
    brews = lib.optional (hostSystem == "aarch64-darwin") "xcodes";
    casks = [
      "ghostty"
      "macs-fan-control"
      "stats"
      "visual-studio-code"
    ];
    vscode = extensionLines;
  };

  system.defaults = {
    dock = {
      autohide = true;
      tilesize = 40;
      mineffect = "scale";
      launchanim = false;
      show-recents = false;
      persistent-apps = [
        "/System/Library/CoreServices/Finder.app"
        "/System/Applications/Safari.app"
        "/Applications/Ghostty.app"
        "/Applications/Nix Apps/Nuvio.app"
        "/System/Applications/System Settings.app"
        "/System/Applications/Utilities/Activity Monitor.app"
      ];
    };

    finder = {
      CreateDesktop = false;
      ShowPathbar = true;
      ShowStatusBar = true;
      _FXSortFoldersFirst = true;
      AppleShowAllExtensions = true;
    };

    NSGlobalDomain = {
      NSAutomaticWindowAnimationsEnabled = false;
      NSWindowResizeTime = 0.001;
      KeyRepeat = 1;
      InitialKeyRepeat = 10;
      _HIHideMenuBar = true;
      AppleShowAllExtensions = true;
    };

    WindowManager = {
      StandardHideWidgets = true;
      StandardHideDesktopIcons = true;
    };

    loginwindow = {
      GuestEnabled = false;
      autoLoginUser = userName;
    };

    trackpad = {
      Clicking = true;
      Dragging = true;
      TrackpadRightClick = true;
    };
  };

  # Apple's OpenSSH server. Keep password and keyboard-interactive login
  # alongside public keys so a client without a key enrolled can still reach
  # the Mac; the first switch applies the sshd_config before another key is
  # added to authorized_keys.
  services.openssh = {
    enable = true;
    extraConfig = ''
      PasswordAuthentication yes
      KbdInteractiveAuthentication yes
    '';
  };

  # The daemon backend must come up before login and survive an unattended
  # reboot. nix-darwin starts tailscaled; the agent below supplies the reusable
  # key and login flags. The app backend disables both: Tailscale.app owns the
  # system extension and logs in through its GUI (or an optional sops key).
  services.tailscale = lib.mkIf tailscaleDaemon {
    enable = true;
    overrideLocalDns = true;
  };

  launchd.daemons.anix-tailscale-up = lib.mkIf tailscaleDaemon {
    command = "${pkgs.writeShellScript "anix-tailscale-up" ''
      set -eu
      key=/run/secrets/tailscale-authkey
      if [ ! -s "$key" ]; then
        echo "anix: no tailscale-authkey; leaving the node logged out" >&2
        exit 0
      fi
      tailscale=/run/current-system/sw/bin/tailscale
      # Switching from the app renames its old node to `amac-app` so the
      # daemon can claim `amac`. A stale app bundle still wins the network
      # stack until it is removed and the Mac reboots.
      if [ -d /Applications/Tailscale.app ]; then
        echo "anix: Tailscale.app is still installed; remove it and reboot before using the daemon" >&2
        exit 0
      fi
      # tailscaled can still be starting after a boot or a switch.
      for _ in $(seq 1 30); do
        [ -x "$tailscale" ] && "$tailscale" status >/dev/null 2>&1 && break
        sleep 2
      done
      "$tailscale" up \
        --auth-key="file:$key" \
        --hostname=amac \
        --accept-dns=true \
        --accept-routes=false \
        --operator=${lib.escapeShellArg userName} || true
    ''}";
    serviceConfig = {
      RunAtLoad = true;
      StartInterval = 300;
      WatchPaths = [ "/run/secrets/tailscale-authkey" ];
      ProcessType = "Background";
      StandardOutPath = "/var/log/anix-tailscale.log";
      StandardErrorPath = "/var/log/anix-tailscale.log";
      EnvironmentVariables = {
        HOME = "/var/root";
        PATH = "/run/current-system/sw/bin:/usr/bin:/bin:/usr/sbin:/sbin";
      };
    };
  };

  # The Mac sits away from where it is used, so the desktop has to be reachable
  # without standing in front of it. Rootshell's Screen Sharing client connects
  # to this service over the tailnet. launchd keeps the enable across reboots;
  # activation restores it after a macOS update clears the override.
  #
  # `anix mac screen-sharing --disable` writes a marker, and this script must
  # not undo that on the next activation: explicit operator intent outlives a
  # switch. Delete the marker, or run `--enable`, to let activation restore it.
  system.activationScripts.screenSharing.text = ''
    if [ ! -e /var/db/anix/screen-sharing-disabled ] \
      && ! /bin/launchctl print system/com.apple.screensharing >/dev/null 2>&1; then
      /bin/launchctl enable system/com.apple.screensharing
      /bin/launchctl bootstrap system \
        /System/Library/LaunchDaemons/com.apple.screensharing.plist 2>/dev/null || true
    fi
  '';

  # nix-darwin's power check rejects "restart after power failure" on Macs that
  # do not support it, which fails the whole first switch. Keep autorestart and
  # wake-on-LAN out: a panic or thermal shutdown must not become a reboot loop.
  # The Mac is a closed MacBook with power and ventilation. Keep it awake only
  # while a remote service is configured; a flags-off host lets the lid sleep.
  mac.power.disableSleep = tailscaleEnabled || rexEnabled;

  system.activationScripts.power.text = lib.mkAfter ''
    /usr/bin/pmset -a sleep 0 hibernatemode 0 standby 0 autopoweroff 0 ||
      echo "warning: pmset rejected one or more settings on this Mac" >&2
    ${if config.mac.power.disableSleep then ''
      /usr/bin/pmset -a disablesleep 1 ||
        echo "warning: pmset rejected disablesleep on this Mac" >&2
    '' else ''
      /usr/bin/pmset -a disablesleep 0 2>/dev/null || true
    ''}
    /usr/bin/pmset -a womp 0 autorestart 0 2>/dev/null || true
  '';

  # nix-darwin runs userLaunchd before postActivation. Install the app in the
  # launchd script so the RunAtLoad login agent never starts before its bundle
  # exists. This runs as root and does not need a sops secret.
  system.activationScripts.launchd.text = lib.mkAfter rexAppInstall;

  # FileVault must be off for this to work. sops-nix writes the secret in
  # postActivation at priority 1500; 1600 runs after it.
  system.activationScripts.postActivation.text = lib.mkOrder 1600 ''
    # The Mac needs the builder private key to drive `anix rebuild anix` over
    # SSH. sops writes it root-only; install a user-readable copy.
    if [ -s /run/secrets/mac-builder-key ]; then
      /usr/bin/install -d -m 700 -o ${lib.escapeShellArg userName} -g staff "/Users/${userName}/.ssh"
      /usr/bin/install -m 400 -o ${lib.escapeShellArg userName} -g staff \
        /run/secrets/mac-builder-key "/Users/${userName}/.ssh/mac-builder"
    fi
    if [ -s /run/secrets/mac-login-password ]; then
      console_uid=$(/usr/bin/stat -f%u /dev/console)
      if [ "$console_uid" = "0" ]; then
        /usr/sbin/sysadminctl -autologin set -userName ${lib.escapeShellArg userName} -password - \
          < /run/secrets/mac-login-password || true
      else
        /bin/launchctl asuser "$console_uid" /usr/sbin/sysadminctl \
          -autologin set -userName ${lib.escapeShellArg userName} -password - \
          < /run/secrets/mac-login-password || true
      fi
    fi
    # launchd reloads ~/Library/LaunchAgents at GUI login even when the agents
    # are no longer declared. Remove stale plists on a Rex-off switch too.
    ${lib.optionalString (!rexEnabled) ''
      /bin/rm -f "/Users/${userName}/Library/LaunchAgents/anix-rex-login.plist" \
        "/Users/${userName}/Library/LaunchAgents/anix-rex-retry.plist" \
        "/Users/${userName}/Library/LaunchAgents/anix-rex-ttt.plist" \
        "/Users/${userName}/Library/LaunchAgents/anix-rex-float-omo.plist"
    ''}
  '';

  # Retry the NFS mount every five minutes until the WSL host is reachable.
  launchd.daemons.anix-nfs = {
    # A root daemon must not run code the login user can edit, so run the CLI
    # from the store. launchd starts daemons in /, so name the checkout it
    # resolves ANIX_ROOT against.
    command = "${pkgs.anix-cli}/bin/anix mount-src";
    serviceConfig = {
      RunAtLoad = true;
      StartInterval = 300;
      WorkingDirectory = "/Users/${userName}/.config/anix";
      StandardOutPath = "/var/log/anix-nfs.log";
      StandardErrorPath = "/var/log/anix-nfs.log";
      EnvironmentVariables = {
        ANIX_ROOT = "/Users/${userName}/.config/anix";
        ANIX_MAC_HOME = "/Users/${userName}";
        ANIX_NFS_HOST = anixHost;
        ANIX_MOUNT_POINT = mountPoint;
        ANIX_PROJECTS_DIR = projectsDir;
        ANIX_SRC_ROOT = mountPoint;
      };
    };
  };

  # Two agents because launchd cannot tell RunAtLoad from StartInterval: the
  # login job opens a missing app once, while the retry job only handles a
  # pending failure. Both are user agents so `open -a Rex` reaches the GUI.
  launchd.user.agents = lib.mkIf rexEnabled {
    anix-rex-login = {
      command = "${pkgs.anix-cli}/bin/anix rex repair --login";
      serviceConfig = {
        Label = "anix-rex-login";
        RunAtLoad = true;
        ProcessType = "Background";
        LimitLoadToSessionType = "Aqua";
        WorkingDirectory = "/Users/${userName}/.config/anix";
        StandardOutPath = "/Users/${userName}/Library/Logs/anix-rex-login.log";
        StandardErrorPath = "/Users/${userName}/Library/Logs/anix-rex-login.log";
        EnvironmentVariables = {
          PATH = agentPath;
          ANIX_REX_BIN = rexBin;
          ANIX_ROOT = "/Users/${userName}/.config/anix";
        };
      };
    };

    anix-rex-retry = {
      command = "${pkgs.anix-cli}/bin/anix rex repair --retry";
      serviceConfig = {
        Label = "anix-rex-retry";
        StartInterval = 300;
        ProcessType = "Background";
        LimitLoadToSessionType = "Aqua";
        WorkingDirectory = "/Users/${userName}/.config/anix";
        StandardOutPath = "/Users/${userName}/Library/Logs/anix-rex-retry.log";
        StandardErrorPath = "/Users/${userName}/Library/Logs/anix-rex-retry.log";
        EnvironmentVariables = {
          PATH = agentPath;
          ANIX_REX_BIN = rexBin;
          ANIX_ROOT = "/Users/${userName}/.config/anix";
        };
      };
    };

    anix-rex-ttt = {
      command = "${pkgs.writeShellScript "anix-rex-ttt" ''
        exec "${rexBin}" do --all --autostart=false "${rexTtt}"
      ''}";
      serviceConfig = {
        Label = "anix-rex-ttt";
        RunAtLoad = true;
        KeepAlive = true;
        ThrottleInterval = 10;
        ProcessType = "Background";
        LimitLoadToSessionType = "Aqua";
        WorkingDirectory = "/Users/${userName}";
        StandardOutPath = "/Users/${userName}/Library/Logs/anix-rex-ttt.log";
        StandardErrorPath = "/Users/${userName}/Library/Logs/anix-rex-ttt.log";
        EnvironmentVariables = {
          PATH = agentPath;
          HOME = "/Users/${userName}";
          REX_AUTOSTART = "0";
        };
      };
    };

    anix-rex-float-omo = {
      command = "${pkgs.writeShellScript "anix-rex-float-omo" ''
        exec "${rexBin}" do --all --autostart=false "${rexFloatOmo}"
      ''}";
      serviceConfig = {
        Label = "anix-rex-float-omo";
        RunAtLoad = true;
        KeepAlive = true;
        ThrottleInterval = 10;
        ProcessType = "Background";
        LimitLoadToSessionType = "Aqua";
        WorkingDirectory = "/Users/${userName}";
        StandardOutPath = "/Users/${userName}/Library/Logs/anix-rex-float-omo.log";
        StandardErrorPath = "/Users/${userName}/Library/Logs/anix-rex-float-omo.log";
        EnvironmentVariables = {
          PATH = agentPath;
          HOME = "/Users/${userName}";
          REX_AUTOSTART = "0";
        };
      };
    };
  };

  home-manager = {
    useGlobalPkgs = true;
    useUserPackages = true;
    backupFileExtension = "hm-backup";
    sharedModules = [
      ../../modules/home
      inputs.rex.homeManagerModules.default
    ];
    extraSpecialArgs = {
      inherit inputs userName macHost anixHost anixUser projectsDir builderKey rexEnabled;
      projectsPath = mountPoint;
      macUserName = null;
    };
    users.${userName} = {
      imports = [
        ../../home/default
        ../../home/default/amac.nix
        ../../home/default/opencode/darwin.nix
      ];
      programs.rex = lib.mkIf rexEnabled {
        enable = true;
        package = rexPkg;
        config = rexInit;
      };
    };
  };
}
