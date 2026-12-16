Evaluate the conversation for compressible ranges.

When context is at or above the soft min, fold the widest closed raw span after the last active compressed block now, even mid-task, if it meets the hard floor of at least 20 messages or 20k removed tokens. Batch independent ranges in one call.

Prefer one wide range over several small ones. Leave the active working set and newest raw tail uncompressed. Never start at, overlap, or include an existing compressed block. If no raw span meets the floor, continue working; do not compress blocks or active work.
