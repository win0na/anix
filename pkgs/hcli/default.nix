{ lib, stdenv, fetchurl, autoPatchelfHook, zlib }:

let
  version = "0.29.3";
  base = "https://github.com/HexRaysSA/ida-hcli/releases/download/v${version}";
  package =
    if stdenv.hostPlatform.isLinux && stdenv.hostPlatform.isx86_64 then {
      asset = "hcli-linux-x86_64";
      hash = "sha256-ldmg/UXN5MxrmkFtpI6dAV7ATb7nACSe/pobexc3WDc=";
    }
    else if stdenv.hostPlatform.isLinux && stdenv.hostPlatform.isAarch64 then {
      asset = "hcli-linux-aarch64";
      hash = "sha256-EAFuXGko5HI4NeugqVvHu38h77bzuxId9Kk9jzftne0=";
    }
    else if stdenv.hostPlatform.isDarwin && stdenv.hostPlatform.isAarch64 then {
      asset = "hcli-mac-arm64";
      hash = "sha256-Cl/sBnEM76ZBgltrErSEkJPLkL7kQkyNYCqsIGdNLHs=";
    }
    else if stdenv.hostPlatform.isDarwin && stdenv.hostPlatform.isx86_64 then {
      asset = "hcli-mac-x86_64";
      hash = "sha256-RwE+BSYwomnCXHVu6jlA5r1YemWEMP7ndq9vygILq8c=";
    }
    else
      throw "hcli ${version} has no release for ${stdenv.hostPlatform.system}";
  binary = "${package.asset}-${version}";
in
stdenv.mkDerivation {
  pname = "hcli";
  inherit version;

  src = fetchurl {
    url = "${base}/${binary}";
    inherit (package) hash;
  };

  dontUnpack = true;
  dontStrip = true;

  nativeBuildInputs = lib.optional (stdenv.hostPlatform.isLinux && autoPatchelfHook != null) autoPatchelfHook;
  buildInputs = lib.optional stdenv.hostPlatform.isLinux zlib
    ++ lib.optional stdenv.hostPlatform.isLinux stdenv.cc.cc.lib;

  installPhase = ''
    runHook preInstall
    install -Dm755 $src $out/bin/hcli
    runHook postInstall
  '';

  meta = with lib; {
    description = "Hex-Rays CLI for downloading IDA installers and managing IDA installations";
    homepage = "https://github.com/HexRaysSA/ida-hcli";
    license = licenses.mit;
    mainProgram = "hcli";
    platforms = [
      "x86_64-linux"
      "aarch64-linux"
      "aarch64-darwin"
      "x86_64-darwin"
    ];
    sourceProvenance = [ lib.sourceTypes.binaryNativeCode ];
  };
}
