# Writing docs

Rules for every page in `docs/` and for `README.md`. Measured against uv, deno,
ruff, bun, ghostty, starship, zoxide, atuin, and apw on 2026-11-29.

If you use the ghostwriter skill, this page is the profile for anix docs. It
overrides `~/.config/ghostwriter/docs.md` and `soul.md` in this repository.

## Budgets

| Page | Lines | Words |
| --- | --- | --- |
| `README.md` | 60 | 500 |
| a how-to: `install`, `migration` | 60 | 500 |
| a runbook: `operate` | 100 | 600 |
| an explanation: `editor` | 80 | 600 |
| `troubleshooting.md` | 100 | 700 |
| `reference.md` | generated | - |

`./scripts/check.sh` fails a page over its ceiling. `reference.md` and this
page are exempt.

## Shape

- Open with the outcome, not the coverage: "Installs `apw` and opens the
  interface", not "Covers a first install".
- Install before the feature list. The shortest working top layer is one
  sentence, the install command, a first run, and links (deno: 116 lines).
- One command per block. Put the platform in a comment or a heading.
- Link to the page that carries the detail instead of repeating it. uv,
  ghostty, and deno all end the README at a docs link.
- State a limit before the command that hits it.
- One page, one job. A how-to does not list alternatives; a reference does not
  instruct.

## Prose

- Second person, imperative for steps. One action per step, with a visible
  result.
- Define a term at first use. "The script", not "the shim".
- A heading carries the message the reader sees. In troubleshooting it is the
  literal error.
- Variants get headings, not bold run-ins.
- Limits get one named section.
- Close with the next page and the condition for it.

## Cut

- Rationale the command does not need.
- A step-by-step account of what a script does.
- A prompt-by-prompt description of a form.
- A symptom that `troubleshooting.md` already carries.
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
| anix | 52 | 281 | 12 |

Our pages are shorter than these because `docs/` carries the detail. ripgrep,
fd, and bat run 541 to 949 lines because the README is also the manual; their
first screen still answers what it is and how to install it.
