# Vendored rex-block

`rex-block` is vendored from the upstream project
[`mortenoh/rex-rs`](https://github.com/mortenoh/rex-rs), at commit
`dee1909` (`feat(rex-emulator): go back in time by holding a key or a trigger`,
2025-12-25). Upstream is dual licensed under MIT OR Apache-2.0, as are the
preserved `LICENSE-MIT` and `LICENSE-APACHE` files.

The crate is kept standalone inside this package so the Nix build does not
need network access for the dependency. `Cargo.toml` was rewritten to drop
workspace inheritance (edition 2024, rust-version 1.95, version and
dependencies copied from the upstream workspace).

Local changes against upstream:

- `src/pipes.rs`: the reported protocol revision is `69` (Rex
  1.1.0-preview.4) instead of `64`.
- `src/spec.rs`: `Spec::open(claims)` adds the flavor `open` claim list to
  `to_json()` and to the pipes `welcome` JSON, and has a unit test for both
  forms.
- `Cargo.toml`: made standalone for this package.
