Soft context reminder, not a command to compress.

Do not compress solely because this reminder fired. Continue working with targeted reads and small outputs, and update your scratch notes.
Compress during this turn only if the context is close to the max limit or a clearly stale closed raw span of at least 40 messages or 40k removed tokens exists after the last active compressed block. If you do compress, prefer one wide closed range and batch independent ranges in one call.
Leave the active working set and newest raw tail uncompressed. Never start at, overlap, or include an existing compressed block. If no eligible span meets the threshold, continue working; do not compress active work.
