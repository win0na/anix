{ lib, ... }:

{
  xdg.configFile."ttt/plugins".source = ./plugins;

  # ttt rewrites these when settings or plugins change, so keep writable
  # copies. A changed destination is backed up before the switch installs the
  # new one.
  home.activation.tttConfig = lib.hm.dag.entryAfter [ "writeBoundary" ] ''
    if [ -z "''${DRY_RUN:-}" ]; then
      install_config() {
        local src=$1 dst=$2 backup_dir backup
        if [ -e "$dst" ] && ! cmp -s "$src" "$dst"; then
          backup_dir="$HOME/.local/state/anix/ttt-backups"
          mkdir -p "$backup_dir"
          backup="$backup_dir/$(basename "$dst").$(date +%Y%m%d%H%M%S).$$"
          cp -p "$dst" "$backup"
          echo "anix: backed up $dst to $backup"
        fi
        install -m 644 "$src" "$dst"
      }
      mkdir -p "$HOME/.config/ttt"
      install_config ${./settings.json} "$HOME/.config/ttt/settings.json"
      install_config ${./plugins.ttt.json} "$HOME/.config/ttt/plugins.ttt.json"
    fi
  '';
}
