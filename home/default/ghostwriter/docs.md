# Docs profile

Selected bundle: anix docs, 2026-12-02.

Provenance: house profile derived from the anix README and the 2026-12-02 docs
plan. Not a sample of the author's personal writing.

Models:
- README: what it is, install, first run, command line, requirements, docs.
- How-to: `install`, `operate`, `herdr`. Action, result, stop.
- Explanation: `how-it-works`. About the mechanism, no procedure.
- Reference: `reference.md`. Neutral, generated, no instructions.

## Reader
An anix user or operator on Windows, WSL, NixOS, or macOS. They know their
platform and a shell. They do not know anix internals. They have a task and want
to finish it without reading the source.

## Classify first (Diataxis)
- How-to: a task for a competent reader. It assumes the reader knows why.
- Explanation: the answer first, then the mechanism.
- Reference: neutral, mirrors the product, no instructions.

One type per file. Split a mixed page. `reference.md` is the only reference.
`how-it-works.md` is the only explanation of internal behavior.

Outside `how-it-works.md` and `reference.md`, a page never describes what a
command, script, or installer does internally. A how-to says what you run and
what you see. Link the mechanism from the how-to.

## Structure
- Start with the outcome the page produces.
- Conditions before steps: platform, rights, disk, keys.
- A process with more than one action is a numbered or bulleted list.
- Each item is one action, the result the reader sees, and the condition that
  stops the reader. An item that needs two actions is two items.
- Put the common path first. Put variants under their own headings.
- A heading carries the message the reader sees. In troubleshooting it is the
  literal error.
- State a limit before the command that hits it.
- Define a term at first use.
- Link to `how-it-works.md` for behavior and `reference.md` for flags, paths,
  and exit codes.
- End with the next page the reader needs.

## Voice
Use `soul.md`. Second person, present tense, active voice. Full sentences with
articles and verbs. One idea per sentence. Do not chain actions with semicolons.
No "simply", "just", or "easy".

## Measured

| Page | Lines | Words |
| --- | --- | --- |
| `README.md` | 60 | 300 |
| `install.md` | 75 | 480 |
| `operate.md` | 85 | 500 |
| `herdr.md` | 75 | 450 |
| `ios.md` | 85 | 480 |
| `troubleshooting.md` | 115 | 660 |
| `how-it-works.md` | 190 | 1350 |
| `rex.md` | 160 | 1200 |
| `blood.md` | 70 | 450 |
| `bare-metal.md` | 82 | 800 |
| `reference.md` | generated | - |

`scripts/check.sh` enforces the ceilings. Change the numbers in
`docs/writing.md`, this file, `readme.md`, and `scripts/check.sh` together.

- Opening: one sentence, 10-25 words.
- Paragraph: one to four sentences.
- Step: one action, one visible result, one stop condition.
- Sentence: aim for 25 words or fewer.

## Code and commands
- One command per block. Put the platform in a heading or a comment.
- Use real paths, host names, and values. Placeholders are `UPPER_SNAKE_CASE`
  and explained once.
- Show the result in a comment or one sentence when the reader needs it to
  continue.
- Do not show a command before the page establishes its conditions.

## anix conventions
- `anix` is the NixOS-WSL host. `amac` is the Mac. `anix` in code font is the
  CLI.
- `install.sh` runs on Linux, WSL, and macOS. `install.ps1` runs on Windows.
- Use sentence case for headings, bold for UI labels, and code font for
  identifiers and paths.
- Use "set up" as the verb and "setup" as the noun.

## Hygiene
- Delete docs for removed features.
- Docs change in the same commit as the code or flag.
- No status reports, dated plans, or hand-typed freshness dates.
- Every page is linked from another page, with relative links.

## Cut
- A symptom that `troubleshooting.md` already carries.
- A prompt-by-prompt description of a form.
- Branches and fallbacks the reader does not act on.

## Review
- Read the page as its reader, in order.
- Every step has one action, a visible result, and a stop condition.
- Flag any sentence that narrates internals outside `how-it-works.md` and
  `reference.md`.
- Check flags and defaults against `reference.md`.
- Resolve every link. Report by file and severity: check, issue, fix.
- No praise. Clean files pass.

## Anti-patterns
- A paragraph that narrates what a script does.
- A step with two actions, or a branch tree in prose.
- A how-to that explains the design, or an explanation that lists steps.
- A summary that repeats the intro.
- Marketing language in a reference page.
- "Simply", "just", "easy".

## Not me
- A docs page written for the maintainer.
- Prose that explains every script path by path.
- A run-on sentence with three semicolons.
- A page that mixes how-to, explanation, and reference.

## Edits
- 2026-12-02: "Steps say what I do and see, not what the script does." Move the
  mechanism to `how-it-works.md`.
- 2026-12-02: "Use a bulleted list for a process, not a long sentence."

## Excerpts
(no personal excerpts yet.)
