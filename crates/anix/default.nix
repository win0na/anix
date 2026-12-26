{ lib, rustPlatform }:

let
  version = (builtins.fromTOML (builtins.readFile ./Cargo.toml)).package.version;
in
rustPlatform.buildRustPackage {
  pname = "anix";
  inherit version;

  src = lib.fileset.toSource {
    root = ../..;
    fileset = lib.fileset.unions [
      ../../Cargo.toml
      ../../Cargo.lock
      ../../crates
      ../../templates
    ];
  };

  cargoLock.lockFile = ../../Cargo.lock;

  # The package is the CLI; other workspace members have host-dependent
  # tests that the Nix sandbox cannot run.
  buildAndTestSubdir = "crates/anix";

  meta = with lib; {
    description = "Install and operate the anix hosts";
    homepage = "https://github.com/win0na/anix";
    license = licenses.gpl3Plus;
    mainProgram = "anix";
    platforms = [
      "x86_64-linux"
      "x86_64-darwin"
      "aarch64-darwin"
    ];
  };
}
