{
  lib,
  stdenv,
  uv,
  writeShellScriptBin,
  writeText,
  mode ? "proxy",
}:

let
  # macOS keeps Python 3.13 because Headroom's ONNX backends drop support for
  # 3.14 there.
  python = if stdenv.hostPlatform.isDarwin then "3.13" else "3.14";
  # sentencepiece 0.2.3 and cryptography 46+ publish no x86_64 macOS wheels, so
  # uv falls back to source builds that need cmake and OpenSSL headers a
  # launchd job does not have. Pin the newest releases that still ship Intel
  # wheels.
  intelMac = stdenv.hostPlatform.isDarwin && stdenv.hostPlatform.isx86_64;
  constraints = lib.optionals intelMac [
    "--constraints"
    "${writeText "headroom-constraints.txt" ''
      sentencepiece==0.2.2
      cryptography==45.0.7
    ''}"
  ];
  name = if mode == "mcp" then "anix-headroom-mcp" else "anix-headroom";
  argv =
    if mode == "mcp"
    then [ "mcp" "serve" ]
    else [ "proxy" "--host" "127.0.0.1" "--port" "8787" ];
in
(writeShellScriptBin name ''
  exec ${lib.getExe' uv "uvx"} ${lib.escapeShellArgs (
    [ "--python" python ]
    ++ constraints
    ++ [ "--from" "headroom-ai[all]==0.46.0" "headroom" ]
    ++ argv
  )}
'').overrideAttrs (old: {
  meta = (old.meta or { }) // {
    description =
      if mode == "mcp"
      then "Headroom MCP server launcher"
      else "Headroom context proxy launcher";
    mainProgram = name;
    platforms = [
      "x86_64-linux"
      "aarch64-linux"
      "aarch64-darwin"
      "x86_64-darwin"
    ];
  };
})
