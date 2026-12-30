{
  description = "anix: one flake for anix (bare-metal NixOS), awsl (NixOS-WSL), and amac (nix-darwin)";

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
            anixHost = "anix";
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
      # The key list is shared with pkgs/anix-cli/src/host.rs; keep them equal.
      hostFlags =
        let
          file = ./local/host.toml;
          allowed = [
            "tailscale"
            "tailscaleBackend"
            "rex"
          ];
          boolKeys = [
            "tailscale"
            "rex"
          ];
          data =
            if builtins.pathExists file then
              builtins.fromTOML (builtins.readFile file)
            else
              { };
          unknown = builtins.filter (name: !builtins.elem name allowed) (builtins.attrNames data);
          notBool = builtins.filter (
            name: builtins.elem name boolKeys && !builtins.isBool data.${name}
          ) (builtins.attrNames data);
          backend = data.tailscaleBackend or "daemon";
        in
        if unknown != [ ] then
          throw "local/host.toml has unknown keys: ${lib.concatStringsSep ", " unknown}; allowed: ${lib.concatStringsSep ", " allowed}"
        else if notBool != [ ] then
          throw "local/host.toml values must be true or false: ${lib.concatStringsSep ", " notBool}"
        else if !builtins.isString backend || !builtins.elem backend [ "app" "daemon" ] then
          throw "local/host.toml tailscaleBackend must be \"app\" or \"daemon\""
        else
          {
            tailscale = data.tailscale or false;
            rex = data.rex or false;
            tailscaleBackend = backend;
          };

      darwinFor = hostSystem: nix-darwin.lib.darwinSystem {
        system = hostSystem;
        modules = [ ./hosts/amac ];
        specialArgs = {
          inherit inputs hostSystem projectsDir builderKey timeZone;
          macHost = users.macHost or "amac";
          anixHost = users.anixHost;
          anixUser = users.anix;
          userName = users.amac;
          rexEnabled = hostFlags.rex;
          tailscaleEnabled = hostFlags.tailscale;
          tailscaleBackend = hostFlags.tailscaleBackend;
        };
      };
      installerSystem = nixpkgs.lib.nixosSystem {
        system = "x86_64-linux";
        modules = [ ./installer ];
      };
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
      nixosConfigurations.anix-installer = installerSystem;
      nixosConfigurations.awsl = nixpkgs.lib.nixosSystem {
        system = "x86_64-linux";
        modules = [ ./hosts/awsl ];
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
          overlays = [
            inputs.rust-overlay.overlays.default
            herdrOverlay
            herdrPluginsOverlay
            (import ./overlays/default.nix)
          ];
          pkgsFor = channel: system: import channel { inherit system overlays; };
        in
        {
          x86_64-linux.anix = (pkgsFor nixpkgs "x86_64-linux").anix-cli;
          x86_64-linux.anix-installer = installerSystem.config.system.build.anixInstallerStaging;
          x86_64-linux.anix-installer-squashfs = installerSystem.config.system.build.anixInstallerSquashfs;
          x86_64-linux.fff-mcp = (pkgsFor nixpkgs "x86_64-linux").fff-mcp;
          x86_64-linux.jadx-headless-mcp = (pkgsFor nixpkgs "x86_64-linux").jadx-headless-mcp;
          x86_64-linux.kuna = (pkgsFor nixpkgs "x86_64-linux").kuna;
          x86_64-linux.hcli = (pkgsFor nixpkgs "x86_64-linux").hcli;
          x86_64-linux.rea = (pkgsFor nixpkgs "x86_64-linux").rea;
          x86_64-linux.rex-anix-blocks = (pkgsFor nixpkgs "x86_64-linux").rex-anix-blocks;
          x86_64-linux.herdr = (pkgsFor nixpkgs "x86_64-linux").herdr;
          x86_64-linux.herdr-bar = (pkgsFor nixpkgs "x86_64-linux").herdr-bar;
          x86_64-linux.herdr-sidebar = (pkgsFor nixpkgs "x86_64-linux").herdr-sidebar;
          x86_64-linux.responsive-sidebar = (pkgsFor nixpkgs "x86_64-linux").responsive-sidebar;
          x86_64-linux.ttt = (pkgsFor nixpkgs "x86_64-linux").ttt;
          x86_64-linux.ttt-editor = (pkgsFor nixpkgs "x86_64-linux").ttt-editor;
          x86_64-linux.tsshd = (pkgsFor nixpkgs "x86_64-linux").tsshd;
          x86_64-linux.blood = (pkgsFor nixpkgs "x86_64-linux").blood;
          aarch64-darwin.anix = (pkgsFor nixpkgs-2605 "aarch64-darwin").anix-cli;
          aarch64-darwin.brew-shim = (pkgsFor nixpkgs-2605 "aarch64-darwin").brew-shim;
          aarch64-darwin.fff-mcp = (pkgsFor nixpkgs-2605 "aarch64-darwin").fff-mcp;
          aarch64-darwin.jadx-headless-mcp = (pkgsFor nixpkgs-2605 "aarch64-darwin").jadx-headless-mcp;
          aarch64-darwin.kuna = (pkgsFor nixpkgs-2605 "aarch64-darwin").kuna;
          aarch64-darwin.hcli = (pkgsFor nixpkgs-2605 "aarch64-darwin").hcli;
          aarch64-darwin.rea = (pkgsFor nixpkgs-2605 "aarch64-darwin").rea;
          aarch64-darwin.rex-anix-blocks = (pkgsFor nixpkgs-2605 "aarch64-darwin").rex-anix-blocks;
          aarch64-darwin.herdr = (pkgsFor nixpkgs-2605 "aarch64-darwin").herdr;
          aarch64-darwin.herdr-sidebar = (pkgsFor nixpkgs-2605 "aarch64-darwin").herdr-sidebar;
          aarch64-darwin.ttt = (pkgsFor nixpkgs-2605 "aarch64-darwin").ttt;
          aarch64-darwin.blood = (pkgsFor nixpkgs-2605 "aarch64-darwin").blood;
          x86_64-darwin.anix = (pkgsFor nixpkgs-2605 "x86_64-darwin").anix-cli;
          x86_64-darwin.brew-shim = (pkgsFor nixpkgs-2605 "x86_64-darwin").brew-shim;
          x86_64-darwin.fff-mcp = (pkgsFor nixpkgs-2605 "x86_64-darwin").fff-mcp;
          x86_64-darwin.jadx-headless-mcp = (pkgsFor nixpkgs-2605 "x86_64-darwin").jadx-headless-mcp;
          x86_64-darwin.kuna = (pkgsFor nixpkgs-2605 "x86_64-darwin").kuna;
          x86_64-darwin.hcli = (pkgsFor nixpkgs-2605 "x86_64-darwin").hcli;
          x86_64-darwin.rea = (pkgsFor nixpkgs-2605 "x86_64-darwin").rea;
          x86_64-darwin.rex-anix-blocks = (pkgsFor nixpkgs-2605 "x86_64-darwin").rex-anix-blocks;
          x86_64-darwin.herdr = (pkgsFor nixpkgs-2605 "x86_64-darwin").herdr;
          x86_64-darwin.herdr-sidebar = (pkgsFor nixpkgs-2605 "x86_64-darwin").herdr-sidebar;
          x86_64-darwin.ttt = (pkgsFor nixpkgs-2605 "x86_64-darwin").ttt;
        };
    };
}
