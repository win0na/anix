# Working in anix

Read [README.md](README.md) for what anix is and [docs/](docs/) for how to
use it. This file covers changing the repository. Docs follow
[docs/writing.md](docs/writing.md).

## Checks

`./scripts/check.sh` is the full gate. It evaluates `anix`, `amac`, and
`amac-intel`, checks the shell and PowerShell scripts, diffs the generated
command block in `docs/reference.md`, enforces the docs budgets and the Vale
voice gate, and runs the Rust, node, typo, and `apw` self-test checks. It parses
every `tests/e2e/*.bats` file with `bats --count`, but does not run them.

`./scripts/check.sh --fast` is the iteration gate: only the brew-shim and
anix Rust tests and both Node suites. It skips the system evaluations, the
docs drift, budget and voice checks, shell and PowerShell lint, typos, the `apw`
self-test, and all e2e tests. Use it while editing; run the full gate before
the final commit.

- One crate: `cargo test -p anix`
- End to end, separately from `check.sh`: the focused pair with
  `./tests/e2e/run.sh tests/e2e/cli.bats tests/e2e/mac.bats`, or the whole
  suite with `./tests/e2e/run.sh tests/e2e/*.bats`
- Enable the hook once: `git config core.hooksPath .githooks` (it runs the
  full script before a push)

## Docs

[docs/writing.md](docs/writing.md) is the style guide. Read it before editing
prose, and change it and the rule it describes in the same commit.

- Second person, imperative for steps, present tense, active voice.
- One idea per sentence. Split anything over 25 words with two "and"s.
- Match `docs/install.md` for how-tos and `docs/how-it-works.md` for explanation.
- `README.md` is a signpost: positioning, one runnable command, links.
- `docs/reference.md` is generated in part. Never hand-edit the `cli:start`
  block.
- Edit the section. Never regenerate a whole page, and do not add sections the
  request did not ask for.
- Run a command before you claim it works. If you did not, say so.
- The gate is `./scripts/check.sh`, which checks budgets and runs Vale at error
  level over `README.md` and `docs/*.md`.

The banned words live in `styles/config/vocabularies/House/reject.txt`, and the
house rules live in `styles/House/`. Add a term there instead of writing a new
rule.

## Nix traps

- `local/` is gitignored and load-bearing: `flake.nix` reads
  `local/anix.toml` and `local/mac-builder.pub`. Never commit it.
- `nix build .` cannot see `local/`, and `packages` has no `default` set.
  Build with `nix build "path:$PWD#anix"`, as the CLI does.
- A git flake reads only staged files. A new file needs `git add -N` before
  `nix build` or `nix flake check` can see it.
- `path:` copies the whole tree, `local/` included, into the world-readable
  store. Use it on this machine only.
- On Linux, evaluate the darwin configurations; build only the Linux
  packages.

## Crates and platforms

The Rust workspace is at the repository root: `crates/anix` is the CLI and
`crates/anix-host` holds host-side libraries. Tool crates under `pkgs/<name>/`
stay standalone projects with their own `Cargo.toml` and `Cargo.lock`; the
root workspace excludes `pkgs`. Pass `--manifest-path` for those and commit
their lockfiles with the change that needs them.

`anix` is a NixOS and WSL host; `amac` and `amac-intel` are nix-darwin
configurations. Platform support and versions are in [README.md](README.md).

## Commits

`type(scope): summary`, lowercase, imperative, no period. The body says why.

```text
fix(install): export the Ubuntu distro, not the target
```

During a multi-round audit, do not commit after each round. Keep every fix in
the working tree and make the final signed commit(s) only at the end of all
work, after the full gate passes. One concern per commit. No formatter or
clippy gate is configured, so keep a repo-wide `cargo fmt` or other drive-by
formatting out of a focused change.

Commits are signed. Set `commit.gpgsign` and `user.signingkey` for your Git
identity, and keep the public key on the GitHub account. Keep the private key
in `~/.gnupg`, never in the repository. `git commit -S` is the explicit form;
verify with `git log --show-signature -1`.

## Push

Push when `./scripts/check.sh` passes. `main` is published; `local/` and the
secrets it names never are.
