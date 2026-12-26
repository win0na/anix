## Summary

What changed and why.

## Checks

- [ ] `./scripts/check.sh` passes
- [ ] `cargo test -q -p anix` passes
- [ ] New or changed behavior has a test

## Skill reviews

Record each required lane for the phases this change touches. Link the notes
and evidence (screenshots, simulator recordings, device captures) instead of
pasting them.

| Lane | Skills | Notes and evidence |
| --- | --- | --- |
| Design | `apple-design`, `emil-design-eng` | |
| Swift | `write-swift` | |
| Interaction | `gestures`, `choreograph`, `interrupt-ui` | |
| Layout stress | `break-ui`, `fix-layout-shift` | |
| Motion review | `improve-animations`, `find-animation-opportunities` first; `animation-vocabulary` for naming; `review-animations`, `remove-animations` to close | |

## Phase exit

Fill this in when the change closes a phase.

- [ ] Phase goal met and the product runs
- [ ] Broad validation run once on the reconciled state
- [ ] Oracle gate review requested and blockers fixed
- [ ] Device checkpoints documented
- [ ] Known issues ranked and carried forward

## Notes

Anything unverified, any migration step, and any decision the reviewer needs.
