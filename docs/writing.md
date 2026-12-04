# Writing docs

These rules cover every page in `docs/` and `README.md`. The measurements come
from uv, deno, ruff, bun, ghostty, starship, zoxide, atuin, and apw, checked on
2026-11-29.

Ghostwriter is installed by anix from pinned inputs in `home/default/skills.nix`
and reads the profile in `home/default/ghostwriter/`: `soul.md` for the voice,
`docs.md` for these pages, and `readme.md` for the README. The profile repeats
these rules. Change both in the same commit. Run `avoid-ai-writing` in edit mode
after a draft.

## Where behavior goes

| Page | Carries | Never carries |
| --- | --- | --- |
| how-to: `install`, `migration`, `operate`, `editor` | the action, the result, the stop condition | what a script or command does inside |
| explanation: `how-it-works` | why and how it works | a procedure |
| reference: `reference.md` | flags, defaults, paths, exit codes | instructions |

`how-it-works.md` is the only page outside `reference.md` where internal
behavior belongs. A how-to links to it instead of explaining it.

## Budgets

| Page | Lines | Words |
| --- | --- | --- |
| `README.md` | 65 | 330 |
| a how-to: `install` | 65 | 630 |
| a how-to: `migration` | 60 | 500 |
| a runbook: `operate` | 95 | 550 |
| a how-to: `editor` | 75 | 450 |
| an explanation: `how-it-works` | 200 | 1400 |
| `troubleshooting.md` | 110 | 660 |
| `rex.md` | 182 | 1400 |
| `reference.md` | generated | - |

`./scripts/check.sh` fails a page over its ceiling. `reference.md` and this page
are exempt.

## Shape

- Open with the outcome: "Installs `apw` and opens the interface", not "Covers
  a first install".
- Install before the feature list. The shortest working top layer is one
  sentence, the install command, a first run, and links (deno: 116 lines).
- Conditions before steps: platform, rights, disk, keys.
- A process with more than one action is a numbered or bulleted list. Number the
  items when order matters. Bullet them when it does not.
- Each item is one action, the result the reader sees, and the condition that
  stops the reader. An item that needs two actions is two items.
- One command per block. Put the platform in a comment or a heading.
- Link to the page that carries the detail instead of repeating it. uv, ghostty,
  and deno all end the README at a docs link.
- State a limit before the command that hits it.
- One page, one job. A how-to does not list alternatives. A reference does not
  instruct.

## Prose

- Second person, imperative for steps. Present tense, active voice.
- Full sentences with articles and verbs. "Needs Ubuntu 24.04" becomes "You
  need Ubuntu 24.04".
- One idea per sentence. A sentence over 25 words with two "and"s is a candidate
  to split.
- Do not chain several actions with semicolons. Three actions in one sentence become three items.
- One action per step, with a visible result.
- Define a term at first use. "The script", not "the shim".
- A heading carries the message the reader sees. In troubleshooting it is the
  literal error.
- Variants get headings, not bold run-ins.
- Limits get one named section.
- Close with the next page and the condition for it.

## Cut

- Rationale the command does not need.
- A step-by-step account of what a script does. It belongs in
  `how-it-works.md`.
- A prompt-by-prompt description of a form.
- A symptom that `troubleshooting.md` already carries.
- Branches and fallbacks the reader does not act on.
- Badges, sponsors, a table of contents, or testimonials above the install.
- The same install matrix in the README and on a docs page.

## Measured

| Repo | README lines | Words | Install at |
| --- | --- | --- | --- |
| deno | 116 | 415 | 28 |
| atuin | 171 | 1084 | 49 |
| uv | 326 | 1119 | 50 |
| bun | 449 | 2396 | 52 |
| starship | 402 | 1421 | 142 |
| ruff | 454 | 1921 | 133 |
| zoxide | 554 | 1897 | 98 |
| apw | 89 | 346 | 12 |
| anix | 60 | 272 | 11 |

Our pages are shorter than these because `docs/` carries the detail. ripgrep,
fd, and bat run 541 to 949 lines because the README is also the manual. Their
first screen still answers what it is and how to install it.
