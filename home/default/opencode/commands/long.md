---
description: Apply the long-session policy to this running session
subagent: false
---

This session is already long-running. Do not restart it and do not recap the
history. Apply this policy to the remainder.

Progress file: $ARGUMENTS (if empty, use `PROGRESS.md` at the repository root).

First, establish the remainder:
- Read the progress file. If it is missing or stale, create or update it now
  from git state and the open threads; do not reconstruct the transcript.
- State the one-sentence goal for the work still ahead and the boundary at which
  you will stop.
- Check the context budget:
  `opencode api get /api/experimental/session/$OPENCODE_SESSION_ID/context/usage`
  Report `estimatedTotal`, `compactionCount`, and `window.compactionTrigger`.

Then decide:
- If `compactionCount` is 2 or more, or `estimatedTotal` is near 400k, do not
  start new work. Finish the current atomic step, update the progress file, and
  hand off to a fresh session.
- If most of the context is already compressed summaries, do not compress again.
  Hand off.

Context rules for the remainder:
- DCP is in manual mode. Do not compress autonomously. If `/dcp` shows this
  session still in automatic mode, stop and ask me to toggle it.
- When I send `/dcp-compress`, make exactly one pass over a closed raw span,
  then stop. Never start at a `bN` block or fold an existing summary. Keep the
  active working set. Skip if the widest closed span is under 20 messages or
  20k removed tokens. If the only candidate is a summary block, skip it and say
  the session should be handed off.
- Native compaction at 400k with a 20k retained tail is the backstop. If it
  fires, accept the new baseline and continue from the progress file; do not
  rebuild the old transcript.
- Work from artifacts, not memory. Do not re-read files or logs already
  distilled in the progress file. Delegate new exploration to subagents and
  require 1-2k-token summaries.
- Keep large tool output out of the main context.

Working rules stay unchanged: fff for search, focused checks while editing, the
full gate before a signed commit, one concern per commit, and leave unrelated
dirty files alone.

At the boundary: update the progress file with the objective, decisions,
completed and active work, blockers, next move, and relevant files. Start the
next session from it; do not fork.

First response: the remaining phase goal, the boundary, and the context numbers.
Do not restate this prompt.
