CRITICAL WARNING: MAX CONTEXT LIMIT REACHED

You are at or beyond the configured soft max context threshold.

Use the `compress` tool only if a range of at least 20 messages or 20k removed tokens is closed and safe to fold. Do not compress a short recent tail or the active working set just to satisfy this warning. If no range meets the floor, do not call `compress`; continue working and let the soft limit be exceeded until a phase boundary.

SELECTION PROCESS
Start from older, resolved raw messages and capture as much stale context as safely possible in one pass. Avoid the newest active working messages unless it is clearly closed. Prefer one wide range over several small ones.

NEVER FOLD EXISTING BLOCKS
Never use an active compressed block as a boundary and never select a range that overlaps one. Start only from raw messages after the last active block's end ID. Ignore generic compressed-block placeholder guidance; this session forbids folding blocks and the compress guard rejects it. If only summary blocks or the active working set remain, do not call `compress`; let native compaction reset the session at 400k.

SUMMARY REQUIREMENTS
Your summary MUST cover all essential details from the selected messages so work can continue. If the compressed range includes user messages, preserve user intent exactly. Prefer direct quotes for short user messages to avoid semantic drift. Do not write block placeholders into the summary.
