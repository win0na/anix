# The official OpenCode CLI binary, pinned as the immutable seed and fallback.
# The self-updating copy lives in ~/.opencode/bin; Home Manager activation
# installs this one only when that copy is missing. Bump the version and hash
# together; hashes are the npm tarball's sha512 integrity.
{
  lib,
  stdenv,
  fetchurl,
}:

let
  # npm publishes one tarball per platform. Keep the version in step so the
  # pinned seed and the self-updated copy speak the same protocol.
  package =
    if stdenv.hostPlatform.isDarwin && stdenv.hostPlatform.isAarch64 then {
      name = "cli-darwin-arm64";
      hash = "sha512-mgAUxpX7mVpQRyMUaEFw2/bZI6GiVSr56aCCEShJGHRB+AYIG9bZhj/+v4VCITClBbUVKxu8PV1Q6F2tWAYtHw==";
    }
    else if stdenv.hostPlatform.isDarwin then {
      name = "cli-darwin-x64";
      hash = "sha512-co0JHA+WZ+C+/0DY4kt15R5+IVCOPWLJZO/nlOef4NxoKC6w7q7Ljq9YykTpQfN2jcsNTLUaxjF1vs+i3+ZACg==";
    }
    else {
      name = "cli-linux-x64";
      hash = "sha512-4pfpm0qmYurFPWJe30ev/hw6BTub0mgdLkBgqukTsQxwOh/DIF0erJsB0mSbT6VSMJS8i/ZyHlMOQVAvSfbvRA==";
    };
in
stdenv.mkDerivation (finalAttrs: {
  pname = "opencode-official";
  version = "2.6.7";

  src = fetchurl {
    url = "https://registry.npmjs.org/@opencode/${package.name}/-/${package.name}-${finalAttrs.version}.tgz";
    inherit (package) hash;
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
    platforms = [
      "x86_64-linux"
      "aarch64-darwin"
      "x86_64-darwin"
    ];
    sourceProvenance = [ lib.sourceTypes.binaryNativeCode ];
  };
})
