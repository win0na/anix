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
  1.1.0-preview.4) instead of `64`. Terminals track raw graphics separately
  from `Picture`, allocate process-global wire ids, call the new `resized`
  hook on open and `RESIZED` frames, clean up graphics and clear the screen on
  room changes and full clears, and emit explicit deletions for transitions
  and dropped terminals.
- `src/picture.rs`: `Picture::rgb` is an `Arc<Vec<u8>>` with cheap clones and
  pointer-fast equality; add `from_rgb`, a process-global nonzero id allocator
  (`next_image_id`), `escape_with_id` with `m`/`q=1` continuation chunks, and
  `remove_for_id`/`REMOVE` compatibility.
- `src/graphic.rs`: new raw Kitty graphics SDK for multiple RGBA images and
  placements (`GraphicImage`, `Placement`, `Graphics`) and the per-terminal
  wire-id tracker (upload-only `a=t` chunks, stable placement ids,
  version/content replacement, explicit deletes).
- `src/block.rs`: add `Block::graphics`, `Block::resized`, `Block::draw_room` and
  `Block::draw_screen` (defaults keep older blocks working).
- `src/host.rs`: forward the new block methods, return graphics from draws, use
  `draw_screen` for the `screen` method, and add `Host::resized` with `Cx`
  event/wake/redraw handling.
- `src/testing.rs`: parse multiple graphics uploads, placements and deletes in
  the simulated terminal; expose `Pane::graphics`, `graphics_commands`, `clears`
  and `resize_cells`; verify `Pane::view` fires the resized hook; add tests for
  alpha placements, moves, replacements, removals, resizes, hooks, clicks and
  chunks.
- `tests/pane.rs`: adapt the test picture fill to `Arc::make_mut`.
- `src/spec.rs`: `Spec::open(claims)` adds the flavor `open` claim list to
  `to_json()` and to the pipes `welcome` JSON, and has a unit test for both
  forms.
- `Cargo.toml`: made standalone for this package.
