{ lib, stdenv, fetchurl, autoPatchelfHook }:

let
  version = "1.1000";
  base = "https://github.com/Noelo-Lab/kuna/releases/download/v${version}";
  package =
    if stdenv.hostPlatform.isLinux && stdenv.hostPlatform.isx86_64 then {
      asset = "linux-x86_64";
      hash = "sha256-IWVWh0EKjleCrAwos4QXQGEnKGtN1Js1ufEJ2FtiEJk=";
    }
    else if stdenv.hostPlatform.isLinux && stdenv.hostPlatform.isAarch64 then {
      asset = "linux-arm64";
      hash = "sha256-flMMNgz07NUpyIebLbzcpAIB4Y/cwgAq5ayM8XL+FrU=";
    }
    else if stdenv.hostPlatform.isDarwin && stdenv.hostPlatform.isAarch64 then {
      asset = "macos-arm64";
      hash = "sha256-6I6qhg1pcGptnC7yivInQkM1ZnOXzKVShcmWn1hiATM=";
    }
    else if stdenv.hostPlatform.isDarwin && stdenv.hostPlatform.isx86_64 then {
      asset = "macos-x86_64";
      hash = "sha256-kcJsOhoMX894BtWEd1nFBi//3GNPvDV6caic6jUuTyM=";
    }
    else
      throw "kuna ${version} has no release for ${stdenv.hostPlatform.system}";
  archive = "kuna-v${version}-${package.asset}.tar.gz";
in
stdenv.mkDerivation {
  pname = "kuna";
  inherit version;

  src = fetchurl {
    url = "${base}/${archive}";
    inherit (package) hash;
  };

  sourceRoot = "kuna-v${version}-${package.asset}";

  nativeBuildInputs = lib.optional (stdenv.hostPlatform.isLinux && autoPatchelfHook != null) autoPatchelfHook;
  buildInputs = lib.optional stdenv.hostPlatform.isLinux stdenv.cc.cc.lib;

  dontStrip = true;

  installPhase = ''
    runHook preInstall
    install -Dm755 kuna $out/bin/kuna
    install -Dm644 LICENSE $out/share/licenses/kuna/LICENSE
    install -Dm644 NOTICE $out/share/licenses/kuna/NOTICE
    runHook postInstall
  '';

  meta = with lib; {
    description = "Fast decompiler for native binaries (REA's verified 1.1000 release)";
    homepage = "https://github.com/Noelo-Lab/kuna";
    license = licenses.asl20;
    mainProgram = "kuna";
    platforms = [
      "x86_64-linux"
      "aarch64-linux"
      "aarch64-darwin"
      "x86_64-darwin"
    ];
    sourceProvenance = [ lib.sourceTypes.binaryNativeCode ];
  };
}
