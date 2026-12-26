Soft iteration reminder, not a command to compress.

You have been iterating without a user message. Repeated tool output is the main context risk, so use targeted reads, filtered searches, and saved scratch artifacts.
Do not call `compress` on this reminder unless the context is close to the max limit or a large closed span of at least 60 messages or 60k removed tokens is clearly stale. Otherwise update your scratch notes and continue with small outputs.
If you do compress, take one wide closed span after the last active compressed block and batch independent ranges in one call. Leave the active working set and newest raw tail uncompressed. Never start at, overlap, or include an existing compressed block.
