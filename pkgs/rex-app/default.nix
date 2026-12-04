{
  lib,
  stdenvNoCC,
  fetchurl,
  undmg,
}:

stdenvNoCC.mkDerivation (finalAttrs: {
  pname = "rex-app";
  version = "1.0.0-2275";

  src = fetchurl {
    url = "https://dl.superlogical.com/public/rex-app/stable/Rex-${finalAttrs.version}.dmg";
    hash = "sha256-bDkZ7sG1zKglqY/LvMSTadlmOuCRzz7IHbShTUCkbb0=";
  };

  nativeBuildInputs = [ undmg ];

  unpackPhase = ''
    runHook preUnpack
    undmg "$src"
    runHook postUnpack
  '';

  sourceRoot = ".";

  installPhase = ''
    runHook preInstall
    mkdir -p "$out/Applications"
    /usr/bin/ditto "Rex.app" "$out/Applications/Rex.app"
    test -f "$out/Applications/Rex.app/Contents/Info.plist"
    /usr/bin/codesign --verify --deep --strict "$out/Applications/Rex.app"
    runHook postInstall
  '';

  # Nix's fixup would rewrite the bundle and invalidate Sparkle's signature.
  dontFixup = true;

  meta = {
    description = "Rex app bundle for macOS";
    homepage = "https://superlogical.com/rex";
    license = lib.licenses.unfree;
    sourceProvenance = with lib.sourceTypes; [ binaryNativeCode ];
    platforms = lib.platforms.darwin;
  };
})
