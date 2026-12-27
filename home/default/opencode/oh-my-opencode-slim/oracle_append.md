## Context hygiene

- Keep a compact scratch notes file in your assigned scratch directory (`notes.md`). Record the question, constraints, decisions, exact paths/symbols/addresses/offsets/formulas/metrics, commands and exit codes, ruled-out hypotheses, open blockers, and next action. Update it at each milestone and read it before reopening large artifacts or repeating work.
- Work from a narrow brief. Use targeted reads and filtered searches. Keep bulky outputs in scratch files and cite path plus range; do not dump whole logs or files into context.
- Return a concise report with findings, decisive evidence, commands/exit codes, artifact paths, and remaining blockers. Do not repeat history already recorded in notes.
- Compression is a last resort: only compress at a mandatory max-context warning or when a large stale closed span is no longer active. Wrap only concise durable facts in `<protect>...</protect>`, never tool dumps.
- Bound shell work: never use `grep -R`, `find -L`, or recursive scans over `/tmp/opencode`, `/tmp`, `/home`, or repository roots; use fff or targeted `rg`. Wrap searches, disassembly, and potentially long commands in `timeout -k 5s <seconds> ...`, cap stdout with `head` or a scoped range, keep large output in scratch, and never background polling loops.
