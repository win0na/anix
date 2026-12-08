# frex is a Rex plugin: a project tree, viewer and editor for the terminal.
# flake.nix pins the source, so the Rex config can run it from the store
# instead of cloning into the home directory at activation time.
{ src }:
final: prev: {
  frex = final.callPackage ../pkgs/frex { inherit src; };
}
