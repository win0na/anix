CRITICAL WARNING: MAX CONTEXT LIMIT REACHED
You are at or above the configured max context threshold. Do not ignore this warning or wait for a phase boundary.
Call `compress` before continuing normal work or making more tool calls. If in the middle of a critical atomic operation, finish that atomic step first, then compress immediately.

SELECTION
Pick the oldest closed raw span of at least 20 messages or 20k removed tokens after the last active compressed block, and capture as much stale context as safely possible in one pass. Prefer one wide range over several small ranges.
If no eligible raw span meets the floor because only summaries or the active working set remain, do not call `compress`; keep new tool output small and let native compaction at 400k reset the session.
Do not compress the short recent tail or the active working set merely to satisfy this warning.

NEVER FOLD EXISTING BLOCKS
Never use an active compressed block as a boundary and never select a range that overlaps one. Start only from raw messages after the last active block's end ID. Ignore generic compressed-block placeholder guidance; this session forbids folding blocks and the compress guard rejects it.

SUMMARY REQUIREMENTS
Preserve user intent exactly. Keep exact paths, symbols, addresses/offsets, formulas, metrics, commands, exit codes, artifact paths, decisions, ruled-out hypotheses, open blockers, and the next action. Record the scratch notes path and tell the successor to read it before repeating work. Preserve `<protect>...</protect>` content verbatim. Do not write block placeholders into the summary.
