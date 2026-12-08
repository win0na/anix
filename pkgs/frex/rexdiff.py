"""Hand a frex diff to ttt's native diff tab through its Rex plugin.

The tree runs this command itself instead of the viewer, writes the patch
beside the window's sockets, and the rex-diff plugin in the ttt pane picks it
up and calls ttt.open_diff with the two buffers the hunks describe.
"""

import glob
import json
import os
import socket
import subprocess
import time

MAX_PATCH = 2 * 1024 * 1024


def _socket_live():
    """True when a ttt window in this TMPDIR accepts a forward connection.

    Without a live socket the request would be overwritten unseen, so the
    tree falls back to its own viewer instead.
    """
    directory = os.environ.get("TMPDIR") or ""
    if not directory:
        return False
    if not _in_cache(directory):
        return False
    pattern = os.path.join(directory, "ttt-%d" % os.getuid(), "*.sock")
    for path in glob.glob(pattern):
        try:
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as probe:
                probe.settimeout(0.25)
                probe.connect(path)
        except OSError:
            continue
        return True
    return False


def _hardened(argv):
    """The diff argv with the settings that change its output turned off.

    A configured diff.external or GIT_EXTERNAL_DIFF replaces git's own diff
    with another program's output, and color.ui=always adds escapes; either
    breaks the hunk parse downstream. Both flags go before the `--` that
    starts the paths, or at the end when the argv has no separator.
    """
    args = list(argv)
    extra = ["--no-color", "--no-ext-diff"]
    try:
        separator = args.index("--")
    except ValueError:
        return args + extra
    return args[:separator] + extra + args[separator:]


def send(path, argv, cwd=None, timeout=10):
    """Write the diff to the window request file. True when it was sent."""
    directory = os.environ.get("TMPDIR") or ""
    if not directory:
        return False
    if not _in_cache(directory):
        return False
    try:
        # frex's diff arguments are relative to the repository root, which is
        # not necessarily the tree process's working directory.
        patch = subprocess.run(
            _hardened(argv),
            capture_output=True,
            encoding="utf-8",
            errors="replace",
            timeout=timeout,
            cwd=cwd or None,
        ).stdout
    except (OSError, ValueError, subprocess.SubprocessError):
        return False
    # Binary files, a mode-only change, and a new empty file all diff to
    # metadata with no hunk at all. ttt would open an empty tab for one, so
    # those stay with the viewer. The leading newline lets a patch whose very
    # first line is the hunk header match too.
    if not patch.strip() or "\n@@" not in "\n" + patch:
        return False
    # ttt reads bytes; a patch of multi-byte text can be over the cap while
    # its character count is under it.
    if len(patch.encode("utf-8")) > MAX_PATCH:
        return False
    if not _socket_live():
        return False
    request = {
        "id": time.time_ns(),
        "title": os.path.basename(path) + " (diff)",
        "path": path,
        "patch": patch,
    }
    try:
        with open(os.path.join(directory, "ttt-diff-request.json"), "w") as handle:
            json.dump(request, handle)
    except OSError:
        return False
    return True
