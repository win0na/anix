# The official OpenCode CLI binary, pinned as the immutable seed and fallback.
# The self-updating copy lives in ~/.opencode/bin; Home Manager activation
# installs this one only when that copy is missing. Bump the version and hash
# together; npm publishes the tarball's sha512 integrity, not this sha256.
{
  lib,
  stdenv,
  fetchurl,
}:

stdenv.mkDerivation (finalAttrs: {
  pname = "opencode-official";
  version = "2.4.3";

  src = fetchurl {
    url = "https://registry.npmjs.org/@opencode/cli-linux-x64/-/cli-linux-x64-${finalAttrs.version}.tgz";
    hash = "sha256-4fvenAQbq1R4QhSdCSc/OHqkBi/aUfnBavfcM5q7Ab4=";
  };

  sourceRoot = "package";

  dontBuild = true;
  # The binary is a Bun executable with an embedded payload; keep it
  # byte-for-byte instead of letting fixup strip or patch it.
  dontStrip = true;
  dontPatchELF = true;

  installPhase = ''
    runHook preInstall
    install -Dm755 bin/opencode $out/bin/opencode
    runHook postInstall
  '';

  meta = {
    description = "Official OpenCode CLI binary (pinned seed and Nix fallback)";
    homepage = "https://opencode.ai";
    license = lib.licenses.mit;
    mainProgram = "opencode";
    platforms = [ "x86_64-linux" ];
    sourceProvenance = [ lib.sourceTypes.binaryNativeCode ];
  };
})
