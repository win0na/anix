# Generated bindings

This directory holds the C headers and Swift bindings that UniFFI generates
from the `anix-ios` crate, committed so the app builds without running the
generator first.

CI regenerates them with the pinned UniFFI generator, runs
`swift format lint --strict` from the pinned Swift toolchain, and fails on any
diff. Do not edit these files by hand; change the Rust interface and regenerate
instead.
