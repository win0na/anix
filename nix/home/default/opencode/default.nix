{ config, lib, pkgs, inputs, rexEnabled ? false, ... }:

let
  # Rex ships a stub skill that tells an agent to load the guide from the
  # installed CLI. `rex skill setup` writes it under ~/.agents/skills/rex,
  # which OpenCode scans through its compatibility source.
  rexPackage = inputs.rex.packages.${pkgs.stdenv.hostPlatform.system}.rex or null;
  rexBin =
    if rexPackage != null
    then "${rexPackage}/bin/rex"
    else throw "anix: rex is not available for ${pkgs.stdenv.hostPlatform.system}";
  available = name:
    builtins.hasAttr name pkgs
    && lib.meta.availableOn pkgs.stdenv.hostPlatform pkgs.${name}
    && !(pkgs.${name}.meta.broken or false);
  reaEnvironment =
    {
      REA_KUNA_COMMAND = "${pkgs.kuna}/bin/kuna";
      REA_JADX_MCP_JAR =
        "${pkgs.jadx-headless-mcp}/share/jadx-headless-mcp/jadx-headless-mcp-0.8.0-all.jar";
      REA_OBJDUMP_COMMAND = "${pkgs.binutils}/bin/objdump";
      REA_RIZIN_COMMAND = "${pkgs.rizin}/bin/rizin";
      REA_APKTOOL_COMMAND = "${pkgs.apktool}/bin/apktool";
      REA_MITMDUMP_COMMAND = "${pkgs.mitmproxy}/bin/mitmdump";
      REA_TSHARK_COMMAND = "${pkgs.wireshark-cli}/bin/tshark";
      REA_CAPINFOS_COMMAND = "${pkgs.wireshark-cli}/bin/capinfos";
      REA_BINWALK_COMMAND = "${pkgs.binwalk}/bin/binwalk";
      REA_IDA_MCP_CONFIG = "${config.xdg.dataHome}/anix/rea/ida-mcp.json";
    }
    // lib.optionalAttrs (available "ghidra") {
      GHIDRA_INSTALL_DIR = "${pkgs.ghidra}/lib/ghidra";
    }
    // lib.optionalAttrs (available "jdk25") {
      JAVA_HOME = pkgs.jdk25.home;
    }
    // lib.optionalAttrs (pkgs.stdenv.hostPlatform.isLinux && available "gdb") {
      REA_GDB_COMMAND = "${pkgs.gdb}/bin/gdb";
    };
  opencodeBase = builtins.fromJSON (builtins.readFile ./opencode.json);
  opencodeConfig = pkgs.writeText "opencode.json" (
    builtins.toJSON (
      opencodeBase
      // {
        mcp = (opencodeBase.mcp or { }) // {
          servers = (opencodeBase.mcp.servers or { }) // {
            headroom = {
              type = "local";
              command = [ "${pkgs.anix-headroom-mcp}/bin/anix-headroom-mcp" ];
            };
            rea = {
              type = "local";
              command = [
                "${pkgs.nodejs}/bin/node"
                "${pkgs.rea}/lib/node_modules/rea-agents/scripts/rea.mjs"
                "mcp"
              ];
              environment = reaEnvironment;
            };
          };
        };
      }
    )
    + "\n"
  );
in
{
  imports = [
    ./service.nix
    ./shell-guard.nix
  ];

  xdg.enable = true;

  xdg.configFile = {
    "opencode/AGENTS.md".source = ./AGENTS.md;
    "opencode/dcp.jsonc".source = ./dcp.jsonc;
    "opencode/commands/impeccable.md".source = ./commands/impeccable.md;
    "opencode/themes/catppuccin-mocha.json".source = ./themes/catppuccin-mocha.json;
    "opencode/tui.jsonc".source = ./tui.jsonc;
    "opencode/plugins/rootshell-push.ts".source = ./plugins/rootshell-push.ts;
    "opencode/plugins/rtk.ts".source = ./plugins/rtk.ts;
    "opencode/dcp-fix".source = ../../../../pkgs/opencode-dcp-fix;
    "opencode/long-command".source = ./long-command;
    "opencode/oc-title-strip/tui.js".source = ./oc-title-strip/tui.js;
    # Rex resume/status files are installed as real files by the activation
    # below; per-file store symlinks break their ./ imports.
    "opencode/dcp-prompts".source = ./dcp-prompts;
    "opencode/oh-my-opencode-slim".source = ./oh-my-opencode-slim;
  };

  # OpenCode and its plugins rewrite these files, so keep writable copies. A
  # changed destination is backed up before the switch installs the new one.
  home.activation.opencodeConfig = lib.hm.dag.entryAfter [ "writeBoundary" ] ''
    if [ -z "''${DRY_RUN:-}" ]; then
      install_config() {
        local src=$1 dst=$2 backup_dir backup
        # A store symlink is read-only; install would follow it and fail.
        # A symlink into a dotfiles repo is writable but owned by that repo:
        # replacing it would silently detach the dotfile, so leave it alone.
        # Check the link before cmp: OpenCode resolves a plugin entrypoint to
        # its real path, so a per-file symlink breaks relative imports such as
        # ./core.js.
        if [ -L "$dst" ]; then
          case "$(readlink "$dst")" in
            /nix/store/*) rm -f "$dst" ;;
            *)
              echo "anix: $dst is a symlink outside /nix/store; leaving it unchanged" >&2
              return 0
              ;;
          esac
        fi
        # Unchanged files must not touch the destination: opencode-restart.path
        # watches opencode.json, and an unconditional install would restart the
        # shared server on every switch.
        if [ -e "$dst" ] && cmp -s "$src" "$dst"; then
          # Keep the managed mode without rewriting the file: the path unit
          # watches opencode.json and a content-preserving chmod is quiet.
          chmod 644 "$dst" 2>/dev/null || true
          return 0
        fi
        if [ -e "$dst" ]; then
          backup_dir="$HOME/.local/state/anix/opencode-backups"
          mkdir -p "$backup_dir"
          backup="$backup_dir/$(basename "$dst").$(date +%Y%m%d%H%M%S).$$"
          cp -p "$dst" "$backup"
          echo "anix: backed up $dst to $backup"
        fi
        install -m 644 "$src" "$dst"
      }
      # REA checks the installed workflow as real files, not symlinks, so copy
      # the bundled skill from the pinned package instead of linking it.
      install_rea_skill() {
        src=${pkgs.rea}/share/rea/skills/reverse-engineer-anything
        dst="$HOME/.config/opencode/skills/reverse-engineer-anything"
        [ -d "$src" ] || return 0
        changed=0
        if [ -L "$dst" ] || [ ! -d "$dst" ]; then
          changed=1
        else
          for rel in \
            SKILL.md \
            references/connection-and-recovery.md \
            references/native-and-artifacts.md \
            references/javascript-applications.md \
            references/android-applications.md \
            references/runtime-observation.md \
            references/evidence-workflows.md \
            references/environments.md \
            references/desktop-build.md; do
            if ! cmp -s "$src/$rel" "$dst/$rel" 2>/dev/null; then
              changed=1
              break
            fi
          done
        fi
        if [ "$changed" -eq 0 ]; then return 0; fi
        if [ -e "$dst" ] && [ ! -L "$dst" ]; then
          backup_dir="$HOME/.local/state/anix/opencode-backups"
          mkdir -p "$backup_dir"
          backup="$backup_dir/reverse-engineer-anything.$(date +%Y%m%d%H%M%S).$$"
          cp -a "$dst" "$backup"
          echo "anix: backed up $dst to $backup"
        fi
        rm -rf "$dst"
        mkdir -p "$(dirname "$dst")"
        cp -r "$src" "$dst"
        chmod -R u+w,go-w "$dst"
      }
      # `session.scrollbar` is a persisted toggle, not a managed default.
      # Keep the live value when installing cli.json so a switch does not
      # turn the scrollbar back on in a running TUI.
      install_cli_config() {
        local src=$1 dst=$2 scrollbar current
        if [ -e "$dst" ] && [ ! -L "$dst" ]; then
          scrollbar=$(${pkgs.jq}/bin/jq -r 'if .session.scrollbar == null then empty else .session.scrollbar end' "$dst" 2>/dev/null || true)
        fi
        install_config "$src" "$dst"
        if [ -n "$scrollbar" ] && [ "$scrollbar" != "null" ]; then
          current=$(${pkgs.jq}/bin/jq -r 'if .session.scrollbar == null then empty else .session.scrollbar end' "$dst" 2>/dev/null || true)
          if [ "$current" != "$scrollbar" ]; then
            ${pkgs.jq}/bin/jq --argjson scrollbar "$scrollbar" \
              '.session.scrollbar = $scrollbar' "$dst" >"$dst.tmp.$$"
            mv "$dst.tmp.$$" "$dst"
            chmod 644 "$dst"
          fi
        fi
      }
      mkdir -p "$HOME/.config/opencode/opencode-quota"
      # OpenCode Go routes through Headroom over HTTP: Headroom 0.46.0's
      # Responses WebSocket path still dials OpenAI and 401s for an OpenCode
      # token, so the provider sets settings.transport = http.
      install_config ${opencodeConfig} "$HOME/.config/opencode/opencode.json"
      install_rea_skill
      install_cli_config ${./cli.json} "$HOME/.config/opencode/cli.json"
      install_config ${./oh-my-opencode-slim.json} "$HOME/.config/opencode/oh-my-opencode-slim.json"
      install_config ${./opencode-quota/settings.jsonc} "$HOME/.config/opencode/opencode-quota/settings.jsonc"
      # Multi-file plugins must be real files in their final directory. A
      # per-file store symlink is resolved to /nix/store/hm_*.js, where a
      # relative import no longer points at the sibling file.
      mkdir -p "$HOME/.config/opencode/rex-status" \
        "$HOME/.config/opencode/rex-resume" \
        "$HOME/.config/opencode/rex-session-env" \
        "$HOME/.config/opencode/scrollbar-orientation" \
        "$HOME/.config/opencode/compaction-auto-hide"
      install_config ${./rex-status/core.js} "$HOME/.config/opencode/rex-status/core.js"
      install_config ${./rex-status/tui.js} "$HOME/.config/opencode/rex-status/tui.js"
      install_config ${./rex-resume/index.js} "$HOME/.config/opencode/rex-resume/index.js"
      install_config ${./rex-resume/osc.js} "$HOME/.config/opencode/rex-resume/osc.js"
      install_config ${./rex-resume/tui.js} "$HOME/.config/opencode/rex-resume/tui.js"
      install_config ${./rex-session-env/core.js} "$HOME/.config/opencode/rex-session-env/core.js"
      install_config ${./rex-session-env/index.js} "$HOME/.config/opencode/rex-session-env/index.js"
      install_config ${./scrollbar-orientation/core.js} "$HOME/.config/opencode/scrollbar-orientation/core.js"
      install_config ${./scrollbar-orientation/tui.js} "$HOME/.config/opencode/scrollbar-orientation/tui.js"
      install_config ${./compaction-auto-hide/core.js} "$HOME/.config/opencode/compaction-auto-hide/core.js"
      install_config ${./compaction-auto-hide/tui.js} "$HOME/.config/opencode/compaction-auto-hide/tui.js"
      find "$HOME/.config/opencode/logs/dcp" -type f -mtime +7 -delete 2>/dev/null || true
      find "$HOME/.config/opencode/logs/dcp" -type d -empty -delete 2>/dev/null || true
    fi
  '';

  # Rex's skill is a stub that follows the installed CLI, so rerun setup on
  # every switch to keep it current. A foreign skill is left alone and
  # reported as a warning instead of failing the switch.
  home.activation.rexSkill = lib.mkIf rexEnabled (lib.hm.dag.entryAfter [ "writeBoundary" ] ''
    if [ -z "''${DRY_RUN:-}" ]; then
      rex=${lib.escapeShellArg rexBin}
      if [ -x "$rex" ]; then
        if ! output=$("$rex" skill setup --agent opencode 2>&1); then
          echo "anix: rex skill setup failed: $output" >&2
        fi
      fi
    fi
  '');

  # The official binary self-updates in place; activation supplies the pinned
  # seed only when that copy is missing, so upgrades survive a rebuild.
  home.activation.opencodeSeed = lib.hm.dag.entryAfter [ "writeBoundary" ] ''
    if [ -z "''${DRY_RUN:-}" ]; then
      seed=${pkgs.opencode-official}/bin/opencode
      target="$HOME/.opencode/bin/opencode"
      if [ ! -e "$target" ]; then
        mkdir -p "$(dirname "$target")"
        install -m 755 "$seed" "$target"
        echo "anix: seeded $target from OpenCode ${pkgs.opencode-official.version}"
      fi
    fi
  '';

  home.sessionVariables = {
    OPENCODE_EXPERIMENTAL_BACKGROUND_SUBAGENTS = "true";
    OPENCODE_ENABLE_EXA = "1";
  };

  # uvx supplies serena and headroom; fff-mcp comes from the host overlay.
  home.packages = [
    pkgs.uv
    pkgs.opencode-launcher
  ];
}
