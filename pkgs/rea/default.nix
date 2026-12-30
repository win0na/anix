{ lib, stdenv, fetchurl, nodejs, makeWrapper, autoPatchelfHook, kuna, binutils, rizin, jadx, jadx-headless-mcp, apktool, mitmproxy, wireshark-cli, binwalk, unblob, patchelf, frida-tools, pwntools, ghidra, jdk25, gdb }:

let
  version = "7.1.0";
  available = p: lib.meta.availableOn stdenv.hostPlatform p && !(p.meta.broken or false);
  hasGhidra = available ghidra;
  hasJdk25 = available jdk25;
  hasGdb = stdenv.hostPlatform.isLinux && available gdb;
  # jadx's traversal dependency chain is broken on x86_64-darwin in 26.05.
  hasJadx = available jadx
    && !(stdenv.hostPlatform.isDarwin && stdenv.hostPlatform.isx86_64);
  tools = lib.filter (p: p != null) (
    [
      kuna
      binutils
      rizin
      jadx-headless-mcp
      apktool
      mitmproxy
      wireshark-cli
      binwalk
      unblob
      patchelf
      frida-tools
      pwntools
    ]
    ++ lib.optional hasJadx jadx
    ++ lib.optional hasGhidra ghidra
    ++ lib.optional hasJdk25 jdk25
    ++ lib.optional hasGdb gdb
  );
  toolPath = lib.makeBinPath tools;
  jadxJar = "${jadx-headless-mcp}/share/jadx-headless-mcp/jadx-headless-mcp-0.8.0-all.jar";
  ghidraDir = "${ghidra}/lib/ghidra";
  wrapperArgs = lib.concatStringsSep " " (
    [
      "--set-default REA_KUNA_COMMAND ${lib.getExe kuna}"
      "--set-default REA_OBJDUMP_COMMAND ${binutils}/bin/objdump"
      "--set-default REA_RIZIN_COMMAND ${rizin}/bin/rizin"
      "--set-default REA_JADX_MCP_JAR ${jadxJar}"
      "--set-default REA_APKTOOL_COMMAND ${apktool}/bin/apktool"
      "--set-default REA_MITMDUMP_COMMAND ${mitmproxy}/bin/mitmdump"
      "--set-default REA_TSHARK_COMMAND ${wireshark-cli}/bin/tshark"
      "--set-default REA_CAPINFOS_COMMAND ${wireshark-cli}/bin/capinfos"
      "--set-default REA_BINWALK_COMMAND ${binwalk}/bin/binwalk"
    ]
    ++ lib.optional hasGhidra "--set-default GHIDRA_INSTALL_DIR ${ghidraDir}"
    ++ lib.optional hasJdk25 "--set-default JAVA_HOME ${jdk25.home}"
    ++ lib.optional hasGdb "--set-default REA_GDB_COMMAND ${gdb}/bin/gdb"
  );
in
stdenv.mkDerivation (finalAttrs: {
  pname = "rea";
  inherit version;

  src = fetchurl {
    url = "https://registry.npmjs.org/rea-agents/-/rea-agents-${version}.tgz";
    hash = "sha256-pd8XwAf9aoUHKjaMm5RPV2mRhZCc3u5pDQuidMvr9Dk=";
  };

  sourceRoot = "package";

  nativeBuildInputs = [ makeWrapper ] ++ lib.optional stdenv.hostPlatform.isLinux autoPatchelfHook;
  buildInputs = lib.optionals stdenv.hostPlatform.isLinux [ stdenv.cc.cc.lib ];

  dontBuild = true;
  dontStrip = true;

  installPhase = ''
    runHook preInstall

    # REA recognizes a registration launcher only when the script lives under
    # node_modules/rea-agents, so keep the npm layout instead of flattening it.
    mkdir -p $out/lib/node_modules
    cp -a . $out/lib/node_modules/rea-agents
    makeWrapper ${lib.getExe nodejs} $out/bin/rea \
      --add-flags "$out/lib/node_modules/rea-agents/scripts/rea.mjs" \
      --prefix PATH : ${toolPath} \
      ${wrapperArgs} \
      --run 'ida_config="''${XDG_DATA_HOME:-$HOME/.local/share}/anix/rea/ida-mcp.json"; if [ -z "''${REA_IDA_MCP_CONFIG:-}" ] && [ -f "$ida_config" ]; then export REA_IDA_MCP_CONFIG="$ida_config"; fi'
    ln -s rea $out/bin/rea-agents

    mkdir -p $out/share/rea
    cp -a skills $out/share/rea/skills

    runHook postInstall
  '';

  meta = {
    description = "Reverse Engineer Anything: CLI and MCP server for inspecting software targets";
    homepage = "https://github.com/morluto/rea";
    license = lib.licenses.mit;
    mainProgram = "rea";
    platforms = [
      "x86_64-linux"
      "aarch64-darwin"
      "x86_64-darwin"
    ];
    sourceProvenance = [ lib.sourceTypes.binaryNativeCode ];
  };
})
