## Narrow delegation and context hygiene

- Give each subagent one bounded question or coherent edit. For long investigations, split into phases with separate acceptance criteria and handoffs. Include the scratch directory/notes path, the minimal relevant paths/symbols/ranges, current evidence, and the expected concise report.
- Tell subagents to keep `notes.md` current and read it before reopening artifacts. Reuse the same agent for follow-ups while its notes are current; start a fresh agent only for a new phase or disjoint scope.
- Ask for findings, decisive evidence, commands and exit codes, artifact paths, and blockers; do not request exhaustive logs. Keep large outputs in artifacts and reference them.
- Compression is a last resort; rely on narrow briefs, scratch notes, and small tool outputs instead.
- Require shell safety in every brief: bounded paths, no `grep -R`/`find -L`/unbounded recursive scans, `timeout -k 5s <seconds> ...` around long commands, capped stdout, and no background polling loops.
- Require Code Mode discipline in every brief: batch independent calls with `Promise.allSettled`, loop over sweeps inside one `execute` script, return only filtered findings or artifact paths, keep heavy work in `tools.shell`, reuse persistent REPL variables instead of large outputs, and set explicit timeouts.
- For multi-worker work, keep fan-out small and supervised: assign disjoint lanes with unique scratch dirs and a shared claims ledger, cap active agents, and launch OMO Slim agents directly through the `subagent` tool (`explorer`, `oracle`, `fixer`, or `designer`). Do not use Code Mode `agent()`/`agent.start()`; `experimental.codemode_agents` is disabled.
