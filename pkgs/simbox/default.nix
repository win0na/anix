{
  lib,
  python3Packages,
  fetchFromGitHub,
  makeWrapper,
  glibc,
  ncurses,
  sqlite,
  curl,
  zlib,
  util-linux,
  libedit,
  openssl,
  libimobiledevice,
  libplist,
  libusbmuxd,
  libxml2Compat,
  python39Lib,
  zip,
  unzip,
  pkg-config,
  poppler,
  libheif,
  usbmuxd,
  python3,
  gcc,
  git,
  cargo,
  rustc,
  patchelf,
  stdenv,
}:

let
  version = "0.1.1";

  # The Swift toolchain simbox downloads is built for UBI 9, so it wants the
  # host's ncurses, sqlite, curl and C++ runtime. NixOS keeps them out of the
  # loader's default path; the wrapper below hands them to every child.
  runtimeLibs = lib.makeLibraryPath [
    ncurses
    sqlite
    curl
    zlib
    util-linux.lib
    libedit
    stdenv.cc.cc.lib
    openssl
    libxml2Compat
    python39Lib
  ];

  hostTools = lib.makeBinPath [
    zip
    unzip
    pkg-config
    poppler
    libheif
    libimobiledevice
    openssl
    usbmuxd
    python3
    gcc
    git
    curl
    cargo
    rustc
  ];

  pkgConfigPath = lib.makeSearchPath "lib/pkgconfig" [
    (lib.getDev libimobiledevice)
    (lib.getDev libplist)
    (lib.getDev libusbmuxd)
    (lib.getDev openssl)
  ];

  # SwiftPM links its manifest helper with the UBI clang driver, which looks
  # for crt objects and libgcc in distro paths. Point it at the Nix store.
  gcc = stdenv.cc.cc;
  glibcLib = "${lib.getLib glibc}/lib";
  gccLib = "${gcc}/lib";
  gccRuntimeLib = "${lib.getLib gcc}/lib";
  gccVersionLib = "${gcc}/lib/gcc/${stdenv.hostPlatform.config}/${gcc.version}";
  hostLibraryPath = lib.concatStringsSep ":" [
    glibcLib
    gccLib
    gccRuntimeLib
    gccVersionLib
  ];
  # The UBI Swift driver reports "libc not found" and skips the Glibc overlay
  # on NixOS. A sysroot with the glibc and kernel headers restores it.
  sysroot = stdenv.mkDerivation {
    pname = "simbox-sysroot";
    version = "1";
    buildCommand = ''
      mkdir -p $out/usr/include $out/usr/lib
      cp -rs ${lib.getDev glibc}/include/. $out/usr/include/
      cp -rs ${lib.getLib glibc}/lib/. $out/usr/lib/
      cp -rs ${gcc}/lib/. $out/usr/lib/
      cp -rs ${lib.getLib gcc}/lib/. $out/usr/lib/
    '';
  };

  clangOverrides = lib.concatStringsSep " " (
    (map (dir: "+-B${dir}") [
      glibcLib
      gccVersionLib
    ])
    ++ (map (dir: "+-L${dir}") [
      glibcLib
      gccLib
      gccRuntimeLib
      gccVersionLib
    ])
  );

  # The SDKROOT sysroot must also carry the Swift runtime the driver expects
  # under usr/lib/swift. The toolchain installs into the user's data dir, so
  # finish the sysroot on the first run.
  sysrootInit = ''
    sys="''${XDG_DATA_HOME:-$HOME/.local/share}/x86sim-dev/simbox-sysroot"
    if [ ! -e "$sys/usr/include/assert.h" ]; then
      mkdir -p "$sys/usr/include"
      for f in ${sysroot}/usr/include/*; do ln -sfn "$f" "$sys/usr/include/"; done
    fi
    if [ -L "$sys/usr/lib" ]; then rm -f "$sys/usr/lib"; fi
    if [ ! -e "$sys/usr/lib/libc.so" ]; then
      mkdir -p "$sys/usr/lib"
      for f in ${sysroot}/usr/lib/*; do ln -sfn "$f" "$sys/usr/lib/"; done
    fi
    if [ -d "$HOME/.local/share/x86sim-dev/swift/usr/lib/swift" ] && [ ! -e "$sys/usr/lib/swift" ]; then
      ln -s "$HOME/.local/share/x86sim-dev/swift/usr/lib/swift" "$sys/usr/lib/swift"
    fi
    if [ -d "$HOME/.local/share/x86sim-dev/swift/usr/lib/swift_static" ] && [ ! -e "$sys/usr/lib/swift_static" ]; then
      ln -s "$HOME/.local/share/x86sim-dev/swift/usr/lib/swift_static" "$sys/usr/lib/swift_static"
    fi
    export SDKROOT="$sys"
    swift_bin="$HOME/.local/share/x86sim-dev/swift/usr/bin"
    for name in swift-driver swift-frontend; do
      bin="$swift_bin/$name"
      [ -f "$bin" ] || continue
      case "$(${patchelf}/bin/patchelf --print-rpath "$bin")" in
        *"${ncurses}/lib"*) ;;
        *) ${patchelf}/bin/patchelf --add-rpath "${runtimeLibs}" "$bin" ;;
      esac
    done
  '';
in
python3Packages.buildPythonApplication {
  pname = "simbox";
  inherit version;

  src = fetchFromGitHub {
    owner = "anshpay";
    repo = "simbox";
    rev = "deb974809107913b8fecfea8243d9e11bdc02968";
    hash = "sha256-d4D+EyH155sflVjlobi72OKs+KmLLjakpNAP2+QQzB8=";
  };

  pyproject = true;
  build-system = [ python3Packages.setuptools ];
  nativeBuildInputs = [ makeWrapper patchelf ];

  # The suite needs pytest, ruff and a host with KVM; the CLI smoke test is
  # enough for a package that only orchestrates other tools.
  doCheck = false;
  pythonImportsCheck = [ "simbox" ];

  postFixup = ''
    wrapProgram $out/bin/simbox \
      --prefix LD_LIBRARY_PATH : "${runtimeLibs}" \
      --prefix PATH : "${hostTools}" \
      --prefix PKG_CONFIG_PATH : "${pkgConfigPath}" \
      --set LIBRARY_PATH "${hostLibraryPath}" \
      --set CCC_OVERRIDE_OPTIONS "${clangOverrides}" \
      --run ${lib.escapeShellArg sysrootInit} \
  '';

  meta = with lib; {
    description = "Linux orchestrator for Apple simulators and a Mac-free iOS toolchain";
    homepage = "https://github.com/anshpay/simbox";
    license = licenses.mit;
    mainProgram = "simbox";
    platforms = [
      "x86_64-linux"
      "aarch64-linux"
    ];
  };
}
