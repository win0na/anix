{ lib, stdenv, src }:

# The plugin is shell scripts plus a manifest; herdr only registers it when
# linked and never runs the manifest's build step, so nothing is downloaded.
stdenv.mkDerivation {
  pname = "ttt-editor";
  version = "0.1.2";

  inherit src;

  dontBuild = true;
  dontConfigure = true;

  installPhase = ''
    runHook preInstall
    mkdir -p $out/plugins
    cp -r herdr-plugin $out/plugins/ttt-editor
    chmod +x $out/plugins/ttt-editor/scripts/*.sh
    runHook postInstall
  '';

  meta = {
    description = "ttt editor plugin for Herdr";
    homepage = "https://github.com/eugenioenko/ttt";
    license = lib.licenses.mit;
    platforms = lib.platforms.unix;
  };
}
