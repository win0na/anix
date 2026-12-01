{ lib, stdenv, rustPlatform, src }:

rustPlatform.buildRustPackage {
  pname = "herdr-bar";
  version = "0.14.0";

  inherit src;

  cargoLock.lockFile = "${src}/Cargo.lock";

  # Upstream tests need a real HOME with an age identity and wall-clock pane
  # ticks; they fail in the build sandbox and say nothing about the binary.
  doCheck = false;

  # Herdr resolves the manifest command relative to the plugin directory, so
  # keep the layout the manifest expects: `bin/herdr-bar` beside the toml.
  installPhase = ''
    runHook preInstall
    install -Dm755 "target/${stdenv.hostPlatform.rust.cargoShortTarget}/release/herdr-bar" $out/plugins/herdr-bar/bin/herdr-bar
    install -Dm644 herdr-plugin.toml $out/plugins/herdr-bar/herdr-plugin.toml
    runHook postInstall
  '';

  meta = {
    description = "Cmd+K command bar for Herdr";
    homepage = "https://github.com/jeffarese/herdr-bar";
    license = lib.licenses.mit;
    mainProgram = "herdr-bar";
    platforms = lib.platforms.unix;
  };
}
