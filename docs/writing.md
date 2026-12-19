# Writing docs

These rules cover every page in `docs/` and `README.md`. The measurements come
from uv, deno, ruff, bun, ghostty, starship, zoxide, atuin, and apw, checked on
2026-11-29, and from this repo on 2026-12-10.

Ghostwriter is installed by anix from pinned inputs in `home/default/skills.nix`
and reads the profile in `home/default/ghostwriter/`: `soul.md` for the voice,
`docs.md` for these pages, and `readme.md` for the README. The profile repeats
these rules. Change both in the same commit. Run `avoid-ai-writing` in edit mode
after a draft.

## Where behavior goes

| Page | Carries | Never carries |
| --- | --- | --- |
| how-to: `install`, `operate`, `herdr` | the action, the result, the stop condition | what a script or command does inside |
| explanation: `how-it-works` | why and how it works | a procedure |
| reference: `reference.md` | flags, defaults, paths, exit codes | instructions |

`how-it-works.md` is the only page outside `reference.md` where internal
behavior belongs. A how-to links to it instead of explaining it.

## Budgets

| Page | Lines | Words |
| --- | --- | --- |
| `README.md` | 60 | 300 |
| a how-to: `install` | 70 | 450 |
| a runbook: `operate` | 85 | 500 |
| a how-to: `herdr` | 75 | 450 |
| a how-to: `ios` | 85 | 480 |
| a how-to: `rea` | 70 | 450 |
| an explanation: `how-it-works` | 190 | 1350 |
| `troubleshooting.md` | 115 | 660 |
| `rex.md` | 140 | 950 |
| `reference.md` | generated | - |

`./scripts/check.sh` fails a page over its ceiling. `reference.md` and this page
are exempt. `ios-rescope-plan.md` is an active working plan and has no line or
word ceiling; the Vale voice gate and typo checks still apply to it. A line
ceiling tracks structure and a word ceiling tracks content, so a page with more
headings and lists can grow in lines without growing in words.

## Enforcement

`./scripts/check.sh` runs two doc gates: the budget table above, and Vale at
error level over `README.md` and `docs/*.md`.

Vale reads `.vale.ini`. Its house rules are in `styles/House/`:

- `SentenceLength` fails a page whose average sentence runs over 28 words.
- `EmDash` fails any em dash, because the voice bans them.
- `Antithesis` fails "not just X, but Y", including the split form.
- `SlopPhrases` fails the phrases listed in that file.

The word list is `styles/config/vocabularies/House/reject.txt`, and every entry
fails. `accept.txt` fixes the spelling of project names, so `Anix` fails and
`anix` passes. Add a term to one file or the other, then rerun.

Run the gate alone:

```sh
vale --minAlertLevel=error README.md docs/*.md
```

`vale sync` fetches the Google package on first use.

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
| anix | 57 | 245 | 10 |

Our pages are shorter than these because `docs/` carries the detail. ripgrep,
fd, and bat run 541 to 949 lines because the README is also the manual. Their
first screen still answers what it is and how to install it.
