{ config, lib, pkgs, inputs, userName, macUserName ? null, macHost ? "amac", anixHost ? "anix", anixUser ? null, projectsDir ? "src", projectsPath ? null, ... }:

let
  # rom has no x86_64-darwin package, so amac-intel falls back to the plain
  # rebuild log. anix and aarch64-darwin get the tree view.
  rom = inputs.rom.packages.${pkgs.stdenv.hostPlatform.system}.rom or null;
  pkgAvailable = name:
    builtins.hasAttr name pkgs
    && lib.meta.availableOn pkgs.stdenv.hostPlatform pkgs.${name}
    && !(pkgs.${name}.meta.broken or false)
    && !(name == "jadx" && pkgs.stdenv.hostPlatform.system == "x86_64-darwin");
  optionalPkg = name: lib.optional (pkgAvailable name) pkgs.${name};
  hcliWrapper = pkgs.writeTextFile {
    name = "hcli-with-sops";
    destination = "/bin/hcli";
    executable = true;
    text = ''
      #!/bin/sh
      # Load the sops key only when the caller left HCLI_API_KEY unset.
      if [ -z "''${HCLI_API_KEY+x}" ] &&
        [ -r /run/secrets/hcli-api-key ] &&
        [ -s /run/secrets/hcli-api-key ]; then
        hcli_api_key=$(${pkgs.coreutils}/bin/cat /run/secrets/hcli-api-key 2>/dev/null || true)
        if [ -n "$hcli_api_key" ]; then
          HCLI_API_KEY=$hcli_api_key
          export HCLI_API_KEY
        fi
      fi
      exec ${pkgs.hcli}/bin/hcli "$@"
    '';
  };
  reaPackages =
    lib.concatMap optionalPkg [
      "rea"
      "kuna"
      "ghidra"
      "jdk25"
      "rizin"
      "binutils"
      "patchelf"
      "frida-tools"
      "jadx"
      "jadx-headless-mcp"
      "apktool"
      "mitmproxy"
      "wireshark-cli"
      "binwalk"
      "unblob"
      "pwntools"
    ]
    ++ lib.optionals (pkgAvailable "hcli") [ hcliWrapper ]
    ++ lib.optionals pkgs.stdenv.hostPlatform.isLinux (optionalPkg "gdb");
in
{
  imports = [
    ./editors
    ./ghostwriter
    ./herdr
    ./opencode
    ./rootshell
    ./skills.nix
    ./ttt
  ];

  home.username = userName;
  home.packages = [
    pkgs.anix-cli
    # The toolchain is cached by the flake pin and works offline. `rustup` is
    # the manager only; its cargo/rustc/rust-analyzer shims lose to the real
    # toolchain and the nixpkgs language server in this profile.
    (lib.hiPrio pkgs.rust-bin.stable.latest.default)
    (lib.hiPrio pkgs.rust-analyzer)
    pkgs.rustup
    pkgs.trzsz-ssh
  ] ++ reaPackages ++ optionalPkg "blood" ++ lib.optional (rom != null) rom;

  # Only a host with the rom package gets rom's config. xdg.configFile follows
  # XDG_CONFIG_HOME, which home.file.$HOME/.config does not.
  xdg.configFile."rom/config.toml" = lib.mkIf (rom != null) {
    text = ''
      format = "tree"
      icons = "auto"
      summary = "concise"
    '';
  };
  home.sessionPath = [ "$HOME/.local/bin" ]
    ++ lib.optional (pkgs.stdenv.hostPlatform.isDarwin && pkgs.stdenv.hostPlatform.isAarch64) "/opt/homebrew/bin";
  home.sessionVariables = {
    # The sops CLI on macOS looks under ~/Library by default; both hosts use
    # the same key path so an edit works from either one.
    SOPS_AGE_KEY_FILE = "${config.home.homeDirectory}/.config/sops/age/keys.txt";
    ANIX_PROJECTS_DIR = projectsDir;
  } // lib.optionalAttrs (projectsPath != null) {
    ANIX_SRC_ROOT = projectsPath;
  } // lib.optionalAttrs (macUserName != null) {
    ANIX_MAC_USER = macUserName;
    ANIX_MAC_HOME = "/Users/${macUserName}";
  };

  programs.ssh = {
    enable = true;
    enableDefaultConfig = false;
    settings =
      lib.optionalAttrs (macUserName != null) {
        "${macHost}" = {
          hostname = macHost;
          user = macUserName;
          identityFile = "~/.ssh/mac-builder";
        };
      }
      // lib.optionalAttrs (macUserName == null && anixUser != null) {
        "${anixHost}" = {
          hostname = anixHost;
          user = anixUser;
          port = 4597;
          identityFile = "~/.ssh/mac-builder";
        };
      };
  };

  # tssh reads this extended config; OpenSSH never parses it. UdpMode makes
  # tsshd the preferred transport for hosts that run it, while ssh keeps
  # using the normal TCP listener.
  home.file.".ssh/password" = {
    text = ''
      Host ${macHost}
        UdpMode yes
        TsshdPath /run/current-system/sw/bin/tsshd
    '';
  };

  # gh writes the path to its own store binary into .gitconfig. A gh update
  # leaves that helper stale, so refresh it on activation. Login state lives
  # in ~/.config/gh and is not touched.
  home.activation.ghAuthSetupGit = lib.hm.dag.entryAfter [ "writeBoundary" ] ''
    export PATH=${lib.makeBinPath [ pkgs.git ]}:$PATH
    run ${pkgs.gh}/bin/gh auth setup-git || true
  '';

  # TODO: shared packages, aliases, prompt.
}
