# Herdr plugins the binary does not ship. herdr-bar and ttt-editor are pinned
# as flake inputs; responsive-sidebar is a local plugin.
{ herdr-bar-src, ttt-editor-src }:

final: prev: {
  herdr-bar = final.callPackage ../pkgs/herdr-bar { src = herdr-bar-src; };
  responsive-sidebar = final.callPackage ../pkgs/responsive-sidebar { };
  ttt-editor = final.callPackage ../pkgs/ttt-editor { src = ttt-editor-src; };
}
