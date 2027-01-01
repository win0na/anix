final: prev:

{
  anix-cli = final.callPackage ../../cli/package.nix { };
  anix-headroom = final.callPackage ../anix-headroom { };
  anix-headroom-mcp = final.callPackage ../anix-headroom { mode = "mcp"; };
  fff-mcp = final.callPackage ../fff-mcp { };
  hcli = final.callPackage ../hcli { };
  jadx-headless-mcp = final.callPackage ../jadx-headless-mcp { };
  kuna = final.callPackage ../kuna { };
  rea = final.callPackage ../rea { };
  rex-anix-blocks = final.callPackage ../rex-anix-blocks { };

  # mitmproxy 12.3's TLS tests reject two expired vendor certificates when
  # built after 2026-12; skip the test suite so the package remains usable.
  mitmproxy = prev.mitmproxy.overrideAttrs (_: { doInstallCheck = false; });
  # nixpkgs overrides pname to uefi-firmware-parser while the wheel metadata
  # is uefi_firmware, so the Python metadata check fails after 2026-12.
  uefi-firmware-parser = prev.uefi-firmware-parser.overrideAttrs (_: {
    dontCheckPythonMetadata = true;
  });

  opencode-official = final.callPackage ../opencode-official { };
  opencode-launcher = final.callPackage ../opencode-launcher { };
  ttt = final.callPackage ../ttt { };
  tsshd = final.callPackage ../tsshd { };
}
// prev.lib.optionalAttrs (builtins.elem prev.stdenv.hostPlatform.system [
  "x86_64-linux"
  "aarch64-linux"
]) {
  blood = final.callPackage ../blood { };
}
