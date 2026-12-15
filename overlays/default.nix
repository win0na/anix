final: prev:

{
  anix-cli = final.callPackage ../pkgs/anix-cli { };
  fff-mcp = final.callPackage ../pkgs/fff-mcp { };
  hcli = final.callPackage ../pkgs/hcli { };
  jadx-headless-mcp = final.callPackage ../pkgs/jadx-headless-mcp { };
  kuna = final.callPackage ../pkgs/kuna { };
  rea = final.callPackage ../pkgs/rea { };
  # mitmproxy 12.3's TLS tests reject two expired vendor certificates when
  # built after 2026-12; skip the test suite so the package remains usable.
  mitmproxy = prev.mitmproxy.overrideAttrs (_: { doInstallCheck = false; });
  opencode-official = final.callPackage ../pkgs/opencode-official { };
  opencode-launcher = final.callPackage ../pkgs/opencode-launcher { };
  ttt = final.callPackage ../pkgs/ttt { };
  # The rootshell fork supports both Darwin and Linux; keeping it in the
  # shared set gives amac the same roaming transport as anix.
  tsshd = final.callPackage ../pkgs/tsshd { };
}
// prev.lib.optionalAttrs prev.stdenv.hostPlatform.isDarwin {
  brew-shim = final.callPackage ../pkgs/brew-shim { };
  nuvio = final.callPackage ../pkgs/nuvio { };
  rex-app = final.callPackage ../pkgs/rex-app { };
}
// prev.lib.optionalAttrs prev.stdenv.hostPlatform.isLinux {
  libxml2Compat = final.callPackage ../pkgs/libxml2-compat { };
  python39Lib = final.callPackage ../pkgs/python39-lib { };
  simbox = final.callPackage ../pkgs/simbox {
    poppler = final.poppler-utils;
    inherit (final) libxml2Compat python39Lib;
  };
  vscode-cli = final.callPackage ../pkgs/vscode-cli { };
}
