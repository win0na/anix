# Writing docs

These rules cover every page in `docs/` and `README.md`. The measurements come
from uv, deno, ruff, bun, ghostty, starship, zoxide, and this repo.

Ghostwriter is installed from pinned inputs in `nix/home/default/skills.nix`
and reads the profile in `nix/home/default/ghostwriter/`: `soul.md` for the
voice, `docs.md` for these pages, and `readme.md` for the README. The profile
repeats these rules. Change both in the same commit. Run `avoid-ai-writing` in
edit mode after a draft.

## Where behavior goes

| Page | Carries | Never carries |
| --- | --- | --- |
| how-to: `install`, `operate`, `desktop`, `t2`, `conversion`, `windows` | the action, the result, the stop condition | what a script or command does inside |
| runbook: `secrets`, `bare-metal` | paths, keys, recovery steps, stop conditions | script internals |
| explanation: `how-it-works`, `architecture` | why and how it works | a procedure |
| tool guide: `rex`, `rea`, `blood` | the installed tool and its setup steps | repository architecture |
| reference: `reference.md` | flags, defaults, paths, exit codes | instructions |

`how-it-works.md` and `architecture.md` carry internal behavior. A how-to links
to them instead of explaining the mechanism.

## Budgets

| Page | Lines | Words |
| --- | --- | --- |
| `README.md` | 60 | 300 |
| `install` | 75 | 480 |
| `operate` | 85 | 500 |
| `desktop` | 80 | 500 |
| `t2` | 80 | 480 |
| `conversion` | 75 | 450 |
| `secrets` | 80 | 500 |
| `windows` | 80 | 500 |
| `bare-metal` | 82 | 800 |
| `architecture` | 70 | 450 |
| `rea` | 70 | 450 |
| `blood` | 70 | 450 |
| `how-it-works` | 190 | 1350 |
| `troubleshooting` | 115 | 660 |
| `rex` | 160 | 1200 |
| `reference` | generated | - |

Pages must stay under these ceilings. `reference.md` and this page are exempt.
A line ceiling tracks structure and a word ceiling tracks content, so a page
with more headings and lists can grow in lines without growing in words.

## Enforcement

`tests/check.sh --docs` runs the docs check and typos. The full gate also runs
Vale at error level over `README.md` and `docs/**/*.md` when `config/styles`
and `vale` are available.

Vale reads `config/.vale.ini`. Its house rules are in `config/styles/House/`:

- `SentenceLength` fails a page whose average sentence runs over 28 words.
- `EmDash` fails any em dash, because the voice bans them.
- `Antithesis` fails "not just X, but Y", including the split form.
- `SlopPhrases` fails the phrases listed in that file.

The word list is `config/styles/config/vocabularies/House/reject.txt`, and every
entry fails. `accept.txt` fixes the spelling of project names, so `Anix` fails
and `anix` passes. Add a term to one file or the other, then rerun.

Run the docs gate alone:

```sh
./tests/check.sh --docs
```

## Shape

- Open with the outcome: "Installs Blood and links its OpenCode skill", not
  "Covers a Blood install".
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
- Do not chain several actions with semicolons. Three actions in one sentence
  become three items.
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
  `how-it-works.md` or `architecture.md`.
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
| anix | 52 | 249 | 12 |

Our pages are shorter than these because `docs/` carries the detail. ripgrep,
fd, and bat run 541 to 949 lines because the README is also the manual. Their
first screen still answers what it is and how to install it.
