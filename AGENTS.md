# Working in anix

Read [README.md](README.md) for what anix is and [docs/](docs/) for how to
use it. This file covers changing the repository. Docs follow
[docs/writing.md](docs/writing.md).

## Check before you commit

`./scripts/check.sh` is the gate. It evaluates `anix`, `amac`, and
`amac-intel`, checks the shell and PowerShell scripts, diffs the generated
command block in `docs/reference.md`, and runs the Rust, node, and typo checks.

- One crate: `cargo test --manifest-path pkgs/anix-cli/Cargo.toml`
- End to end: `./tests/e2e/run.sh tests/e2e/*.bats`
- Enable the hook once: `git config core.hooksPath .githooks` (it runs the
  same script before a push)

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

`pkgs/<name>/` is a standalone crate with its own `Cargo.toml` and
`Cargo.lock`; there is no root workspace. Pass `--manifest-path` and commit
the lockfile with the change that needs it.

`anix` is a NixOS and WSL host; `amac` and `amac-intel` are nix-darwin
configurations. Platform support and versions are in [README.md](README.md).

## Commits

`type(scope): summary`, lowercase, imperative, no period. The body says why.

```text
fix(migrate): export the Ubuntu distro, not the target
```

One concern per commit. No formatter or clippy gate is configured, so keep a
repo-wide `cargo fmt` or other drive-by formatting out of a focused change.

Commits are signed. `commit.gpgsign` and `user.signingkey` are set globally for
`winnie@winneon.moe`, and the public key is on the GitHub account. Keep the
private key in `~/.gnupg`, never in the repository. `git commit -S` is the
explicit form; verify with `git log --show-signature -1`.

## Push

Push when `./scripts/check.sh` passes. `main` is published; `local/` and the
secrets it names never are.
