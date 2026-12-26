//! Clean-room user-mode Linux runtime and host bridges.
//!
//! This crate is the interpreter vertical slice described by
//! `docs/ios-rescope-plan.md` under "Runtime and userland". It emulates guest
//! aarch64 instructions and translates Linux system calls to host services,
//! running guest processes inside the host process model because iOS provides
//! no `fork`.
//!
//! The pieces are:
//!
//! - [`memory`]: per-process guest address spaces with page permissions.
//! - [`loader`]: the aarch64 ELF loader and initial process stack.
//! - [`cpu`]: the ARM64 interpreter.
//! - [`process`]: processes, threads, and the instruction-budget run loop.
//! - [`syscall`]: Linux ABI translation for the implemented subset.
//! - [`vfs`]: the guest-rooted virtual filesystem and mount table.
//! - [`jit`]: the JIT launch probe and executable code cache.
//! - [`pty`], [`net`], [`host`], [`surface`], [`audio`], [`gpu`]: host bridges.

pub mod audio;
pub mod cpu;
pub mod event;
pub mod gpu;
pub mod host;
pub mod jit;
pub mod loader;
pub mod memory;
pub mod net;
pub mod pipe;
pub mod process;
pub mod pty;
pub mod runner;
pub mod surface;
pub mod syscall;
pub mod unix;
pub mod vfs;

#[cfg(test)]
mod isolation;
#[cfg(test)]
mod test_image;
