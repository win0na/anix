# Prefer the self-updated official binary; fall back to the pinned Nix seed.
# `exec` keeps the launcher out of the process tree, so systemd supervises the
# real server and the official binary can re-exec itself for `serve --service`.
{
  lib,
  writeShellScriptBin,
  opencode-official,
}:

(writeShellScriptBin "opencode" ''
  set -eu

  mutable="$HOME/.opencode/bin/opencode"
  if [ -x "$mutable" ] && [ -s "$mutable" ]; then
    exec "$mutable" "$@"
  fi

  exec ${lib.getExe opencode-official} "$@"
'').overrideAttrs (old: {
  meta = (old.meta or { }) // {
    description = "OpenCode launcher preferring the self-updated binary";
    platforms = [ "x86_64-linux" ];
  };
})
