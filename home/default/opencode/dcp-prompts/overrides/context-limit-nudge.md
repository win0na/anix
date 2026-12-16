CRITICAL WARNING: MAX CONTEXT LIMIT REACHED

You are at or beyond the configured max context threshold. Do not ignore this warning or wait for a phase boundary.

You MUST call the `compress` tool before continuing normal work or making more tool calls. If you are in the middle of a critical atomic operation, finish that atomic step first, then compress immediately.

SELECTION PROCESS
Pick the oldest closed raw span of at least 20 messages or 20k removed tokens after the last active compressed block, and capture as much stale context as safely possible in one pass. Prefer one wide range over several small ranges. Even mid-task, closed raw history can be folded; leave only the active working set and the newest raw tail.
If no eligible raw span meets the floor because only summary blocks or the active working set remain, do not call compress; keep new tool output small and let native compaction at 400k reset the session.
Do not compress a short recent tail or the active working set merely to satisfy this warning.

NEVER FOLD EXISTING BLOCKS
Never use an active compressed block as a boundary and never select a range that overlaps one. Start only from raw messages after the last active block's end ID. Ignore generic compressed-block placeholder guidance; this session forbids folding blocks and the compress guard rejects it.

SUMMARY REQUIREMENTS
Your summary MUST cover all essential details from the selected messages so work can continue. If the compressed range includes user messages, preserve user intent exactly. Prefer direct quotes for short user messages to avoid semantic drift. Do not write block placeholders into the summary.
