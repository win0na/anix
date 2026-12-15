# Strict top-level key check for an encrypted sops YAML file. Mirrors
# has_top_level_key_line in pkgs/anix-cli/src/secrets.rs: only a column-0 line
# with a plain, double-quoted, or single-quoted key counts. A missing file is
# false so older secrets files keep evaluating.
{ lib, file, key }:
let
  lines =
    if builtins.pathExists file then
      lib.splitString "\n" (builtins.readFile file)
    else
      [ ];
in
builtins.any (
  line:
  lib.hasPrefix "${key}:" line
  || lib.hasPrefix "\"${key}\":" line
  || lib.hasPrefix "'${key}':" line
) lines
