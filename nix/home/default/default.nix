{ config, lib, pkgs, inputs, userName, anixHost ? "anix", anixUser ? null, projectsDir ? "src", projectsPath ? null, ... }:

let
  # Fall back to the plain rebuild log when no rom package is available.
  rom = inputs.rom.packages.${pkgs.stdenv.hostPlatform.system}.rom or null;
  pkgAvailable = name:
    builtins.hasAttr name pkgs
    && lib.meta.availableOn pkgs.stdenv.hostPlatform pkgs.${name}
    && !(pkgs.${name}.meta.broken or false);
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
    ./ghostwriter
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
  home.sessionPath = [ "$HOME/.local/bin" ];
  home.sessionVariables = {
    SOPS_AGE_KEY_FILE = "${config.home.homeDirectory}/.config/sops/age/keys.txt";
    ANIX_PROJECTS_DIR = projectsDir;
  } // lib.optionalAttrs (projectsPath != null) {
    ANIX_SRC_ROOT = projectsPath;
  };

  programs.ssh = {
    enable = true;
    enableDefaultConfig = false;
    settings = lib.optionalAttrs (anixUser != null) {
      "${anixHost}" = {
        hostname = anixHost;
        user = anixUser;
        port = 4597;
        identityFile = "~/.ssh/mac-builder";
      };
    };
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
