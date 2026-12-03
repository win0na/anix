{ config, inputs, ... }:

# Third-party writing skills, pinned through flake inputs and refreshed on
# demand by `anix rebuild --update` (or `nix flake update`). Each skill lands
# in a neutral store under ~/.local/share/anix/skills; agent directories get a
# per-skill link, so the agents that own other skills keep their own layout.
#
# Sources:
#   ghostwriter     github:mblode/agent-skills, MIT, skills/ghostwriter/
#   avoid-ai-writing github:conorbronsdon/avoid-ai-writing, MIT,
#                   skills/avoid-ai-writing/: SKILL.md, references, scripts,
#                   and detector. Link the nested skill, not the repo root:
#                   the root SKILL.md resolves scripts/ against a directory
#                   that does not carry detect.js.
#
# If a real directory already exists at an agent skill path, home-manager backs
# it up as <name>.hm-backup inside the scanned directory. Remove that backup:
# OpenCode can register its SKILL.md as a duplicate skill.
#
# A new agent adds another xdg.configFile link to the same neutral store.

{
  xdg.dataFile = {
    "anix/skills/ghostwriter".source =
      "${inputs.agent-skills-src}/skills/ghostwriter";
    "anix/skills/avoid-ai-writing".source =
      "${inputs.avoid-ai-writing-src}/skills/avoid-ai-writing";
  };

  # oh-my-opencode-slim owns ~/.config/opencode/skills and syncs its own eight
  # skills there, so only these two names are added as links. The neutral store
  # lives outside the Nix store, so the link goes through an out-of-store
  # symlink; it is resolved at activation, not at evaluation.
  xdg.configFile = {
    "opencode/skills/ghostwriter".source =
      config.lib.file.mkOutOfStoreSymlink
        "${config.xdg.dataHome}/anix/skills/ghostwriter";
    "opencode/skills/avoid-ai-writing".source =
      config.lib.file.mkOutOfStoreSymlink
        "${config.xdg.dataHome}/anix/skills/avoid-ai-writing";
  };
}
