# Blood

Installs Blood 0.0.25 on anix and Apple Silicon Macs and adds its compiler,
standard library, and OpenCode skill.

## Requirements

- You need anix or an Apple Silicon Mac with macOS 15 or later. Intel Macs
  have no upstream Blood binary and stay unchanged.
- Blood is early pre-alpha. It has no compatibility before 1.0, and its crypto
  and TLS packages are unaudited. Do not use it in production.
- The package includes Clang, LLD, Git, and LLVM 21, so building programs does
  not need extra host packages.

## Install

Run the switch for the host you want to update.

```sh
anix rebuild
```

From anix, run `anix rebuild amac` to switch the Mac. The switch installs
`blood` 0.0.25 and links the upstream skill at
`~/.config/opencode/skills/blood`. Restart OpenCode to load it.

## Use Blood

Create a project and move into its directory.

```sh
blood new hello
```

```sh
cd hello
```

```sh
blood test
```

```sh
blood build
```

`blood run` builds and runs the entry. `blood check` and `blood lint` finish
the source before a build. `blood guide` lists language topics and
`blood guide std` lists standard-library signatures.

## Language server

`blood lsp` serves diagnostics, hover, definitions, document and workspace
symbols, and folding over stdio. It has no completion, rename, references, or
formatting. Point an editor's Blood LSP client at `blood lsp`.

## Limits

- The version stays pinned to 0.0.25. `blood update` and
  `blood toolchain install` exit 2; update `pkgs/blood/default.nix` instead.
- The wrapper sets `BLOOD_CC`, `BLOOD_GIT`, and `BLOOD_LIBLLVM` to bundled
  tools. Override `BLOOD_CC` to use another Clang.
- Blood has no formatter. `blood lint --fix` applies lint fixes only.
