{ lib, stdenv, fetchurl }:

let
  version = "1.14.0";
  base = "https://github.com/eugenioenko/ttt/releases/download/v${version}";
  src =
    if stdenv.hostPlatform.isDarwin && stdenv.hostPlatform.isAarch64 then
      fetchurl {
        url = "${base}/ttt-darwin-arm64";
        hash = "sha256-wVYTqvt8HKhKgq0Osx4HVdTPeCusO5Mb8w/x0yGFdtU=";
      }
    else if stdenv.hostPlatform.isDarwin then
      fetchurl {
        url = "${base}/ttt-darwin-amd64";
        hash = "sha256-T5wt4Mj85EdsQx9JCf+ohzYgYOlySIxil2kkIcV2yZQ=";
      }
    else
      fetchurl {
        url = "${base}/ttt-linux-amd64";
        hash = "sha256-9eQaPRVoO5v2W5lcdDukaQvHBn+dd4bv5wKXc3Qzq10=";
      };
in
stdenv.mkDerivation {
  pname = "ttt";
  inherit version src;

  dontUnpack = true;

  installPhase = ''
    mkdir -p $out/bin
    cp $src $out/bin/ttt
    chmod 755 $out/bin/ttt
  '';

  meta = with lib; {
    description = "IDE that lives in your terminal";
    homepage = "https://tttedit.dev";
    license = licenses.mit;
    mainProgram = "ttt";
    platforms = [ "x86_64-linux" "x86_64-darwin" "aarch64-darwin" ];
  };
}
