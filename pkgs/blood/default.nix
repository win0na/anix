# Blood is a self-hosted compiler with a prebuilt standard library. Upstream
# publishes Linux and Apple Silicon archives; there is no x86_64-darwin build.
# Linux archives need a patched ELF interpreter, which changes the compiler
# binary and invalidates the bundled std-store seal. Rebuild std from the
# matching source tag with the patched compiler so the store loads again.
{
  lib,
  stdenv,
  fetchurl,
  fetchFromGitHub,
  autoPatchelfHook,
  runtimeShell,
  llvmPackages,
  gitMinimal,
  apple-sdk_15 ? null,
}:

let
  version = "0.0.25";

  archives = {
    x86_64-linux = {
      asset = "blood-${version}-linux-x86_64.tar.gz";
      hash = "sha256-DF6Qh37aKhdFANvgLzezWwxedxp+YJGbPrQstRf9foQ=";
    };
    aarch64-linux = {
      asset = "blood-${version}-linux-arm64.tar.gz";
      hash = "sha256-aKDdCfQ4buijnEEghX4BX8lK+hgwypg0G7eg+ylLIkk=";
    };
    aarch64-darwin = {
      asset = "blood-${version}-macos-arm64.tar.gz";
      hash = "sha256-1IDxPIBaEagpKX/V3MnLDO9x+8u6yuh3Jd0+2qvb5WY=";
    };
  };

  system = stdenv.hostPlatform.system;
  archive = archives.${system} or (throw "blood ${version} has no prebuilt archive for ${system}");

  # Only needed on Linux, where the patched compiler reseals its std-store.
  source = fetchFromGitHub {
    owner = "anomalyco";
    repo = "blood";
    rev = "427981f4d5a53da52eaa1f70b75170bd23c2de46";
    hash = "sha256-2u4qny62ikTgKrgdQzO0ZXVj7nXwHL4GJCtEB6c1bFE=";
  };

  # Blood targets macOS 15 by default; nixpkgs 26.05's clang defaults to 14.4.
  clang =
    if stdenv.hostPlatform.isDarwin && apple-sdk_15 != null then
      llvmPackages.clang.override {
        apple-sdk = apple-sdk_15;
        bintools = llvmPackages.bintools.override { apple-sdk = apple-sdk_15; };
      }
    else
      llvmPackages.clang;

  fallbackPath = lib.makeBinPath [
    clang
    llvmPackages.lld
    llvmPackages.llvm
    gitMinimal
  ];

  llvmLib = lib.getLib llvmPackages.llvm;
  llvmMajor = lib.versions.major llvmPackages.llvm.version;
  libllvm =
    if stdenv.hostPlatform.isDarwin then
      "${llvmLib}/lib/libLLVM.dylib"
    else
      "${llvmLib}/lib/libLLVM-${llvmMajor}.so";

  sdkroot = lib.optionalString stdenv.hostPlatform.isDarwin (
    if apple-sdk_15 != null then apple-sdk_15.sdkroot else (throw "blood on darwin needs apple-sdk_15")
  );
in
stdenv.mkDerivation (finalAttrs: {
  pname = "blood";
  inherit version;

  src = fetchurl {
    url = "https://github.com/anomalyco/blood/releases/download/v${version}/${archive.asset}";
    inherit (archive) hash;
  };

  dontUnpack = true;
  dontConfigure = true;
  dontBuild = true;
  dontStrip = true;
  dontFixup = true;
  dontPatchELF = true;
  dontAutoPatchelf = true;
  darwinDontCodeSign = true;

  nativeBuildInputs = lib.optional stdenv.hostPlatform.isLinux autoPatchelfHook;
  buildInputs = lib.optional stdenv.hostPlatform.isLinux stdenv.cc.cc.lib;

  installPhase = ''
    runHook preInstall
    mkdir -p "$out/bin" "$out/libexec/blood"
  '' + lib.optionalString stdenv.hostPlatform.isDarwin ''
    tar -xzf "$src" -C "$out/libexec/blood" --no-same-owner
  '' + lib.optionalString stdenv.hostPlatform.isLinux ''
    tar -xzf "$src" -C "$out/libexec/blood" --no-same-owner \
      --exclude=./std-store --exclude=std-store
    chmod u+w "$out/libexec/blood/blood" "$out/libexec/blood/blood-dev"
    autoPatchelf "$out/libexec/blood/blood" "$out/libexec/blood/blood-dev"
    chmod 0555 "$out/libexec/blood/blood" "$out/libexec/blood/blood-dev"
    rm -rf "$out/libexec/blood/std-store"

    seal="$TMPDIR/seal"
    mkdir -p "$seal/home" "$seal/tmp" "$seal/cache"
    cp -R --no-preserve=mode ${source} "$seal/source"
    chmod -R u+w "$seal/source"
    (
      cd "$seal/source"
      env -i \
        HOME="$seal/home" \
        TMPDIR="$seal/tmp" \
        PATH=${lib.escapeShellArg fallbackPath} \
        BLOOD_CC=${lib.escapeShellArg "${clang}/bin/clang"} \
        BLOOD_GIT=${lib.escapeShellArg "${gitMinimal}/bin/git"} \
        BLOOD_LIBLLVM=${lib.escapeShellArg libllvm} \
        BLOOD_TOOLCHAIN=local \
        BLOOD_STD_STORE=0 \
        BLOOD_OBJ_CACHE=0 \
        BLOOD_CACHE_DIR="$seal/cache" \
        BLOOD_OFFLINE=1 \
        "$out/libexec/blood/blood" build --std-store "$out/libexec/blood/std-store"
    )
    test -s "$out/libexec/blood/std-store/sysroot.k2"
  '' + ''
    for program in blood blood-dev; do
      if [ -x "$out/libexec/blood/$program" ]; then
        substitute ${./wrapper.sh} "$out/bin/$program" \
          --replace-fail '@shell@' ${lib.escapeShellArg runtimeShell} \
          --replace-fail '@program@' "$program" \
          --replace-fail '@libexec@' "$out/libexec/blood" \
          --replace-fail '@clang@' ${lib.escapeShellArg "${clang}/bin/clang"} \
          --replace-fail '@git@' ${lib.escapeShellArg "${gitMinimal}/bin/git"} \
          --replace-fail '@libllvm@' ${lib.escapeShellArg libllvm} \
          --replace-fail '@fallbackPath@' ${lib.escapeShellArg fallbackPath} \
          --replace-fail '@sdkroot@' ${lib.escapeShellArg sdkroot}
        chmod 0555 "$out/bin/$program"
      fi
    done
    runHook postInstall
  '';

  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    HOME="$TMPDIR" "$out/bin/blood" --version | grep -F "blood ${version}"
    check="$TMPDIR/standalone"
    mkdir -p "$check"
    cd "$check"
    printf 'Package { name: "standalone" }\n' > package.blood
    printf 'namespace standalone\n\npub fn main() -> u8 {\n    0\n}\n' > main.blood
    env -i HOME="$TMPDIR" TMPDIR="$TMPDIR" PATH=/nonexistent "$out/bin/blood" check
    env -i HOME="$TMPDIR" TMPDIR="$TMPDIR" PATH=/nonexistent "$out/bin/blood" build standalone.main -o ./standalone-bin
    ./standalone-bin
    if env -i HOME="$TMPDIR" TMPDIR="$TMPDIR" PATH=/nonexistent "$out/bin/blood" update >/dev/null 2>&1; then
      echo "blood update should be refused" >&2
      exit 1
    fi
    runHook postInstallCheck
  '';

  passthru = {
    inherit clang;
    skill = "${finalAttrs.finalPackage}/libexec/blood/share/skill";
  };

  meta = {
    description = "Compiler, tooling, and standard library for the Blood programming language";
    homepage = "https://blood-lang.org";
    changelog = "https://github.com/anomalyco/blood/releases/tag/v${version}";
    license = lib.licenses.mit;
    mainProgram = "blood";
    platforms = lib.attrNames archives;
    sourceProvenance = [ lib.sourceTypes.binaryNativeCode ];
  };
})
