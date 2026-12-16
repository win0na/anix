# Prefer the self-updated official binary; fall back to the pinned Nix seed.
# `exec` keeps the launcher out of the process tree, so systemd supervises the
# real server and the official binary can re-exec itself for `serve --service`.
{
  lib,
  writeShellScriptBin,
  opencode-official,
  coreutils,
}:

(writeShellScriptBin "opencode" ''
  set -eu

  # Rex does not export REX_SESSION, but OMO's Rex multiplexer needs it. Derive
  # it before OpenCode starts so the TUI plugin order cannot race the check.
  if [ -n "''${REX_BLOCK:-}" ] && [ -z "''${REX_SESSION:-}" ]; then
    rex="''${REX_BIN_DIR:-}/rex"
    if [ ! -x "$rex" ]; then
      rex=$(command -v rex || true)
    fi
    if [ -n "$rex" ]; then
      session="$("$rex" whoami --json 2>/dev/null |
        sed -n 's/.*"session_id": *"\([^"]*\)".*/\1/p' | head -n 1)"
      if [ -n "$session" ]; then
        export REX_SESSION="$session"
      fi
    fi
  fi

  # MCP clients such as Apify authenticate from the process environment. Load
  # the sops secret only when the caller left APIFY_TOKEN unset.
  if [ -z "''${APIFY_TOKEN+x}" ] &&
    [ -r /run/secrets/apify-api-key ] &&
    [ -s /run/secrets/apify-api-key ]; then
    apify_token=$(${coreutils}/bin/cat /run/secrets/apify-api-key 2>/dev/null || true)
    if [ -n "$apify_token" ]; then
      APIFY_TOKEN=$apify_token
      export APIFY_TOKEN
    fi
  fi

  mutable="$HOME/.opencode/bin/opencode"
  if [ -x "$mutable" ] && [ -s "$mutable" ]; then
    exec "$mutable" "$@"
  fi

  exec ${lib.getExe opencode-official} "$@"
'').overrideAttrs (old: {
  meta = (old.meta or { }) // {
    description = "OpenCode launcher preferring the self-updated binary";
    platforms = [
      "x86_64-linux"
      "aarch64-darwin"
      "x86_64-darwin"
    ];
  };
})
