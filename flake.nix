{
  description = "anix: a NixOS-first flavor and standalone distro";

  inputs = {
    # The Punktfunk binary cache is built against its pinned nixpkgs. Anix
    # follows that pin so the host and its packages share the same store paths.
    punktfunk.url = "git+https://git.unom.io/unom/punktfunk?ref=nix-stable";
    nixpkgs.follows = "punktfunk/nixpkgs";

    flake-parts = {
      url = "github:hercules-ci/flake-parts";
      inputs.nixpkgs-lib.follows = "nixpkgs";
    };

    den = {
      url = "github:denful/den";
    };

    home-manager = {
      url = "github:nix-community/home-manager/master";
      inputs.nixpkgs.follows = "nixpkgs";
    };

    sops-nix = {
      url = "github:Mic92/sops-nix";
      inputs.nixpkgs.follows = "nixpkgs";
    };

    nixos-wsl = {
      url = "github:nix-community/NixOS-WSL/main";
      inputs.nixpkgs.follows = "nixpkgs";
    };

    nixos-hardware = {
      url = "github:NixOS/nixos-hardware/master";
      inputs.nixpkgs.follows = "nixpkgs";
    };

    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };

    heronite = {
      url = "github:RafaelGoulartB/Heronite";
    };

    rex = {
      url = "https://pkgs.superlogical.com/rex/nix/preview.tar.gz";
    };

    rom = {
      url = "github:manic-systems/rom";
    };

    agent-skills-src = {
      url = "github:mblode/agent-skills/main";
      flake = false;
    };

    avoid-ai-writing-src = {
      url = "github:conorbronsdon/avoid-ai-writing/main";
      flake = false;
    };

    emil-skills-src = {
      url = "github:emilkowalski/skills/main";
      flake = false;
    };
  };

  outputs = inputs:
    inputs.flake-parts.lib.mkFlake { inherit inputs; } {
      imports = [
        inputs.den.flakeModule
        ./nix/flake.nix
      ];
    };
}
