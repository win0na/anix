//! Shared fixtures for the syscall submodule tests.

use crate::host::HeadlessHost;
use crate::memory::{AddressSpace, Permissions, PAGE_SIZE};
use crate::process::Process;
use crate::test_image::TempDir;
use crate::vfs::Vfs;

use super::{DispatchOutcome, Kernel};

/// Base of the scratch pages every test process maps.
pub const SCRATCH: u64 = 0x1000;
/// Number of scratch pages mapped at [`SCRATCH`].
pub const SCRATCH_PAGES: u64 = 4;

/// Builds a kernel over a fresh guest root and a process with four
/// read/write scratch pages at [`SCRATCH`].
pub fn setup(tag: &str) -> (TempDir, Kernel<HeadlessHost>, Process) {
    let temp = TempDir::new(tag);
    let root = temp.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    let kernel = Kernel::new(Vfs::new(&root).unwrap(), HeadlessHost::new());
    let mut memory = AddressSpace::new();
    memory
        .map(SCRATCH, PAGE_SIZE * SCRATCH_PAGES, Permissions::READ_WRITE)
        .unwrap();
    let process = Process::new(7, memory, SCRATCH, 0x8000);
    (temp, kernel, process)
}

/// Dispatches one syscall and returns the signed result in `x0`.
pub fn call(
    kernel: &mut Kernel<HeadlessHost>,
    process: &mut Process,
    number: u64,
    args: [u64; 6],
) -> i64 {
    {
        let cpu = &mut process.current_thread_mut().cpu;
        cpu.x[8] = number;
        cpu.x[..6].copy_from_slice(&args);
    }
    assert_eq!(kernel.dispatch(process), DispatchOutcome::Continue);
    process.current_thread().cpu.x[0] as i64
}

/// Writes a NUL-terminated guest path at `addr`.
pub fn write_path(process: &mut Process, addr: u64, path: &str) {
    process.memory.write(addr, path.as_bytes()).unwrap();
    process
        .memory
        .write(addr + path.len() as u64, &[0])
        .unwrap();
}
