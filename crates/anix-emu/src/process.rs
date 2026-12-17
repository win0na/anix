//! Guest processes, threads, and the run loop.
//!
//! A [`Process`] owns one emulated address space and one or more [`Thread`]s,
//! each with its own [`CpuState`]. [`Process::run_slice`] executes a bounded
//! number of instructions and reports whether the process is still running,
//! exited with a status, or used up its budget. Because iOS has no `fork`, a
//! process is just this in-host structure; the plan's `clone` semantics for
//! sharing address spaces between threads are not implemented yet.

use crate::cpu::{self, CpuError, CpuState, Step};
use crate::host::Host;
use crate::memory::{AddressSpace, MemoryError, Permissions};
use crate::syscall::{DispatchOutcome, Kernel};
use crate::vfs::OpenFile;

/// Guest process identifier.
pub type Pid = u32;
/// Guest thread identifier.
pub type Tid = u32;

/// Result of running an instruction slice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunOutcome {
    /// The process is runnable but yielded without exiting or exhausting its
    /// budget (reserved for blocking system calls and thread switches).
    Running,
    /// The process exited with this status.
    Exited(i32),
    /// The instruction budget ran out before the process exited.
    BudgetExhausted,
}

/// One guest thread.
#[derive(Debug)]
pub struct Thread {
    /// Thread identifier.
    pub tid: Tid,
    /// Architectural state.
    pub cpu: CpuState,
    /// Whether the thread has exited.
    pub exited: bool,
}

/// The guest program break.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BrkRegion {
    /// First byte of the heap.
    pub base: u64,
    /// Current program break.
    pub current: u64,
    /// End of the mapped heap.
    pub limit: u64,
}

/// A guest file descriptor.
#[derive(Debug)]
pub enum FileDescriptor {
    /// Standard input.
    Stdin,
    /// Standard output.
    Stdout,
    /// Standard error.
    Stderr,
    /// An open file in the guest VFS.
    File(OpenFile),
}

/// The per-process file descriptor table.
#[derive(Debug)]
pub struct FileTable {
    entries: Vec<Option<FileDescriptor>>,
}

impl FileTable {
    /// A table with stdin, stdout and stderr open.
    pub fn new() -> Self {
        Self {
            entries: vec![
                Some(FileDescriptor::Stdin),
                Some(FileDescriptor::Stdout),
                Some(FileDescriptor::Stderr),
            ],
        }
    }

    /// Looks up an open descriptor.
    pub fn get(&self, fd: i32) -> Option<&FileDescriptor> {
        if fd < 0 {
            return None;
        }
        self.entries.get(fd as usize).and_then(Option::as_ref)
    }

    /// Looks up an open descriptor mutably.
    pub fn get_mut(&mut self, fd: i32) -> Option<&mut FileDescriptor> {
        if fd < 0 {
            return None;
        }
        self.entries.get_mut(fd as usize).and_then(Option::as_mut)
    }

    /// Installs `descriptor` in the lowest free slot and returns its fd.
    pub fn insert(&mut self, descriptor: FileDescriptor) -> i32 {
        for (index, slot) in self.entries.iter_mut().enumerate() {
            if slot.is_none() {
                *slot = Some(descriptor);
                return index as i32;
            }
        }
        self.entries.push(Some(descriptor));
        (self.entries.len() - 1) as i32
    }

    /// Closes `fd`, returning false when it was not open.
    pub fn close(&mut self, fd: i32) -> bool {
        if fd < 0 {
            return false;
        }
        match self.entries.get_mut(fd as usize) {
            Some(slot) if slot.is_some() => {
                *slot = None;
                true
            }
            _ => false,
        }
    }

    /// Closes every descriptor.
    ///
    /// Dropping the open file descriptions releases the advisory locks they
    /// hold, so this is the cleanup for process exit and crashes.
    pub fn close_all(&mut self) {
        for slot in &mut self.entries {
            *slot = None;
        }
    }
}

impl Default for FileTable {
    fn default() -> Self {
        Self::new()
    }
}

/// A guest process.
#[derive(Debug)]
pub struct Process {
    pid: Pid,
    threads: Vec<Thread>,
    /// The process address space.
    pub memory: AddressSpace,
    /// The process file descriptor table.
    pub fds: FileTable,
    brk: Option<BrkRegion>,
    exit_status: Option<i32>,
    fault: Option<CpuError>,
    current: usize,
}

impl Process {
    /// Creates a single-threaded process at `entry` with stack pointer `sp`.
    pub fn new(pid: Pid, memory: AddressSpace, entry: u64, sp: u64) -> Self {
        Self {
            pid,
            threads: vec![Thread {
                tid: pid,
                cpu: CpuState::new(entry, sp),
                exited: false,
            }],
            memory,
            fds: FileTable::new(),
            brk: None,
            exit_status: None,
            fault: None,
            current: 0,
        }
    }

    /// Process identifier.
    pub fn pid(&self) -> Pid {
        self.pid
    }

    /// Threads of this process.
    pub fn threads(&self) -> &[Thread] {
        &self.threads
    }

    /// Adds a thread sharing this process's address space.
    ///
    /// The plan's `clone` sharing rules are not implemented yet; this is the
    /// minimal thread container the run loop needs.
    ///
    /// TODO(docs/ios-rescope-plan.md "Isolation boundary"): implement guest
    /// `clone` semantics, including explicit address-space sharing.
    pub fn spawn_thread(&mut self, tid: Tid, entry: u64, sp: u64) {
        self.threads.push(Thread {
            tid,
            cpu: CpuState::new(entry, sp),
            exited: false,
        });
    }

    /// The thread that most recently ran.
    pub fn current_thread(&self) -> &Thread {
        &self.threads[self.current]
    }

    /// The thread that most recently ran, mutably.
    pub fn current_thread_mut(&mut self) -> &mut Thread {
        &mut self.threads[self.current]
    }

    /// Maps a heap region and starts tracking the program break.
    pub fn enable_heap(&mut self, base: u64, size: u64) -> Result<(), MemoryError> {
        self.memory.map(base, size, Permissions::READ_WRITE)?;
        let limit = base
            .checked_add(size)
            .ok_or(MemoryError::OutOfRange { addr: base, len: size })?;
        self.brk = Some(BrkRegion {
            base,
            current: base,
            limit,
        });
        Ok(())
    }

    /// The program break region, if the process has a heap.
    pub fn brk(&self) -> Option<&BrkRegion> {
        self.brk.as_ref()
    }

    /// The program break region, if the process has a heap.
    pub fn brk_mut(&mut self) -> Option<&mut BrkRegion> {
        self.brk.as_mut()
    }

    /// Exit status once the process has exited.
    pub fn exit_status(&self) -> Option<i32> {
        self.exit_status
    }

    /// The fault that terminated the process, if any.
    pub fn fault(&self) -> Option<&CpuError> {
        self.fault.as_ref()
    }

    /// Marks the process exited with `code`.
    ///
    /// `exit` and `exit_group` both end the process for now; per-thread exit
    /// arrives with guest `clone` support.
    pub fn request_exit(&mut self, code: i32) {
        self.exit_status = Some(code & 0xFF);
        for thread in &mut self.threads {
            thread.exited = true;
        }
    }

    /// Runs at most `budget` instructions.
    pub fn run_slice<H: Host>(&mut self, budget: u64, kernel: &mut Kernel<H>) -> RunOutcome {
        if let Some(status) = self.exit_status {
            return RunOutcome::Exited(status);
        }
        for _ in 0..budget {
            let Some(index) = self.next_runnable() else {
                return RunOutcome::Exited(self.exit_status.unwrap_or(0));
            };
            self.current = index;
            let step = {
                let thread = &mut self.threads[index];
                cpu::step(&mut thread.cpu, &mut self.memory)
            };
            match step {
                Ok(Step::Continue) => {}
                Ok(Step::Syscall { .. }) => match kernel.dispatch(self) {
                    DispatchOutcome::Continue => {}
                    DispatchOutcome::Exit(_) => {}
                },
                Err(err) => {
                    let status = 128 + err.signal();
                    self.fault = Some(err);
                    self.exit_status = Some(status);
                    for thread in &mut self.threads {
                        thread.exited = true;
                    }
                    // A crashed guest must not keep advisory locks alive.
                    self.fds.close_all();
                    return RunOutcome::Exited(status);
                }
            }
            if let Some(status) = self.exit_status {
                return RunOutcome::Exited(status);
            }
        }
        RunOutcome::BudgetExhausted
    }

    fn next_runnable(&self) -> Option<usize> {
        let len = self.threads.len();
        (0..len)
            .map(|offset| (self.current + offset) % len)
            .find(|index| !self.threads[*index].exited)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::HeadlessHost;
    use crate::loader::{self, DEFAULT_STACK_SIZE, DEFAULT_STACK_TOP};
    use crate::test_image::{loop_elf, tiny_elf, TempDir};
    use crate::vfs::Vfs;

    const ET_EXEC: u16 = 2;
    const ET_DYN: u16 = 3;
    const LOAD_BIAS: u64 = 0x0040_0000;

    fn boot(image: &[u8], bias: u64) -> (Process, Kernel<HeadlessHost>, TempDir) {
        let temp = TempDir::new("process");
        let root = temp.path().join("root");
        std::fs::create_dir_all(&root).unwrap();
        let mut memory = AddressSpace::new();
        let loaded = loader::load(image, &mut memory, bias).expect("image loads");
        let sp = loader::build_initial_stack(
            &mut memory,
            DEFAULT_STACK_TOP,
            DEFAULT_STACK_SIZE,
            &["tiny"],
            &[] as &[&str],
            &loaded.auxv(),
        )
        .expect("stack builds");
        let process = Process::new(1, memory, loaded.entry, sp);
        let kernel = Kernel::new(Vfs::new(&root).unwrap(), HeadlessHost::new());
        (process, kernel, temp)
    }

    #[test]
    fn runs_write_and_exit_vertical_slice() {
        let (mut process, mut kernel, _temp) = boot(&tiny_elf(ET_EXEC), 0);
        let outcome = process.run_slice(1000, &mut kernel);
        assert_eq!(outcome, RunOutcome::Exited(3));
        assert_eq!(kernel.host.stdout, b"ok\n");
        assert_eq!(process.exit_status(), Some(3));
        assert!(process.fault().is_none());
    }

    #[test]
    fn runs_position_independent_image_with_bias() {
        let (mut process, mut kernel, _temp) = boot(&tiny_elf(ET_DYN), LOAD_BIAS);
        let outcome = process.run_slice(1000, &mut kernel);
        assert_eq!(outcome, RunOutcome::Exited(3));
        assert_eq!(kernel.host.stdout, b"ok\n");
    }

    #[test]
    fn budget_exhaustion_stops_an_infinite_loop() {
        let (mut process, mut kernel, _temp) = boot(&loop_elf(), 0);
        let outcome = process.run_slice(10, &mut kernel);
        assert_eq!(outcome, RunOutcome::BudgetExhausted);
        assert_eq!(process.exit_status(), None);
    }

    #[test]
    fn unsupported_instruction_faults_the_process() {
        let temp = TempDir::new("process-fault");
        let root = temp.path().join("root");
        std::fs::create_dir_all(&root).unwrap();
        let mut memory = AddressSpace::new();
        memory
            .map(0x1000, crate::memory::PAGE_SIZE, Permissions::READ_WRITE_EXECUTE)
            .unwrap();
        memory.write_u32(0x1000, 0x0000_0000).unwrap();
        let mut process = Process::new(1, memory, 0x1000, 0x8000);
        let mut kernel = Kernel::new(Vfs::new(&root).unwrap(), HeadlessHost::new());
        assert_eq!(process.run_slice(1, &mut kernel), RunOutcome::Exited(132));
        assert!(process.fault().is_some());
    }

    #[test]
    fn file_table_reuses_closed_slots() {
        let mut table = FileTable::new();
        assert!(table.close(0));
        assert!(!table.close(0));
        assert_eq!(table.insert(FileDescriptor::Stdin), 0);
        assert!(table.get(0).is_some());
        assert!(table.get(9).is_none());
    }
}
