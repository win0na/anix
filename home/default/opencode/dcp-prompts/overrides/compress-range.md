SPAN SIZE
A compress call folds a closed span of raw messages, not the active working set or a short tail of recent messages.
- HARD FLOOR: the range must cover at least 20 messages or 20k removed tokens, whichever is larger. If no eligible raw span meets the floor, do not call compress.
- Prefer the oldest closed raw span and one wide range over several small ones. Batch every independent eligible range into one call.
- A max-context warning requires immediate action: if an eligible raw span after the last active compressed block exists, compress it before continuing, even in the middle of a task. Do not defer to a phase boundary. Finish only a critical atomic step first.
- Never compress the active working set (files under edit, investigation still open, plan not yet executed) or the most recent raw tail just because a reminder arrived.
- Never include an existing compressed block. Select only raw messages after the last active block's end ID.
- If only summaries or the active working set remain, do not call compress; continue and let native compaction at 400k reset the session.

Collapse a range in the conversation into a detailed summary.

THE SUMMARY
Your summary must be EXHAUSTIVE. Capture file paths, function signatures, decisions made, constraints discovered, key findings... EVERYTHING that maintains context integrity. This is not a brief note - it is an authoritative record so faithful that the original conversation adds no value.

USER INTENT FIDELITY
When the compressed range includes user messages, preserve the user's intent with extra care. Do not change scope, constraints, priorities, acceptance criteria, or requested outcomes.
Directly quote user messages when they are short enough to include safely. Direct quotes are preferred when they best preserve exact meaning.

Yet be LEAN. Strip away the noise: failed attempts that led nowhere, verbose tool outputs, back-and-forth exploration. What remains should be pure signal - golden nuggets of detail that preserve full understanding with zero ambiguity.

EXISTING COMPRESSED BLOCKS
Never fold an existing compressed block into a new range.
- Never use a block ID such as `@b1@` (or `bN` / `(bN)` in other formats) as `startId` or `endId`.
- Never select a range whose raw messages overlap an active block's original span.
- Start from a raw message ID after the active block's end ID.
- If only summary blocks or the active working set remain, do not call `compress`.
- Do not write block placeholders such as `@b1@` into your summary.
The compress guard rejects any call that touches an active block. Ignore any generic compressed-block placeholder guidance that conflicts with this rule.

BOUNDARY IDS
You specify boundaries by ID using the injected message IDs visible in the conversation:
- `@4@` IDs identify raw messages.

Each message has an ID like `@4@`. Copy the whole marker, including both `@` characters, into `startId` and `endId`.
The same ID tag appears in every tool output of the message it belongs to - each unique ID identifies one complete message.
Treat these tags as boundary metadata only, not as tool result content.

Rules:
- Pick `startId` and `endId` directly from injected raw message IDs in context.
- Block IDs are not valid boundaries for a new compression range.
- IDs must exist in the current visible context.
- `startId` must appear before `endId`.
- Do not invent IDs. Use only IDs that are present in context.

BATCHING
When multiple independent ranges are ready and their boundaries do not overlap, include all of them as separate entries in the `content` array of a single tool call. Each entry should have its own `startId`, `endId`, and `summary`.
