final: prev:

{
  anix-cli = final.callPackage ../pkgs/anix-cli { };
  fff-mcp = final.callPackage ../pkgs/fff-mcp { };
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
  vscode-cli = final.callPackage ../pkgs/vscode-cli { };
}
