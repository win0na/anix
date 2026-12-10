{ lib, stdenv, python3, src }:

# frex is a Rex plugin: a Lua module plus Python programs that run in panes.
# install.sh is deliberately not run here: it clones into the home directory
# and edits ~/.config/rex/init.lua. The Rex config loads this store path.
let
  python = python3.withPackages (ps: [ ps.pygments ]);
in
stdenv.mkDerivation {
  pname = "frex";
  version = "unstable-2026-12-07";

  inherit src;

  dontConfigure = true;
  dontBuild = true;

  postPatch = ''
    # ttt opens "path:line" itself, but frex only knows the editors whose
    # argument syntax it lists. Without ttt there it passes path and line as
    # two arguments, which ttt treats as two files. The replacement fails the
    # build if the pinned source no longer contains the pattern.
    substituteInPlace frex/viewer.py \
      --replace-fail \
        'COLON_LINE = {"hx", "helix", "subl", "zed", "mate"}' \
        'COLON_LINE = {"hx", "helix", "subl", "zed", "mate", "ttt"}'
    grep -q 'COLON_LINE = {.*"ttt"' frex/viewer.py

    # rex run starts the viewer with the server environment, and Rex also
    # overwrites EDITOR with its own, so the tree's socket directory and its
    # editor choice travel under names Rex leaves alone.
    substituteInPlace frex/tree.py \
      --replace-fail \
        '                env += ["--env", "FREX_EXTERNAL_EDITOR=1"]' \
        '                env += ["--env", "FREX_EXTERNAL_EDITOR=1"] + [f"--env={n}={os.environ[n]}" for n in ("TMPDIR", "FREX_EDITOR") if os.environ.get(n)]'
    grep -q 'for n in ("TMPDIR", "FREX_EDITOR")' frex/tree.py

    # The viewer reads its editor from VISUAL then EDITOR; FREX_EDITOR comes
    # first so the tree's choice wins over the server's EDITOR.
    substituteInPlace frex/viewer.py \
      --replace-fail \
        '    return (os.environ.get("VISUAL") or os.environ.get("EDITOR") or "").strip()' \
        '    return (os.environ.get("FREX_EDITOR") or os.environ.get("VISUAL") or os.environ.get("EDITOR") or "").strip()'
    grep -q 'os.environ.get("FREX_EDITOR")' frex/viewer.py

    # Enter and double-click open the file in the editor too, not only e;
    # a deleted row still opens as a diff. A
    # deleted row still goes to the viewer: it renders the diff for a path that
    # no longer exists, and the editor cannot open it.
    substituteInPlace frex/tree.py \
      --replace-fail '            self.open_file(row)' \
        '            self.edit_file(row) if not row.deleted and os.environ.get("FREX_EXTERNAL_EDITOR") == "1" else self.open_file(row)'
    grep -q 'edit_file(row) if not row.deleted' frex/tree.py

    # The viewer goes below the agent, not above it.
    substituteInPlace frex/tree.py \
      --replace-fail 'pct = round(VIEWER_HEIGHT * 100)' 'pct = round((1 - VIEWER_HEIGHT) * 100)'
    substituteInPlace frex/tree.py \
      --replace-fail '"--split", "above"' '"--split", "below"'
    substituteInPlace frex/tree.py \
      --replace-fail '["--height", str(VIEWER_HEIGHT)]' '["--height", str(1 - VIEWER_HEIGHT)]'
    substituteInPlace frex/tree.py \
      --replace-fail '# editor area above the terminal, like IntelliJ' '# editor area below the agent'
    grep -q '"--split", "below"' frex/tree.py

    # A viewer the tree starts only to host the external editor must close
    # with the editor, or quitting ttt leaves a viewer pane behind. A viewer
    # that was already open keeps its pane and its docs. The height fix also
    # has to know the viewer sits below the agent now: the before part takes
    # the rest of the split, not the viewer's own share.
    ${python}/bin/python3 - <<'PY'
from pathlib import Path

p = Path("frex/viewer.py")
s = p.read_text()

def replace(old, new):
    global s
    if old not in s:
        raise SystemExit(f"viewer.py: pattern not found: {old.splitlines()[0]}")
    s = s.replace(old, new, 1)

replace(
    "        self.revealed = None    # the path the tree was last told about\n",
    "        self.revealed = None    # the path the tree was last told about\n"
    "        self.edit_host = False  # started only to host the external editor\n",
)

replace(
    "            else:\n"
    "                self.docs.append(Doc(msg))\n"
    "                self.cur = len(self.docs) - 1\n",
    "            else:\n"
    "                self.docs.append(Doc(msg))\n"
    "                self.cur = len(self.docs) - 1\n"
    "                # e, Enter, and double click start the viewer for this edit.\n"
    "                self.edit_host = self.edit_host or (len(self.docs) == 1 and msg.get(\"op\") == \"edit\")\n",
)

replace(
    "        try:\n"
    "            subprocess.run([\"sh\", \"-c\", editor + ' \"$@\"', \"sh\", *editor_args(editor, d.path, line)],\n"
    "                           cwd=d.cwd)\n"
    "        finally:\n"
    "            self.term_on()\n"
    "        d.reload()\n",
    "        if self.edit_host:\n"
    "            # This pane exists only to run the editor for the tree. Replace the\n"
    "            # viewer with the editor: quitting ttt closes the pane like the ttt\n"
    "            # pane in the IDE layout, and Rex reports ttt as the pane's program,\n"
    "            # so the daemon keeps the 35% split. The viewer has nothing to\n"
    "            # come back to, and the tree starts a new one for the next edit.\n"
    "            self.edit_host = False\n"
    "            try:\n"
    "                os.unlink(self.sock)\n"
    "            except OSError:\n"
    "                pass\n"
    "            if d.cwd:\n"
    "                os.chdir(d.cwd)\n"
    "            os.execvp(\"sh\", [\"sh\", \"-c\", \"exec \" + editor + ' \"$@\"', \"sh\",\n"
    "                             *editor_args(editor, d.path, line)])\n"
    "        try:\n"
    "            subprocess.run([\"sh\", \"-c\", editor + ' \"$@\"', \"sh\", *editor_args(editor, d.path, line)],\n"
    "                           cwd=d.cwd)\n"
    "        finally:\n"
    "            self.term_on()\n"
    "        d.reload()\n",
)

replace(
    "local me, want = rex.args.b, rex.args.r\n",
    "local me, share = rex.args.b, rex.args.r\n",
)
replace(
    "  if s.direction == \"vertical\" and s.before.block_id == me then return s end\n",
    "  if s.direction == \"vertical\" then\n"
    "    if s.before.block_id == me then return s, share end\n"
    "    if s.after.block_id == me then return s, 1 - share end\n"
    "  end\n",
)
replace(
    "  return find(s.before) or find(s.after)\n",
    "  local found, ratio = find(s.before)\n"
    "  if found then return found, ratio end\n"
    "  return find(s.after)\n",
)
replace(
    "    local s = find(l.layout)\n",
    "    local s, want = find(l.layout)\n",
)
replace(
    "      rex.session.resize_pane{ direction = \"vertical\", before_block_id = me,\n"
    "                               after_block_id = first(s.after), ratio = want }\n",
    "      rex.session.resize_pane{ direction = \"vertical\", before_block_id = first(s.before),\n"
    "                               after_block_id = first(s.after), ratio = want }\n",
)

p.write_text(s)
PY
    grep -q 'self.edit_host = False' frex/viewer.py
    grep -q 'os.execvp("sh"' frex/viewer.py
    grep -q 'if s.after.block_id == me then return s, 1 - share end' frex/viewer.py
    grep -q 'local found, ratio = find(s.before)' frex/viewer.py

    # d hands the computed patch to ttt's native diff tab: rexdiff.py writes
    # the request beside the window sockets and the rex-diff plugin renders it.
    ${python}/bin/python3 - <<'PY'
from pathlib import Path
p = Path("frex/tree.py")
s = p.read_text()
old = '        diff = [a for a in diff_argv(self.tree, row) if a != "--color=always"] if changed else None'
add = '\n        if mode == "diff" and diff and __import__("rexdiff").send(row.path, diff, self.tree.root):\n            return'
if old not in s:
    raise SystemExit("tree.py: diff line not found")
p.write_text(s.replace(old, old + add, 1))
PY
    grep -q 'rexdiff' frex/tree.py
  '';

  installPhase = ''
    runHook preInstall
    mkdir -p $out/bin $out/share/frex
    cp -r frex lua $out/share/frex/
    cp ${./rexdiff.py} $out/share/frex/frex/rexdiff.py
    cat > $out/bin/frex-python <<EOF
    #!${stdenv.shell}
    exec ${python}/bin/python3 "\$@"
    EOF
    chmod 755 $out/bin/frex-python
    runHook postInstall
  '';

  meta = {
    description = "IntelliJ-style project tree, viewer and editor for the Rex terminal";
    homepage = "https://github.com/antonarhipov/frex";
    license = lib.licenses.mit;
    platforms = lib.platforms.unix;
  };
}
