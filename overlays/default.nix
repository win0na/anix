final: prev:

{
  anix-cli = final.callPackage ../pkgs/anix-cli { };
  anix-headroom = final.callPackage ../pkgs/anix-headroom { };
  anix-headroom-mcp = final.callPackage ../pkgs/anix-headroom { mode = "mcp"; };
  fff-mcp = final.callPackage ../pkgs/fff-mcp { };
  hcli = final.callPackage ../pkgs/hcli { };
  jadx-headless-mcp = final.callPackage ../pkgs/jadx-headless-mcp { };
  kuna = final.callPackage ../pkgs/kuna { };
  rea = final.callPackage ../pkgs/rea { };
  rex-anix-blocks = final.callPackage ../pkgs/rex-anix-blocks { };
  # mitmproxy 12.3's TLS tests reject two expired vendor certificates when
  # built after 2026-12; skip the test suite so the package remains usable.
  mitmproxy = prev.mitmproxy.overrideAttrs (_: { doInstallCheck = false; });
  # nixpkgs overrides pname to uefi-firmware-parser while the wheel metadata
  # is uefi_firmware, so the Python metadata check fails after 2026-12.
  uefi-firmware-parser = prev.uefi-firmware-parser.overrideAttrs (_: {
    dontCheckPythonMetadata = true;
  });
  opencode-official = final.callPackage ../pkgs/opencode-official { };
  opencode-launcher = final.callPackage ../pkgs/opencode-launcher { };
  ttt = final.callPackage ../pkgs/ttt { };
  # The rootshell fork supports both Darwin and Linux; keeping it in the
  # shared set gives amac the same roaming transport as anix.
  tsshd = final.callPackage ../pkgs/tsshd { };
}
// prev.lib.optionalAttrs (builtins.elem prev.stdenv.hostPlatform.system [
  "x86_64-linux"
  "aarch64-linux"
  "aarch64-darwin"
]) {
  blood = final.callPackage ../pkgs/blood { };
}
// prev.lib.optionalAttrs prev.stdenv.hostPlatform.isDarwin {
  brew-shim = final.callPackage ../pkgs/brew-shim { };
  nuvio = final.callPackage ../pkgs/nuvio { };
  rex-app = final.callPackage ../pkgs/rex-app { };
}
// prev.lib.optionalAttrs (prev.stdenv.hostPlatform.isDarwin && prev.stdenv.hostPlatform.isx86_64) {
  # unblob 26.3.30's GNU tar timestamp test fails on Intel macOS, and the
  # failing test keeps the upstream binary out of the cache. Skip install
  # checks on this host so the first switch can build the REA dependency.
  unblob = prev.unblob.overrideAttrs (_: {
    doInstallCheck = false;
  });
}
// prev.lib.optionalAttrs prev.stdenv.hostPlatform.isLinux {
  vscode-cli = final.callPackage ../pkgs/vscode-cli { };
}
