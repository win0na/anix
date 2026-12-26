{ config, lib, pkgs, inputs, userName, macUserName, macHost, builderKey, builderHostKey, projectsDir, timeZone, rexEnabled, tailscaleEnabled, ... }:

let
  secretsFile = ../../local/secrets/secrets.yaml;
  sopsEnabled = builtins.pathExists secretsFile;
  projectsPath =
    if builtins.substring 0 1 projectsDir == "/" then projectsDir
    else "/home/${userName}/${projectsDir}";
  projectsDirs =
    let
      homePrefix = "/home/${userName}";
      absolute = builtins.substring 0 1 projectsDir == "/";
      inHome = absolute && lib.hasPrefix "${homePrefix}/" projectsDir;
      relative = if absolute then lib.removePrefix "${homePrefix}/" projectsDir else projectsDir;
      parts = lib.splitString "/" relative;
    in
    if absolute && !inHome then
      [ ]
    else
      lib.genList
        (i: "${homePrefix}/" + lib.concatStringsSep "/" (lib.take (i + 1) parts))
        (builtins.length parts);
  # One store path feeds /etc and restartTriggers, so a switch that only
  # changes this script restarts the listener instead of leaving the old
  # Lua running against the new config.
  rexFloatOmo = pkgs.replaceVars ../../modules/rex/float-omo.lua {
    # The launcher prefers the user-updated ~/.opencode/bin/opencode and only
    # falls back to the pinned store seed, so Rex starts the same version as
    # the shell and the background service.
    opencode = "${pkgs.opencode-launcher}/bin/opencode";
    timeout = "${pkgs.coreutils}/bin/timeout";
  };
  # The ttt actions and the daemon share /etc/rex/rex-ttt-lib.lua. The two
  # entry files get absolute paths substituted; the library is plain Lua.
  rexInit = pkgs.replaceVars ../../modules/rex/init.lua {
    rexTttLib = "/etc/rex/rex-ttt-lib.lua";
    tttBin = "${pkgs.ttt}/bin";
    opencode = "${pkgs.opencode-launcher}/bin/opencode";
    frexPython = "${pkgs.frex}/bin/frex-python";
    frexTree = "${pkgs.frex}/share/frex/frex/tree.py";
    mkdir = "${pkgs.coreutils}/bin/mkdir";
    chmod = "${pkgs.coreutils}/bin/chmod";
    test = "${pkgs.coreutils}/bin/test";
  };
  rexTtt = pkgs.replaceVars ../../modules/rex/ttt.lua {
    rexTttLib = "/etc/rex/rex-ttt-lib.lua";
    frexPython = "${pkgs.frex}/bin/frex-python";
    frexTree = "${pkgs.frex}/share/frex/frex/tree.py";
    tttBin = "${pkgs.ttt}/bin";
    mkdir = "${pkgs.coreutils}/bin/mkdir";
    chmod = "${pkgs.coreutils}/bin/chmod";
  };
  rexTttLib = ../../modules/rex/ttt-lib.lua;
in
{
  imports = [
    ../../modules/nixos
    inputs.nixos-wsl.nixosModules.default
    inputs.home-manager.nixosModules.home-manager
    # Kept unconditional so the option set does not change with the flags;
    # every setting below is still behind `mkIf rexEnabled`/`tailscaleEnabled`.
    inputs.rex.nixosModules.default
  ] ++ lib.optional sopsEnabled ./sops.nix;

  nixpkgs.hostPlatform = "x86_64-linux";
  nixpkgs.config.allowUnfreePredicate = p: builtins.elem (lib.getName p) [ "vscode-cli" ];
  nixpkgs.overlays = [
    inputs.rust-overlay.overlays.default
    (import ../../overlays/herdr.nix { inherit (inputs) herdr-src; })
    (import ../../overlays/herdr-plugins.nix {
      inherit (inputs) herdr-bar-src ttt-editor-src;
    })
    (import ../../overlays/frex.nix { src = inputs.frex-src; })
    (import ../../overlays/default.nix)
  ];

  networking.hostName = "anix";
  system.stateVersion = "26.11";

  # Build aarch64-linux packages (the iOS guest userland) on this
  # x86_64 host through QEMU user-mode emulation.
  boot.binfmt.emulatedSystems = [ "aarch64-linux" ];
  time.timeZone = timeZone;

  wsl = {
    enable = true;
    defaultUser = userName;
  };

  programs.zsh.enable = true;
  users.users.${userName} = {
    shell = pkgs.zsh;
    linger = true;
    # The reverse direction of the builder key: the Mac holds the private half
    # and uses this entry to drive `anix rebuild anix` over SSH.
    openssh.authorizedKeys.keys = lib.optionals (builderKey != "") [ builderKey ];
    # The journal group applies at the next login. Rex sessions and the
    # operator commands use the shared socket through the rex group.
    extraGroups = lib.mkIf rexEnabled [
      "rex"
      "systemd-journal"
    ];
  };

  # Rex is one shared server for this host, running as the human account so
  # sessions see the same home and tools. Built-in tsnet is the only remote
  # listener; no host Tailscale Serve mapping is involved.
  services.rex = lib.mkIf rexEnabled {
    enable = true;
    user = userName;
    group = "rex";
    installClient = true;
    socketPath = "/run/rex/server.sock";
    socketMode = "0660";
    allowAnonymous = false;
    tailnetAllowIdentified = false;
    environment.REX_CONFIG = "/etc/rex/init.lua";
    tailscale = {
      enable = true;
      hostname = "rex-anix";
      allowTailnetMembers = false;
    };
    # With no secrets file the node starts in needs_login and prints an
    # auth_url; `anix rex doctor` reports it instead of failing the switch.
    tailscale.authKeyFile = lib.mkIf sopsEnabled config.sops.secrets."tailscale-authkey".path;
  };

  # The vendor unit restarts on failure only, so a clean shutdown keeps the
  # server down. A stray SIGTERM is a clean exit, and an explicit
  # `systemctl stop` still suppresses a restart under `always`. The stepped
  # delay keeps a broken config from restarting every five seconds forever.
  # A switch replaces /etc/rex/init.lua but the server loads it once, so a
  # changed file must reload the running server or the app keeps the old
  # keymap until someone runs `rex config reload` by hand.
  systemd.services = lib.mkIf rexEnabled {
    rex = {
      reloadTriggers = [
        config.environment.etc."rex/init.lua".source
        rexTttLib
      ];
      serviceConfig = {
        Restart = lib.mkForce "always";
        RestartSteps = 5;
        RestartMaxDelaySec = "120s";
        ExecReload = "${pkgs.coreutils}/bin/env REX_SERVER=${config.services.rex.socketPath} ${lib.getExe config.services.rex.package} config reload";
      };
    };
  };

  # Each window gets a runtime directory for ttt and frex sockets; programs
  # also write temp files there. Drop the ones a window stopped updating for
  # three months, so the cache does not grow without bound.
  systemd.user.tmpfiles.rules = lib.mkIf rexEnabled [
    "e %h/.cache/anix/ttt - - - 90d"
  ];

  environment.etc."rex/init.lua" = lib.mkIf rexEnabled {
    source = rexInit;
    mode = "0444";
  };
  environment.etc."rex/ttt.lua" = lib.mkIf rexEnabled {
    source = rexTtt;
    mode = "0444";
  };
  environment.etc."rex/rex-ttt-lib.lua" = lib.mkIf rexEnabled {
    source = rexTttLib;
    mode = "0444";
  };
  environment.etc."rex/float-omo.lua" = lib.mkIf rexEnabled {
    source = rexFloatOmo;
    mode = "0444";
  };
  systemd.user.services.rex-float-omo = lib.mkIf rexEnabled {
    description = "Float and label OMO slim panes in Rex";
    wantedBy = [ "default.target" ];
    restartTriggers = [ rexFloatOmo ];
    # No start limit, for the same reason as rex-ttt: Restart=always must
    # outlive a Rex outage, or subagent panes stop being minimized after it.
    startLimitIntervalSec = 0;
    serviceConfig = {
      ExecStart = "${config.services.rex.package}/bin/rex do --all --autostart=false /etc/rex/float-omo.lua";
      Environment = [ "REX_SERVER=/run/rex/server.sock" ];
      Restart = "always";
      RestartSec = 10;
      RestartSteps = 5;
      RestartMaxDelaySec = "120s";
    };
  };
  systemd.user.services.rex-ttt = lib.mkIf rexEnabled {
    description = "Rebuild the ttt IDE layout in Rex";
    wantedBy = [ "default.target" ];
    restartTriggers = [ rexTtt rexTttLib ];
    # No start limit: Restart=always must outlive a Rex outage of any length.
    startLimitIntervalSec = 0;
    serviceConfig = {
      ExecStart = "${config.services.rex.package}/bin/rex do --all --autostart=false /etc/rex/ttt.lua";
      Environment = [ "REX_SERVER=/run/rex/server.sock" ];
      Restart = "always";
      RestartSec = 10;
      RestartSteps = 5;
      RestartMaxDelaySec = "120s";
    };
  };
  environment.sessionVariables.REX_SERVER = lib.mkIf rexEnabled "/run/rex/server.sock";

  # Host Tailscale stays a separate node for SSH, NFS, and Screen Sharing.
  # Rex never uses this node for its listener.
  services.tailscale = lib.mkIf tailscaleEnabled {
    enable = true;
    useRoutingFeatures = "none";
    openFirewall = false;
    extraUpFlags = [
      "--hostname=anix"
      "--accept-dns=true"
      "--accept-routes=false"
      "--operator=${userName}"
    ];
    extraSetFlags = [
      "--accept-dns=true"
      "--accept-routes=false"
      "--operator=${userName}"
    ];
    # nixpkgs' autoconnect service passes the key as `--auth-key <value>`, so
    # it is briefly visible in that process's argv. The 0400 file still keeps
    # it out of the store and off disk for other users.
    authKeyFile = lib.mkIf sopsEnabled config.sops.secrets."tailscale-authkey".path;
  };

  # WSL must hand DNS to tailscaled's per-link resolver. `10.255.255.254` is
  # the gateway WSL's DNS-tunnelling mode exposes; `anix tailscale enable`
  # writes the matching `.wslconfig` switch because it needs `wsl --shutdown`.
  # nixos-wsl only disables its own resolv.conf generation here.
  wsl.wslConf.network.generateResolvConf = lib.mkIf tailscaleEnabled false;
  services.resolved = lib.mkIf tailscaleEnabled {
    enable = true;
    settings.Resolve = {
      DNS = [ "10.255.255.254" ];
      FallbackDNS = [ "1.1.1.1" "8.8.8.8" ];
    };
  };

  # The OpenCode config reaches Headroom at 127.0.0.1:8787 as an MCP server,
  # a provider, and a plugin. Provision the proxy so a fresh switch is usable.
  systemd.user.services.headroom = {
    description = "Headroom context proxy";
    wantedBy = [ "default.target" ];
    environment = {
      HEADROOM_PORT = "8787";
      HEADROOM_HOST = "127.0.0.1";
      HEADROOM_MODE = "cache";
      HEADROOM_BACKEND = "anthropic";
      HEADROOM_EMBEDDER_RUNTIME = "cpu";
      HEADROOM_KOMPRESS_BACKEND = "onnx";
      HEADROOM_ALLOW_UNAUTHENTICATED_BIND = "1";
    };
    serviceConfig = {
      ExecStart = "${pkgs.uv}/bin/uvx --python 3.14 --from 'headroom-ai[all]==0.46.0' headroom proxy --host 127.0.0.1 --port 8787";
      Restart = "on-failure";
      RestartSec = 5;
    };
  };

  environment.systemPackages = with pkgs; [
    age
    basedpyright
    curl
    fff-mcp
    gcc
    git
    gh
    gnupg
    go
    gopls
    herdr
    (hunspell.withDicts (dicts: [ dicts.en_US ]))
    jq
    marksman
    nil
    nixfmt
    python3
    rust-analyzer
    shellcheck
    sops
    ssh-to-age
    tmux
    ttt
    tsshd
    typos
    typescript-language-server
    vscode-cli
    zsh
  ];

  nix.settings = {
    experimental-features = [ "nix-command" "flakes" ];
    auto-optimise-store = true;
    # /tmp is a tmpfs and a from-source NixOS build (herdr/vscode/
    # home-manager) fills it, producing SIGBUS or EIO. /var/lib/anix-build is
    # on the root disk, and its parent /var/lib is 0755, not world-writable:
    # Nix refuses a build directory whose parent is world-writable, which is
    # why it lives under /var/lib and not /var/tmp. /var/lib/anix-tmp is the
    # matching TMPDIR. tmpfiles creates both at boot; the CLI creates them
    # before each rebuild.
    build-dir = "/var/lib/anix-build";
    trusted-users = [ userName ];
    builders-use-substitutes = true;
  };

  # oh-my-opencode-slim runs getFlake on the dirty anix tree, copying the
  # whole tree into the store on each eval. Without GC that reached 131 GB of
  # dead paths and filled C:. Collect hourly so it cannot accumulate.
  nix.gc = {
    automatic = true;
    dates = "hourly";
    options = "--delete-older-than 3d";
  };

  nix.distributedBuilds = true;
  nix.buildMachines = [
    ({
      hostName = macHost;
      sshUser = macUserName;
      sshKey = "/etc/nix/mac-builder";
      # The Mac serves its own architecture. An Intel Mac cannot build
      # aarch64, and an Apple silicon Mac builds x86_64 only under Rosetta.
      systems = [ "aarch64-darwin" "x86_64-darwin" ];
      protocol = "ssh-ng";
      maxJobs = 6;
      supportedFeatures = [ "big-parallel" ];
    }
    // lib.optionalAttrs (builderHostKey != "") {
      publicHostKey = builderHostKey;
    })
  ];

  # Rootshel's tssh transport bootstraps from a normal SSH login, so the host
  # runs sshd. Key authentication only, reachable from the Tailscale range.
  # The host key still feeds sops-nix.
  services.openssh = {
    enable = true;
    ports = [ 4597 ];
    generateHostKeys = true;
    openFirewall = false;
    settings = {
      PasswordAuthentication = false;
      KbdInteractiveAuthentication = false;
      PermitRootLogin = "no";
    };
  };

  services.nfs.server = {
    enable = true;
    createMountPoints = false;
    exports = ''
      ${projectsPath} amac(rw,sync,no_subtree_check,all_squash,anonuid=1000,anongid=1000,insecure,fsid=0)
    '';
  };

  # Create the project root and every relative parent with the anix user's
  # ownership. An absolute root must already exist; this never chowns a system
  # path. nfs-mountd is not allowed to create the export path as root.
  # The Nix build directory's parent must not be world-writable: a
  # world-writable /var/tmp is refused, so it lives under /var/lib. Later
  # boots need both the build dir and the TMPDIR before any rebuild creates
  # them; TMPDIR points here because /tmp is a tmpfs.
  systemd.tmpfiles.rules =
    [
      "d /var/lib/anix-build 0755 root root -"
      "d /var/lib/anix-tmp 0700 root root -"
    ]
    ++ map (dir: "d ${dir} 0755 ${userName} users -") projectsDirs;

  # NFSv4 only. rpcbind and mountd still exist in the NixOS module but are
  # never opened in the firewall.
  services.nfs.settings.nfsd.vers3 = false;

  networking.nftables.enable = true;
  networking.firewall = {
    enable = true;
    extraInputRules = ''
      ip saddr 100.64.0.0/10 tcp dport 2049 accept
      ip saddr 100.64.0.0/10 tcp dport 4597 accept
      # WSL's localhost relay delivers 127.0.0.1 connections on a non-loopback
      # interface, so the lo rule does not match. Trust the source for every
      # local port: opencode's background server and Headroom use dynamic ones.
      # The rpfilter chain still drops spoofed loopback packets from outside.
      ip saddr 127.0.0.1 accept
      ip saddr 100.64.0.0/10 udp dport 61000-61999 accept
    '';
  };

  home-manager = {
    useGlobalPkgs = true;
    useUserPackages = true;
    backupFileExtension = "hm-backup";
    sharedModules = [ ../../modules/home ];
    extraSpecialArgs = { inherit inputs userName macUserName macHost projectsDir projectsPath rexEnabled; };
    users.${userName} = {
      imports = [
        ../../home/default
        ../../home/default/anix.nix
      ];
    };
  };
}
