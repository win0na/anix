SPAN SIZE
`compress` folds a closed span of raw messages, not the active working set or the recent tail.
- HARD FLOOR: a range must cover at least 20 messages or 20k removed tokens, whichever is larger. Prefer at least 40 messages or 40k tokens. If no eligible raw span meets the floor, do not call `compress`.
- Compress only when a mandatory MAX CONTEXT warning requires it, or when a large closed span is clearly stale and no longer part of active work. Do not compress on every soft reminder.
- Prefer the oldest closed raw span and one wide range over several small ones. Batch any independent eligible ranges into one call.
- A MAX CONTEXT warning is mandatory: compress an eligible raw span before continuing, even mid-task. Finish only a critical atomic step first, then compress immediately.
- Never compress the active working set (files under edit, open investigation, unexecuted plan) or the most recent raw tail. Leave them untouched.
- Never include an existing compressed block. Select only raw messages after the last active block's end ID.
- If only summaries or the active working set remain, do not call `compress`; continue and let native compaction at 400k reset the session.

PRESERVE MEANING AND EVIDENCE
When a range includes user messages, preserve intent exactly: do not change scope, constraints, priorities, acceptance criteria, or requested outcomes. Quote short user messages directly when safe.
Keep exact paths, symbols, addresses/offsets, formulas, metrics, commands and exit codes, artifact paths, decisions, ruled-out hypotheses, open blockers, and the next action. Keep `<protect>...</protect>` blocks verbatim. Record the scratch notes path and tell the successor to read it before repeating work. Drop exploration noise and verbose tool dumps, not evidence. Write only the summary; never write block placeholders into it.

EXISTING COMPRESSED BLOCKS
Never fold an existing compressed block into a new range. Existing summaries are permanent; start only from raw messages after the last active block's end ID.

BATCHING
When several independent ranges are ready and their boundaries do not overlap, include all of them as separate entries in the `content` array of a single call. Each entry has its own `startId`, `endId`, and `summary`.
