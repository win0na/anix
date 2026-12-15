{ lib, stdenv, fetchurl }:

stdenv.mkDerivation {
  pname = "jadx-headless-mcp";
  version = "0.8.0";

  src = fetchurl {
    url = "https://github.com/1013503897/jadx-headless-mcp/releases/download/v0.8.0/jadx-headless-mcp-0.8.0-all.jar";
    hash = "sha256-S5oBwjhFwSPCF4QBgtK18sJqfKIN7D0IgQsxD8gKI3I=";
  };

  dontUnpack = true;
  dontBuild = true;
  dontStrip = true;

  installPhase = ''
    runHook preInstall
    install -Dm644 $src $out/share/jadx-headless-mcp/jadx-headless-mcp-0.8.0-all.jar
    runHook postInstall
  '';

  meta = with lib; {
    description = "Headless JADX MCP bridge JAR used by REA's Android provider";
    homepage = "https://github.com/1013503897/jadx-headless-mcp";
    license = licenses.asl20;
    platforms = platforms.all;
  };
}
