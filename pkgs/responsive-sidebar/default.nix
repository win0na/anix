{ lib, stdenv }:

stdenv.mkDerivation {
  pname = "responsive-sidebar";
  version = "0.1.0";

  src = ./.;

  dontBuild = true;
  dontConfigure = true;

  installPhase = ''
    runHook preInstall
    mkdir -p $out/plugins/responsive-sidebar
    cp -r bin herdr-plugin.toml README.md $out/plugins/responsive-sidebar/
    chmod +x $out/plugins/responsive-sidebar/bin/responsive_sidebar.py
    runHook postInstall
  '';

  meta = {
    description = "Dock herdr-sidebar wide and overlay it narrow";
    license = lib.licenses.mit;
    platforms = lib.platforms.unix;
  };
}
