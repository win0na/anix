{ lib, rustPlatform, git }:

rustPlatform.buildRustPackage {
  pname = "rex-anix-blocks";
  version = "0.1.0";

  src = lib.cleanSourceWith {
    src = ./.;
    filter = path: type:
      lib.cleanSourceFilter path type
      && builtins.baseNameOf (toString path) != "target";
  };
  cargoLock.lockFile = ./Cargo.lock;

  nativeCheckInputs = [ git ];

  meta = with lib; {
    description = "Rex block plugin for anix: tree, viewer, and opener proxy";
    license = with licenses; [ mit asl20 ];
    mainProgram = "rex-anix-blocks";
    platforms = lib.platforms.linux ++ lib.platforms.darwin;
  };
}
