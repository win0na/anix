{ lib, pkgs, ... }:

{
  xdg.configFile = {
    "herdr/config.toml".source = ./config.toml;
    "herdr/catppuccin-mocha.xresources".source = ./catppuccin-mocha.xresources;
  };

  # Replace the GitHub herdr-sidebar with the single-ttt-pane build.
  home.activation.herdrSidebar = lib.hm.dag.entryAfter [ "writeBoundary" ] ''
    if [ -z "''${DRY_RUN:-}" ]; then
      if ! ${pkgs.herdr}/bin/herdr plugin link ${pkgs.herdr-sidebar}/plugins/herdr-sidebar; then
        echo "anix: herdr sidebar link failed; run: herdr plugin link" >&2
      fi
    fi
  '';

  # Cmd+K bar and ttt editor: the binary ships neither, and config.toml
  # already binds prefix+k / prefix+e to them.
  home.activation.herdrBar = lib.hm.dag.entryAfter [ "writeBoundary" ] ''
    if [ -z "''${DRY_RUN:-}" ]; then
      if ! ${pkgs.herdr}/bin/herdr plugin link ${pkgs.herdr-bar}/plugins/herdr-bar; then
        echo "anix: herdr-bar link failed; run: herdr plugin link" >&2
      fi
    fi
  '';

  home.activation.tttEditor = lib.hm.dag.entryAfter [ "writeBoundary" ] ''
    if [ -z "''${DRY_RUN:-}" ]; then
      if ! ${pkgs.herdr}/bin/herdr plugin link ${pkgs.ttt-editor}/plugins/ttt-editor; then
        echo "anix: ttt editor link failed; run: herdr plugin link" >&2
      fi
    fi
  '';

  # Dock herdr-sidebar on wide tabs and open it as a full-screen overlay on
  # narrow ones. This used to be linked only by `anix herdr plugins`, which a
  # fresh install never ran, so prefix+s was dead and the narrow dock stayed.
  home.activation.responsiveSidebar = lib.hm.dag.entryAfter [ "writeBoundary" ] ''
    if [ -z "''${DRY_RUN:-}" ]; then
      if ! ${pkgs.herdr}/bin/herdr plugin link ${pkgs.responsive-sidebar}/plugins/responsive-sidebar; then
        echo "anix: responsive-sidebar link failed; run: herdr plugin link" >&2
      fi
    fi
  '';

  # The sidebar hooks run on workspace.created before the client reports its
  # size, when Herdr still assumes a 119-column terminal. On a phone that
  # docks a 2-column sidebar beside the shell. Seed auto_open=off once; an
  # explicit prefix+s still toggles it, and later user changes persist because
  # this only writes when the state file is missing.
  home.activation.herdrSidebarState = lib.hm.dag.entryAfter [ "writeBoundary" ] (
    lib.optionalString pkgs.stdenv.hostPlatform.isLinux ''
      state="$HOME/.local/state/herdr/plugins/herdr-sidebar/state.json"
      if [ ! -e "$state" ]; then
        mkdir -p "$(dirname "$state")"
        printf '%s\n' '{"auto_open":false}' > "$state"
      fi
    ''
  );
}
