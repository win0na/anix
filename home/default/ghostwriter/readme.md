# README profile

Selected bundle: anix README, 2026-12-02.

Provenance: house profile derived from the anix README and the 2026-12-02 docs
plan.

## Reader
Someone arriving from GitHub with fifteen seconds and one question: does this
run my Windows, WSL, or Mac setup, and how do I install it? They are not a
contributor. Build, release, and repository layout do not belong here.

## Spine
1. `# anix`, then one or two sentences: one flake for the NixOS-WSL host and the
   nix-darwin Mac, one CLI for keys, secrets, and daily commands.
2. `## Install`: the two installers, one command each. Linux, WSL, and macOS
   first. Windows second. Link to `docs/install.md` for every path.
3. `## First run`: what `anix install` asks for, the files it writes, and the
   one backup the reader must keep.
4. `## Command line`: five or six commands with a one-line purpose each.
5. `## Requirements`: platforms, versions, disk, admin rights.
6. `## Docs`: one line of links, including `how-it-works`.
7. `## License`.

## Voice
Use `soul.md`. Full sentences. Install before the feature list. A command block
holds one command. No badges: anix is not registry-listed. No screenshots.

## Never
- A sentence that explains what an installer or script does internally. Link to
  `docs/how-it-works.md` instead.
- A feature list before the install commands.
- The same install matrix as `docs/install.md`.
- Marketing adjectives or a "Why anix" section.
- A contributor or build section.

## Measured
- 60 lines and 300 words, enforced by `scripts/check.sh`.
- Opening: one or two sentences, 10-30 words.
- Install appears in the first third of the page.

## Edits
- 2026-12-02: "Steps say what I do and see, not what the script does." The README
  links the mechanism to `docs/how-it-works.md`.
