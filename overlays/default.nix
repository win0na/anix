final: prev:

{
  anix-cli = final.callPackage ../pkgs/anix-cli { };
  fff-mcp = final.callPackage ../pkgs/fff-mcp { };
  ttt = final.callPackage ../pkgs/ttt { };
}
// prev.lib.optionalAttrs prev.stdenv.hostPlatform.isDarwin {
  brew-shim = final.callPackage ../pkgs/brew-shim { };
  nuvio = final.callPackage ../pkgs/nuvio { };
  rex-app = final.callPackage ../pkgs/rex-app { };
}
// prev.lib.optionalAttrs prev.stdenv.hostPlatform.isLinux {
  opencode-official = final.callPackage ../pkgs/opencode-official { };
  opencode-launcher = final.callPackage ../pkgs/opencode-launcher { };
  tsshd = final.callPackage ../pkgs/tsshd { };
  vscode-cli = final.callPackage ../pkgs/vscode-cli { };
}
