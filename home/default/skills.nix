{ config, inputs, pkgs, ... }:

# Third-party skills, pinned through flake inputs and refreshed on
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
#   emil-skills     github:emilkowalski/skills, MIT, skills/<name>/ for all 22
#                   skill directories. Each skill links its own directory so
#                   sibling Markdown files resolve relative to it.
#   blood           anomalyco/blood, MIT, share/skill from the pinned toolchain.
#
# If a real directory already exists at an agent skill path, home-manager backs
# it up as <name>.hm-backup inside the scanned directory. Remove that backup:
# OpenCode can register its SKILL.md as a duplicate skill.
#
# A new agent adds another xdg.configFile link to the same neutral store.

let
  emilSkills = [
    "animate"
    "animate-expo"
    "animation-performance"
    "animation-vocabulary"
    "apple-design"
    "ask-emil"
    "ask-sonner"
    "break-ui"
    "choreograph"
    "emil-design-eng"
    "find-animation-opportunities"
    "fix-layout-shift"
    "gestures"
    "improve-animations"
    "interrupt-ui"
    "learn-taste"
    "mobile-native"
    "pick-ui-library"
    "prototype"
    "remove-animations"
    "review-animations"
    "write-swift"
  ];
  bloodSkill = pkgs.lib.optionalAttrs (builtins.hasAttr "blood" pkgs) {
    "anix/skills/blood".source = "${pkgs.blood.skill}";
  };
  bloodLink = pkgs.lib.optionalAttrs (builtins.hasAttr "blood" pkgs) {
    "opencode/skills/blood".source =
      config.lib.file.mkOutOfStoreSymlink
        "${config.xdg.dataHome}/anix/skills/blood";
  };
in
{
  xdg.dataFile =
    {
      "anix/skills/ghostwriter".source =
        "${inputs.agent-skills-src}/skills/ghostwriter";
      "anix/skills/avoid-ai-writing".source =
        "${inputs.avoid-ai-writing-src}/skills/avoid-ai-writing";
    }
    // builtins.listToAttrs (
      map (name: {
        name = "anix/skills/${name}";
        value.source = "${inputs.emil-skills-src}/skills/${name}";
      }) emilSkills
    )
    // bloodSkill;

  # oh-my-opencode-slim owns ~/.config/opencode/skills and syncs its own eight
  # skills there, so only third-party names are added as links. The neutral
  # store lives outside the Nix store, so the link goes through an out-of-store
  # symlink; it is resolved at activation, not at evaluation.
  xdg.configFile =
    {
      "opencode/skills/ghostwriter".source =
        config.lib.file.mkOutOfStoreSymlink
          "${config.xdg.dataHome}/anix/skills/ghostwriter";
      "opencode/skills/avoid-ai-writing".source =
        config.lib.file.mkOutOfStoreSymlink
          "${config.xdg.dataHome}/anix/skills/avoid-ai-writing";
    }
    // builtins.listToAttrs (
      map (name: {
        name = "opencode/skills/${name}";
        value.source = config.lib.file.mkOutOfStoreSymlink
          "${config.xdg.dataHome}/anix/skills/${name}";
      }) emilSkills
    )
    // bloodLink;
}
