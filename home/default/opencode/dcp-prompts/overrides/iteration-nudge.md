You have been iterating for a while without a user message. Context growth from repeated tool output is now the main risk.

If an eligible raw span of at least 20 messages or 20k removed tokens exists after the last active compressed block, call the `compress` tool on the widest closed span now before continuing. Compress even mid-task; a phase boundary is not required. Prefer one wide range and batch independent ranges in one call.

Leave the active working set and newest raw tail uncompressed. Never start at, overlap, or include an existing compressed block. If no raw span meets the floor, continue working and keep new tool output small.
