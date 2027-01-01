{ lib, rustPlatform }:

let
  version = (builtins.fromTOML (builtins.readFile ./Cargo.toml)).package.version;
in
rustPlatform.buildRustPackage {
  pname = "anix";
  inherit version;

  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [
      ./Cargo.toml
      ./Cargo.lock
      ./src
    ];
  };

  cargoLock.lockFile = ./Cargo.lock;

  meta = {
    description = "Install and operate anix hosts";
    homepage = "https://github.com/win0na/anix";
    license = lib.licenses.mit;
    mainProgram = "anix";
    platforms = [ "x86_64-linux" ];
  };
}