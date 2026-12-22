{
  description = "anix: one flake for anix (NixOS-WSL) and amac (nix-darwin)";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    nixpkgs-2605.url = "github:NixOS/nixpkgs/nixos-26.05";

    nixos-wsl = {
      url = "github:nix-community/NixOS-WSL/main";
      inputs.nixpkgs.follows = "nixpkgs";
    };

    nix-darwin = {
      url = "github:LnL7/nix-darwin/nix-darwin-26.05";
      inputs.nixpkgs.follows = "nixpkgs-2605";
    };

    home-manager = {
      url = "github:nix-community/home-manager/master";
      inputs.nixpkgs.follows = "nixpkgs";
    };

    home-manager-2605 = {
      url = "github:nix-community/home-manager/release-26.05";
      inputs.nixpkgs.follows = "nixpkgs-2605";
    };

    # Each host follows its own nixpkgs channel, so sops-nix is pinned twice:
    # anix tracks unstable and amac tracks 26.05.
    sops-nix = {
      url = "github:Mic92/sops-nix";
      inputs.nixpkgs.follows = "nixpkgs";
    };

    sops-nix-2605 = {
      url = "github:Mic92/sops-nix";
      inputs.nixpkgs.follows = "nixpkgs-2605";
    };

    nix-homebrew = {
      url = "github:zhaofengli/nix-homebrew";
    };

    herdr-src = {
      url = "github:kitknox/herdr/rootshell-v0.1.10";
      flake = false;
    };

    # Herdr plugins pinned here because `herdr plugin install` fetches from
    # GitHub at activation time; activation links these store paths instead.
    herdr-bar-src = {
      url = "github:jeffarese/herdr-bar/d9cdd88cb734615e96b1c37ed17fc39be904f060";
      flake = false;
    };

    ttt-editor-src = {
      url = "github:eugenioenko/ttt/b51ae983e0f60599090e0b0061093dbece9b541f";
      flake = false;
    };

    # frex is a Rex plugin, not a Herdr one: tree, viewer and editor for the
    # terminal. Pinned so the Rex config can load it from the store instead
    # of cloning into the home directory at activation time.
    frex-src = {
      url = "github:antonarhipov/frex/2d8e6ec9ae71d7027e431a7b3ac95ab8e19c4a53";
      flake = false;
    };

    # Writing skills installed by home/default/skills.nix. Each follows `main`;
    # flake.lock pins the commit, and `anix rebuild --update` moves it.
    agent-skills-src = {
      url = "github:mblode/agent-skills/main";
      flake = false;
    };

    avoid-ai-writing-src = {
      url = "github:conorbronsdon/avoid-ai-writing/main";
      flake = false;
    };

    # Design and interaction skills pinned from main; flake.lock pins the commit.
    emil-skills-src = {
      url = "github:emilkowalski/skills/main";
      flake = false;
    };

    # Build output prettifier for nixos-rebuild and darwin-rebuild. rom pins
    # its own nixpkgs because it needs an unstable channel even on amac.
    rom = {
      url = "github:manic-systems/rom";
    };

    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };

    # Rex ships its own NixOS module and package. Do not follow our nixpkgs:
    # the flake packages a released binary and pins its own helpers.
    rex = {
      url = "https://pkgs.superlogical.com/rex/nix/preview.tar.gz";
    };
  };

  outputs = inputs@{ self, nixpkgs, nixpkgs-2605, nix-darwin, ... }:
    let
      # `local/` is gitignored, so `nix build .` cannot see it. Evaluate with a
      # `path:` ref (the CLI does) when the local config must apply.
      users =
        let
          fallback = {
            anix = "anix";
            amac = "amac";
            macHost = "amac";
            projectsDir = "src";
          };
          localFile = ./local/anix.toml;
        in
        fallback
        // (
          if builtins.pathExists localFile then
            builtins.fromTOML (builtins.readFile localFile)
          else if builtins.pathExists ./users.nix then
            import ./users.nix
          else
            { }
        );
      lib = nixpkgs.lib;
      builderKey =
        let
          file = ./local/mac-builder.pub;
        in
        if builtins.pathExists file then
          lib.removeSuffix "\n" (builtins.readFile file)
        else
          "";
      builderHostKey =
        let
          file = ./local/mac-host-key.b64;
          value =
            if builtins.pathExists file then
              lib.removeSuffix "\n" (builtins.readFile file)
            else
              "";
        in
        if value == "" then
          ""
        else if lib.hasPrefix "ssh-" value || lib.hasInfix " " value then
          throw ''
            local/mac-host-key.b64 holds a raw public key ("ssh-ed25519 ..."), but nix.conf
            wants the base64 of the key file itself. Delete the file and rerun `anix mac`
            to regenerate it.''
        else
          value;
      projectsDir =
        let
          anixHome = "/home/${users.anix}";
          amacHome = "/Users/${users.amac}";
          raw = users.projectsDir or "src";
          value = if raw == "/" then raw else lib.removeSuffix "/" raw;
          # Check the path inside a home root: the root's own `home` or
          # `Users` segment is not a protected name.
          homeRoot =
            if lib.hasPrefix "${anixHome}/" value then
              anixHome
            else if lib.hasPrefix "${amacHome}/" value then
              amacHome
            else
              null;
          inside = if homeRoot == null then value else lib.removePrefix "${homeRoot}/" value;
          segments = lib.filter (segment: segment != "") (lib.splitString "/" inside);
          # A hidden segment could export a key directory; a protected name
          # could put the Mac mount over a system folder.
          hiddenSegment = lib.any (segment: lib.hasPrefix "." segment) segments;
          blocked = [
            "applications"
            "desktop"
            "documents"
            "downloads"
            "library"
            "movies"
            "music"
            "pictures"
            "public"
            "system"
            "users"
          ];
          blockedSegment = lib.any (segment: lib.elem (lib.toLower segment) blocked) segments;
          underHome = homeRoot != null;
          underMnt = lib.hasPrefix "/mnt/" value
            && builtins.match "/mnt/[A-Za-z]/.+" value != null
            && builtins.match "/mnt/(wsl|wslg)(/.*)?" value == null;
        in
        if value == "" then
          "src"
        else if value == "/" then
          throw "projectsDir must not be /"
        else if lib.hasInfix "//" value then
          throw "projectsDir must not contain empty segments: ${value}"
        else if builtins.match "[A-Za-z0-9._/-]+" value == null then
          throw "projectsDir must use only letters, digits, dot, underscore, dash and slash: ${value}"
        else if hiddenSegment then
          throw "projectsDir must not contain a hidden segment: ${value}"
        else if value == anixHome || value == amacHome then
          throw "projectsDir must not be a home directory (${anixHome} or ${amacHome}): ${value}"
        else if blockedSegment then
          throw "projectsDir must not use a protected directory name: ${value}"
        else if lib.hasPrefix "/" value && !(underHome || underMnt) then
          throw "projectsDir must be under ${anixHome} or ${amacHome} or /mnt/<name>: ${value}"
        else
          value;

      timeZone =
        let
          value = users.timeZone or "UTC";
          segments = lib.splitString "/" value;
          emptySegment = lib.any (segment: segment == "") segments;
          badSegment = lib.any (segment: builtins.match "[A-Za-z0-9_+-]+" segment == null) segments;
        in
        if value == "" then
          throw "timeZone must not be empty"
        else if builtins.length segments > 3 then
          throw "timeZone must be UTC or Area/City or Area/Sub/Zone: ${value}"
        else if emptySegment then
          throw "timeZone must not contain empty segments: ${value}"
        else if badSegment then
          throw "timeZone must use only letters, digits, underscore, plus and dash: ${value}"
        else
          value;

      # Host-local feature flags. `local/` is gitignored, so an absent file is
      # the normal CI and pre-install state and means both features are off.
      # The key list is shared with crates/anix/src/host.rs; keep them equal.
      hostFlags =
        let
          file = ./local/host.toml;
          allowed = [
            "tailscale"
            "rex"
          ];
          data =
            if builtins.pathExists file then
              builtins.fromTOML (builtins.readFile file)
            else
              { };
          unknown = builtins.filter (name: !builtins.elem name allowed) (builtins.attrNames data);
          notBool = builtins.filter (name: !builtins.isBool data.${name}) (builtins.attrNames data);
        in
        if unknown != [ ] then
          throw "local/host.toml has unknown keys: ${lib.concatStringsSep ", " unknown}; allowed: ${lib.concatStringsSep ", " allowed}"
        else if notBool != [ ] then
          throw "local/host.toml values must be true or false: ${lib.concatStringsSep ", " notBool}"
        else
          {
            tailscale = data.tailscale or false;
            rex = data.rex or false;
          };

      darwinFor = hostSystem: nix-darwin.lib.darwinSystem {
        system = hostSystem;
        modules = [ ./hosts/amac ];
        specialArgs = {
          inherit inputs hostSystem projectsDir builderKey timeZone;
          macHost = users.macHost or "amac";
          anixHost = users.anixHost or "anix";
          anixUser = users.anix;
          userName = users.amac;
          rexEnabled = hostFlags.rex;
          tailscaleEnabled = hostFlags.tailscale;
        };
      };

      # The sealed embedded userland the iOS app installs: the anix CLI, Nix,
      # BusyBox and a runtime marker, packed into the archive format
      # crates/anix-host/src/bootstrap verifies. Parametric over the package
      # set so the native x86_64-linux build and the aarch64-linux iOS target
      # share one definition.
      bootstrapFor = system: pkgs:
        let
          # The guest root has no dynamic loader at the absolute /nix/store
          # paths a native glibc binary names in PT_INTERP. On Linux the
          # archive therefore carries static musl CLI, Nix and BusyBox
          # binaries. Darwin's simulator fixture only exercises manifest and
          # resource handling, so it keeps the native nixpkgs binaries.
          staticPkgs = pkgs.pkgsStatic;
          isLinux = pkgs.stdenv.hostPlatform.isLinux;
          # The bootstrap only needs the CLI binary. Its test suite includes
          # privilege-dependent anix-emu tests that the Nix sandbox cannot
          # run; scripts/check.sh runs the tests outside the sandbox.
          cli = (if isLinux then staticPkgs.callPackage ./crates/anix { } else pkgs.anix)
            .overrideAttrs (old: {
              doCheck = false;
              # The CLI's meta.platforms omits aarch64-linux, the real iOS
              # target; the bootstrap variant needs it to evaluate.
              meta = (old.meta or { }) // {
                platforms = lib.platforms.unix;
              };
            });
          # Nix 2.35 uses SYS_close_range without including <sys/syscall.h>,
          # which breaks the musl static build. Force-include the header in
          # every Nix component so the static binary compiles. The bootstrap
          # only carries the nix executable, so take the nix-cli component and
          # skip the test, manual, and documentation components in
          # nix-everything.
          nixStatic = staticPkgs.nixVersions.nix_2_35.overrideAllMesonComponents (
            finalAttrs: prevAttrs: {
              env = (prevAttrs.env or { }) // {
                NIX_CFLAGS_COMPILE =
                  ((prevAttrs.env or { }).NIX_CFLAGS_COMPILE or "") + " -include sys/syscall.h";
              };
            }
          );
          nixPackage = if isLinux then nixStatic.nix-cli else pkgs.nix;
          busyboxPackage = if isLinux then staticPkgs.busybox else pkgs.busybox;
          emuVersion =
            (builtins.fromTOML (builtins.readFile ./crates/anix-emu/Cargo.toml)).package.version;
          hostVersion =
            (builtins.fromTOML (builtins.readFile ./crates/anix-host/Cargo.toml)).package.version;
          # The packer is a build-time helper from anix-host, not a user tool.
          packer = pkgs.rustPlatform.buildRustPackage {
            pname = "anix-bootstrap-pack";
            version = hostVersion;
            src = lib.fileset.toSource {
              root = ./.;
              fileset = lib.fileset.unions [
                ./Cargo.toml
                ./Cargo.lock
                ./crates
              ];
            };
            cargoLock.lockFile = ./Cargo.lock;
            cargoBuildFlags = [
              "-p"
              "anix-host"
              "--bin"
              "anix-bootstrap-pack"
            ];
            doCheck = false;
            meta.mainProgram = "anix-bootstrap-pack";
          };
          version = "${cli.version}+emu.${emuVersion}";
        in
        pkgs.runCommand "anix-bootstrap-${system}" {
          nativeBuildInputs = [ pkgs.gzip ];
          meta = {
            description = "Sealed embedded iOS bootstrap: Nix, anix CLI and BusyBox";
            platforms = [ system ];
          };
        } ''
          root=$TMPDIR/root
          mkdir -p "$root/bin" "$root/etc/anix" "$root/nix"

          # The CLI for the target.
          cp ${cli}/bin/anix "$root/bin/anix"

          # Nix from nixpkgs. The wrapper output is a tree of symlinks into the
          # real store paths; dereference them so the sealed archive carries
          # regular files only.
          cp -rL ${nixPackage}/. "$root/nix/"

          # BusyBox is the base userland on Linux. The applet symlinks are
          # installed from the single binary at activation, so the archive
          # carries one copy. Darwin has no BusyBox, so the simulator fixture
          # carries bash instead.
          ${lib.optionalString pkgs.stdenv.hostPlatform.isDarwin ''
            install -Dm755 ${pkgs.bash}/bin/bash "$root/bin/bash"
          ''}
          ${lib.optionalString (!pkgs.stdenv.hostPlatform.isDarwin) ''
            install -Dm755 ${busyboxPackage}/bin/busybox "$root/bin/busybox"
          ''}

          # The runtime is linked into the iOS app; the marker records which
          # anix-emu version that runtime came from.
          printf '{"runtime":"anix-emu","version":"%s"}\n' ${lib.escapeShellArg emuVersion} \
            > "$root/etc/anix/runtime.json"

          ${packer}/bin/anix-bootstrap-pack \
            --source "$root" \
            --version ${lib.escapeShellArg version} \
            --schema 1 \
            --archive "$TMPDIR/bootstrap.tar" \
            --manifest "$TMPDIR/manifest.json"

          # The manifest pins the sealed (uncompressed) tar; the gzip is the
          # transport form the app embeds and decompresses before installing.
          mkdir -p "$out"
          gzip -9n -c "$TMPDIR/bootstrap.tar" > "$out/bootstrap.tar.gz"
          cp "$TMPDIR/manifest.json" "$out/manifest.json"
        '';
    in
    {
      nixosConfigurations.anix = nixpkgs.lib.nixosSystem {
        system = "x86_64-linux";
        modules = [ ./hosts/anix ];
        specialArgs = {
          inherit inputs projectsDir builderKey builderHostKey timeZone;
          macHost = users.macHost or "amac";
          userName = users.anix;
          macUserName = users.amac;
          rexEnabled = hostFlags.rex;
          tailscaleEnabled = hostFlags.tailscale;
        };
      };

      darwinConfigurations.amac = darwinFor "aarch64-darwin";
      darwinConfigurations.amac-intel = darwinFor "x86_64-darwin";

      overlays.default = import ./overlays;

      packages =
        let
          herdrOverlay = import ./overlays/herdr.nix { inherit (inputs) herdr-src; };
          herdrPluginsOverlay = import ./overlays/herdr-plugins.nix {
            inherit (inputs) herdr-bar-src ttt-editor-src;
          };
          frexOverlay = import ./overlays/frex.nix { src = inputs.frex-src; };
          overlays = [
            inputs.rust-overlay.overlays.default
            herdrOverlay
            herdrPluginsOverlay
            frexOverlay
            (import ./overlays/default.nix)
          ];
          pkgsFor = channel: system: import channel { inherit system overlays; };
        in
        {
          x86_64-linux.anix = (pkgsFor nixpkgs "x86_64-linux").anix;
          x86_64-linux.fff-mcp = (pkgsFor nixpkgs "x86_64-linux").fff-mcp;
          x86_64-linux.jadx-headless-mcp = (pkgsFor nixpkgs "x86_64-linux").jadx-headless-mcp;
          x86_64-linux.kuna = (pkgsFor nixpkgs "x86_64-linux").kuna;
          x86_64-linux.hcli = (pkgsFor nixpkgs "x86_64-linux").hcli;
          x86_64-linux.rea = (pkgsFor nixpkgs "x86_64-linux").rea;
          x86_64-linux.frex = (pkgsFor nixpkgs "x86_64-linux").frex;
          x86_64-linux.herdr = (pkgsFor nixpkgs "x86_64-linux").herdr;
          x86_64-linux.herdr-bar = (pkgsFor nixpkgs "x86_64-linux").herdr-bar;
          x86_64-linux.herdr-sidebar = (pkgsFor nixpkgs "x86_64-linux").herdr-sidebar;
          x86_64-linux.responsive-sidebar = (pkgsFor nixpkgs "x86_64-linux").responsive-sidebar;
          x86_64-linux.ttt = (pkgsFor nixpkgs "x86_64-linux").ttt;
          x86_64-linux.ttt-editor = (pkgsFor nixpkgs "x86_64-linux").ttt-editor;
          x86_64-linux.tsshd = (pkgsFor nixpkgs "x86_64-linux").tsshd;
          x86_64-linux.anix-bootstrap =
            bootstrapFor "x86_64-linux" (pkgsFor nixpkgs "x86_64-linux");
          # The real iOS target. It needs an aarch64-linux builder, so it is
          # defined here but not built by the native gate.
          aarch64-linux.anix-bootstrap =
            bootstrapFor "aarch64-linux" (pkgsFor nixpkgs "aarch64-linux");
          aarch64-darwin.anix = (pkgsFor nixpkgs-2605 "aarch64-darwin").anix;
          # The simulator fixture only needs a valid archive and manifest for
          # the runner system; the device archive is the aarch64-linux one.
          aarch64-darwin.anix-bootstrap =
            bootstrapFor "aarch64-darwin" (pkgsFor nixpkgs-2605 "aarch64-darwin");
          aarch64-darwin.brew-shim = (pkgsFor nixpkgs-2605 "aarch64-darwin").brew-shim;
          aarch64-darwin.fff-mcp = (pkgsFor nixpkgs-2605 "aarch64-darwin").fff-mcp;
          aarch64-darwin.jadx-headless-mcp = (pkgsFor nixpkgs-2605 "aarch64-darwin").jadx-headless-mcp;
          aarch64-darwin.kuna = (pkgsFor nixpkgs-2605 "aarch64-darwin").kuna;
          aarch64-darwin.hcli = (pkgsFor nixpkgs-2605 "aarch64-darwin").hcli;
          aarch64-darwin.rea = (pkgsFor nixpkgs-2605 "aarch64-darwin").rea;
          aarch64-darwin.frex = (pkgsFor nixpkgs-2605 "aarch64-darwin").frex;
          aarch64-darwin.herdr = (pkgsFor nixpkgs-2605 "aarch64-darwin").herdr;
          aarch64-darwin.herdr-sidebar = (pkgsFor nixpkgs-2605 "aarch64-darwin").herdr-sidebar;
          aarch64-darwin.ttt = (pkgsFor nixpkgs-2605 "aarch64-darwin").ttt;
          x86_64-darwin.anix = (pkgsFor nixpkgs-2605 "x86_64-darwin").anix;
          x86_64-darwin.brew-shim = (pkgsFor nixpkgs-2605 "x86_64-darwin").brew-shim;
          x86_64-darwin.fff-mcp = (pkgsFor nixpkgs-2605 "x86_64-darwin").fff-mcp;
          x86_64-darwin.jadx-headless-mcp = (pkgsFor nixpkgs-2605 "x86_64-darwin").jadx-headless-mcp;
          x86_64-darwin.kuna = (pkgsFor nixpkgs-2605 "x86_64-darwin").kuna;
          x86_64-darwin.hcli = (pkgsFor nixpkgs-2605 "x86_64-darwin").hcli;
          x86_64-darwin.rea = (pkgsFor nixpkgs-2605 "x86_64-darwin").rea;
          x86_64-darwin.frex = (pkgsFor nixpkgs-2605 "x86_64-darwin").frex;
          x86_64-darwin.herdr = (pkgsFor nixpkgs-2605 "x86_64-darwin").herdr;
          x86_64-darwin.herdr-sidebar = (pkgsFor nixpkgs-2605 "x86_64-darwin").herdr-sidebar;
          x86_64-darwin.ttt = (pkgsFor nixpkgs-2605 "x86_64-darwin").ttt;
        };

      # `nix run <config>#anix -- <command>` needs an app, not just a package.
      # Every system that exposes the CLI gets the same wrapper.
      apps =
        let
          app = system: {
            type = "app";
            program = "${self.packages.${system}.anix}/bin/anix";
          };
        in
        {
          x86_64-linux.anix = app "x86_64-linux";
          aarch64-darwin.anix = app "aarch64-darwin";
          x86_64-darwin.anix = app "x86_64-darwin";
        };
    };
}
