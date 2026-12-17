//! Guest processes, threads, and the run loop.
//!
//! A [`Process`] owns one emulated address space and one or more [`Thread`]s,
//! each with its own [`CpuState`]. [`Process::run_slice`] executes a bounded
//! number of instructions and reports whether the process is still running,
//! exited with a status, or used up its budget.
//!
//! Threads are created by the guest `clone` syscall with `CLONE_THREAD`: they
//! share this process's address space, descriptor table and signal state.
//! Process creation (`fork`, `vfork`, `clone` without `CLONE_THREAD`) is not
//! implemented, because iOS provides no `fork`; `wait4` therefore has no
//! children to report.
//!
//! Descriptors are entries in a [`FileTable`]. A [`FileDescriptor`] can be
//! duplicated: `dup` clones the entry, and files, pipe ends and sockets are
//! reference-counted so every duplicate refers to the same open file
//! description, exactly like Linux.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::cpu::{self, CpuError, CpuState, Step};
use crate::host::Host;
use crate::memory::{AddressSpace, MemoryError, Permissions};
use crate::net::GuestSocket;
use crate::pipe::PipeEnd;
use crate::syscall::{errno, DispatchOutcome, Kernel};
use crate::vfs::OpenFile;

/// Guest process identifier.
pub type Pid = u32;
/// Guest thread identifier.
pub type Tid = u32;

/// Largest number of descriptors one guest process may hold open.
pub const MAX_OPEN_FILES: usize = 1024;

/// `FD_CLOEXEC`, the only per-descriptor flag the runtime tracks.
pub const FD_CLOEXEC: i32 = 1;

/// Number of signals the runtime models (1 through 64).
pub const NSIGNALS: usize = 64;

/// `SIG_DFL`: the default disposition.
pub const SIG_DFL: u64 = 0;
/// `SIG_IGN`: ignore the signal.
pub const SIG_IGN: u64 = 1;

/// An open file description shared by every descriptor `dup`ed from it.
pub type SharedFile = Arc<Mutex<OpenFile>>;

/// Result of running an instruction slice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunOutcome {
    /// The process is runnable but yielded without exiting or exhausting its
    /// budget. Also returned when every thread is parked (for example on a
    /// futex): the caller may run another slice later, when a deadline or a
    /// peer thread can make progress.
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
    /// Set while the thread is parked on a futex.
    pub blocked: bool,
    /// Address cleared and futex-woken when the thread exits
    /// (`CLONE_CHILD_CLEARTID`).
    pub clear_child_tid: Option<u64>,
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
///
/// Cloning a descriptor (as `dup` does) shares the underlying open file
/// description: files share their offset and locks, pipe ends share their
/// buffer, sockets share their connection state.
#[derive(Debug, Clone)]
pub enum FileDescriptor {
    /// Standard input.
    Stdin,
    /// Standard output.
    Stdout,
    /// Standard error.
    Stderr,
    /// An open file in the guest VFS.
    File(SharedFile),
    /// Read end of an anonymous pipe.
    PipeRead(PipeEnd),
    /// Write end of an anonymous pipe.
    PipeWrite(PipeEnd),
    /// A loopback TCP socket.
    Socket(GuestSocket),
}

/// A failed descriptor-table operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DescriptorError {
    /// The descriptor is not open.
    BadDescriptor,
    /// The table already holds [`MAX_OPEN_FILES`] descriptors.
    TableFull,
    /// A per-descriptor flag value is not supported.
    InvalidFlags,
}

impl DescriptorError {
    /// Linux errno for this failure.
    pub fn errno(&self) -> i32 {
        match self {
            Self::BadDescriptor => errno::EBADF,
            Self::TableFull => errno::EMFILE,
            Self::InvalidFlags => errno::EINVAL,
        }
    }
}

#[derive(Debug)]
struct Slot {
    descriptor: Option<FileDescriptor>,
    cloexec: bool,
}

/// The per-process file descriptor table.
///
/// Descriptors are limited to [`MAX_OPEN_FILES`]; insertion past the limit
/// fails with [`DescriptorError::TableFull`] instead of growing without bound.
#[derive(Debug)]
pub struct FileTable {
    entries: Vec<Slot>,
}

impl FileTable {
    /// A table with stdin, stdout and stderr open.
    pub fn new() -> Self {
        Self {
            entries: vec![
                Slot {
                    descriptor: Some(FileDescriptor::Stdin),
                    cloexec: false,
                },
                Slot {
                    descriptor: Some(FileDescriptor::Stdout),
                    cloexec: false,
                },
                Slot {
                    descriptor: Some(FileDescriptor::Stderr),
                    cloexec: false,
                },
            ],
        }
    }

    /// Looks up an open descriptor.
    pub fn get(&self, fd: i32) -> Option<&FileDescriptor> {
        if fd < 0 {
            return None;
        }
        self.entries
            .get(fd as usize)
            .and_then(|slot| slot.descriptor.as_ref())
    }

    /// Looks up an open descriptor mutably.
    pub fn get_mut(&mut self, fd: i32) -> Option<&mut FileDescriptor> {
        if fd < 0 {
            return None;
        }
        self.entries
            .get_mut(fd as usize)
            .and_then(|slot| slot.descriptor.as_mut())
    }

    /// Installs `descriptor` in the lowest free slot and returns its fd.
    pub fn insert(&mut self, descriptor: FileDescriptor) -> Result<i32, DescriptorError> {
        for (index, slot) in self.entries.iter_mut().enumerate() {
            if slot.descriptor.is_none() {
                slot.descriptor = Some(descriptor);
                slot.cloexec = false;
                return Ok(index as i32);
            }
        }
        if self.entries.len() >= MAX_OPEN_FILES {
            return Err(DescriptorError::TableFull);
        }
        self.entries.push(Slot {
            descriptor: Some(descriptor),
            cloexec: false,
        });
        Ok((self.entries.len() - 1) as i32)
    }

    /// Duplicates `fd` into the lowest free slot at or above `min`.
    ///
    /// This is `fcntl(F_DUPFD)`: the new descriptor shares the open file
    /// description and starts without `FD_CLOEXEC`.
    pub fn dup_to(&mut self, fd: i32, min: i32) -> Result<i32, DescriptorError> {
        let descriptor = self.get(fd).cloned().ok_or(DescriptorError::BadDescriptor)?;
        if min < 0 {
            return Err(DescriptorError::InvalidFlags);
        }
        if min as usize >= MAX_OPEN_FILES {
            return Err(DescriptorError::TableFull);
        }
        let min = min as usize;
        while self.entries.len() <= min {
            self.entries.push(Slot {
                descriptor: None,
                cloexec: false,
            });
        }
        for index in min..self.entries.len() {
            if self.entries[index].descriptor.is_none() {
                self.entries[index].descriptor = Some(descriptor);
                self.entries[index].cloexec = false;
                return Ok(index as i32);
            }
        }
        if self.entries.len() >= MAX_OPEN_FILES {
            return Err(DescriptorError::TableFull);
        }
        self.entries.push(Slot {
            descriptor: Some(descriptor),
            cloexec: false,
        });
        Ok((self.entries.len() - 1) as i32)
    }

    /// Duplicates `fd` onto exactly `newfd`, closing what was there.
    ///
    /// This is `dup3`: `newfd` must differ from `fd` (the caller checks) and
    /// the new descriptor shares the open file description, without
    /// `FD_CLOEXEC`.
    pub fn dup3(&mut self, fd: i32, newfd: i32) -> Result<(), DescriptorError> {
        if newfd < 0 || newfd as usize >= MAX_OPEN_FILES {
            return Err(DescriptorError::BadDescriptor);
        }
        let descriptor = self.get(fd).cloned().ok_or(DescriptorError::BadDescriptor)?;
        while self.entries.len() <= newfd as usize {
            self.entries.push(Slot {
                descriptor: None,
                cloexec: false,
            });
        }
        self.entries[newfd as usize] = Slot {
            descriptor: Some(descriptor),
            cloexec: false,
        };
        Ok(())
    }

    /// Per-descriptor flags (`FD_CLOEXEC` or zero), for `F_GETFD`.
    pub fn flags(&self, fd: i32) -> Result<i32, DescriptorError> {        if fd < 0 {
            return Err(DescriptorError::BadDescriptor);
        }
        match self.entries.get(fd as usize) {
            Some(slot) if slot.descriptor.is_some() => Ok(if slot.cloexec { FD_CLOEXEC } else { 0 }),
            _ => Err(DescriptorError::BadDescriptor),
        }
    }

    /// Sets per-descriptor flags, for `F_SETFD`.
    pub fn set_flags(&mut self, fd: i32, flags: i32) -> Result<(), DescriptorError> {
        if flags & !FD_CLOEXEC != 0 {
            return Err(DescriptorError::InvalidFlags);
        }
        if fd < 0 {
            return Err(DescriptorError::BadDescriptor);
        }
        match self.entries.get_mut(fd as usize) {
            Some(slot) if slot.descriptor.is_some() => {
                slot.cloexec = flags & FD_CLOEXEC != 0;
                Ok(())
            }
            _ => Err(DescriptorError::BadDescriptor),
        }
    }

    /// Number of descriptors currently open.
    pub fn open_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|slot| slot.descriptor.is_some())
            .count()
    }

    /// Closes `fd`, returning false when it was not open.
    pub fn close(&mut self, fd: i32) -> bool {
        if fd < 0 {
            return false;
        }
        match self.entries.get_mut(fd as usize) {
            Some(slot) if slot.descriptor.is_some() => {
                slot.descriptor = None;
                slot.cloexec = false;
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
            slot.descriptor = None;
            slot.cloexec = false;
        }
    }
}

impl Default for FileTable {
    fn default() -> Self {
        Self::new()
    }
}

/// A signal disposition installed by `rt_sigaction`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SignalAction {
    /// Handler address, [`SIG_DFL`] or [`SIG_IGN`].
    pub handler: u64,
    /// `SA_*` flags.
    pub flags: u64,
    /// Restorer address.
    pub restorer: u64,
    /// Signals blocked while the handler runs.
    pub mask: u64,
}

/// Per-process signal dispositions, blocked mask and pending set.
///
/// The runtime records state but never delivers a signal to a guest handler:
/// there is no signal frame machinery. `kill` applies the default action for
/// terminating signals and drops the rest (see the syscall layer).
#[derive(Debug)]
pub struct SignalState {
    actions: Vec<SignalAction>,
    mask: u64,
    pending: u64,
}

impl SignalState {
    /// Fresh state: every signal at `SIG_DFL`, nothing blocked or pending.
    pub fn new() -> Self {
        Self {
            actions: vec![SignalAction::default(); NSIGNALS + 1],
            mask: 0,
            pending: 0,
        }
    }

    /// The disposition installed for `signal` (1 through 64).
    pub fn action(&self, signal: u64) -> Option<SignalAction> {
        usize::try_from(signal)
            .ok()
            .filter(|index| (1..=NSIGNALS).contains(index))
            .map(|index| self.actions[index])
    }

    /// Installs a disposition. Returns false for an out-of-range signal.
    pub fn set_action(&mut self, signal: u64, action: SignalAction) -> bool {
        match usize::try_from(signal)
            .ok()
            .filter(|index| (1..=NSIGNALS).contains(index))
        {
            Some(index) => {
                self.actions[index] = action;
                true
            }
            None => false,
        }
    }

    /// The blocked signal mask.
    pub fn mask(&self) -> u64 {
        self.mask
    }

    /// Replaces the blocked signal mask.
    pub fn set_mask(&mut self, mask: u64) {
        self.mask = mask;
    }

    /// The pending signal set.
    pub fn pending(&self) -> u64 {
        self.pending
    }

    /// Adds `signal` to the pending set.
    pub fn set_pending(&mut self, signal: u64) {
        if (1..=NSIGNALS as u64).contains(&signal) {
            self.pending |= 1 << (signal - 1);
        }
    }
}

impl Default for SignalState {
    fn default() -> Self {
        Self::new()
    }
}

/// A thread parked on a futex word.
#[derive(Clone, Copy, Debug)]
pub struct FutexWaiter {
    /// Guest address of the futex word.
    pub address: u64,
    /// Bitset the waiter matches (`u32::MAX` for a plain wait).
    pub bitset: u32,
    /// Thread waiting.
    pub tid: Tid,
    /// Wake deadline decoded from the wait's timeout.
    pub deadline: Option<Instant>,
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
    next_tid: Tid,
    signals: SignalState,
    futex_waiters: Vec<FutexWaiter>,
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
                blocked: false,
                clear_child_tid: None,
            }],
            memory,
            fds: FileTable::new(),
            brk: None,
            exit_status: None,
            fault: None,
            current: 0,
            next_tid: pid.saturating_add(1),
            signals: SignalState::new(),
            futex_waiters: Vec::new(),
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

    /// The thread that most recently ran.
    pub fn current_thread(&self) -> &Thread {
        &self.threads[self.current]
    }

    /// The thread that most recently ran, mutably.
    pub fn current_thread_mut(&mut self) -> &mut Thread {
        &mut self.threads[self.current]
    }

    /// Identifier of the thread that most recently ran.
    pub fn current_tid(&self) -> Tid {
        self.threads[self.current].tid
    }

    /// Adds a thread sharing this process's address space, descriptors and
    /// signal state, returning its new thread id.
    ///
    /// `cpu` is the child's initial register state (the `clone` syscall layer
    /// builds it from the parent, with `x0 = 0` and the requested stack).
    /// `clear_child_tid` is the address cleared and futex-woken on exit
    /// (`CLONE_CHILD_CLEARTID`).
    pub fn spawn_thread(&mut self, cpu: CpuState, clear_child_tid: Option<u64>) -> Tid {
        let tid = self.next_tid;
        self.next_tid = self.next_tid.wrapping_add(1).max(1);
        self.threads.push(Thread {
            tid,
            cpu,
            exited: false,
            blocked: false,
            clear_child_tid,
        });
        tid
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

    /// Signal dispositions and masks.
    pub fn signals(&self) -> &SignalState {
        &self.signals
    }

    /// Signal dispositions and masks, mutably.
    pub fn signals_mut(&mut self) -> &mut SignalState {
        &mut self.signals
    }

    /// Marks the process exited with `code`, as `exit_group` does.
    pub fn request_exit(&mut self, code: i32) {
        self.exit_status = Some(code & 0xFF);
        for thread in &mut self.threads {
            thread.exited = true;
            thread.blocked = false;
        }
        self.futex_waiters.clear();
    }

    /// Ends the current thread with `code`, as `exit` does.
    ///
    /// Returns true when this was the last thread, so the process exited too.
    /// A thread's `CLONE_CHILD_CLEARTID` address is zeroed and futex-woken,
    /// and any futex wait it owned is dropped.
    pub fn exit_current_thread(&mut self, code: i32) -> bool {
        let index = self.current;
        let tid = self.threads[index].tid;
        let clear_child_tid = self.threads[index].clear_child_tid.take();
        self.threads[index].exited = true;
        self.threads[index].blocked = false;
        self.futex_waiters.retain(|waiter| waiter.tid != tid);
        if let Some(address) = clear_child_tid {
            if self.memory.write_u32(address, 0).is_ok() {
                self.wake_futex(address, 1, None);
            }
        }
        if self.threads.iter().all(|thread| thread.exited) {
            self.exit_status = Some(code & 0xFF);
            true
        } else {
            false
        }
    }

    /// Parks the current thread on the futex word at `address`.
    pub fn block_current(&mut self, address: u64, bitset: u32, deadline: Option<Instant>) {
        let tid = self.current_tid();
        self.threads[self.current].blocked = true;
        self.futex_waiters.push(FutexWaiter {
            address,
            bitset,
            tid,
            deadline,
        });
    }

    /// Wakes up to `count` threads waiting on `address`.
    ///
    /// `bitset` filters waiters for `FUTEX_WAKE_BITSET`; `None` matches any
    /// waiter, as plain `FUTEX_WAKE` does. Returns the number woken.
    pub fn wake_futex(&mut self, address: u64, count: usize, bitset: Option<u32>) -> usize {
        let mut woken = 0;
        let mut index = 0;
        while index < self.futex_waiters.len() && woken < count {
            let waiter = self.futex_waiters[index];
            let matches = waiter.address == address
                && bitset.is_none_or(|bits| waiter.bitset & bits != 0);
            if matches {
                if let Some(thread) = self
                    .threads
                    .iter_mut()
                    .find(|thread| thread.tid == waiter.tid)
                {
                    thread.blocked = false;
                    thread.cpu.x[0] = 0;
                    woken += 1;
                }
                self.futex_waiters.remove(index);
            } else {
                index += 1;
            }
        }
        woken
    }

    /// Wakes waiters whose timeout has expired with `ETIMEDOUT`.
    pub fn expire_futex_timeouts(&mut self) -> usize {
        let now = Instant::now();
        let mut expired = 0;
        let mut index = 0;
        while index < self.futex_waiters.len() {
            match self.futex_waiters[index].deadline {
                Some(deadline) if deadline <= now => {
                    let waiter = self.futex_waiters.remove(index);
                    if let Some(thread) = self
                        .threads
                        .iter_mut()
                        .find(|thread| thread.tid == waiter.tid)
                    {
                        thread.blocked = false;
                        thread.cpu.x[0] = (-(errno::ETIMEDOUT)) as u64;
                    }
                    expired += 1;
                }
                _ => index += 1,
            }
        }
        expired
    }

    /// True when at least one thread is parked on a futex.
    pub fn has_blocked_threads(&self) -> bool {
        self.threads.iter().any(|thread| thread.blocked)
    }

    /// Number of threads parked on a futex.
    pub fn futex_waiters(&self) -> usize {
        self.futex_waiters.len()
    }

    /// Runs at most `budget` instructions.
    ///
    /// When every thread is parked the slice returns [`RunOutcome::Running`]
    /// immediately instead of spinning: a later slice expires futex timeouts
    /// or runs a woken thread.
    pub fn run_slice<H: Host>(&mut self, budget: u64, kernel: &mut Kernel<H>) -> RunOutcome {
        if let Some(status) = self.exit_status {
            return RunOutcome::Exited(status);
        }
        for _ in 0..budget {
            let Some(index) = self.next_runnable() else {
                // Nothing can run: expire futex deadlines, then report why.
                self.expire_futex_timeouts();
                if self.next_runnable().is_some() {
                    continue;
                }
                if let Some(status) = self.exit_status {
                    return RunOutcome::Exited(status);
                }
                if self.has_blocked_threads() {
                    return RunOutcome::Running;
                }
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
                        thread.blocked = false;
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
            .find(|index| !self.threads[*index].exited && !self.threads[*index].blocked)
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

    fn empty_process() -> Process {
        Process::new(1, AddressSpace::new(), 0x1000, 0x8000)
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
        assert_eq!(table.insert(FileDescriptor::Stdin), Ok(0));
        assert!(table.get(0).is_some());
        assert!(table.get(9).is_none());
    }

    #[test]
    fn file_table_is_bounded() {
        let mut table = FileTable::new();
        while table.open_count() < MAX_OPEN_FILES {
            table.insert(FileDescriptor::Stdin).unwrap();
        }
        assert_eq!(
            table.insert(FileDescriptor::Stdin),
            Err(DescriptorError::TableFull)
        );
        assert_eq!(table.flags(MAX_OPEN_FILES as i32 - 1), Ok(0));
    }

    #[test]
    fn dup_shares_the_descriptor() {
        let mut table = FileTable::new();
        let (read, _write) = PipeEnd::new(8);
        let fd = table.insert(FileDescriptor::PipeRead(read)).unwrap();
        let dup = table.dup_to(fd, 0).unwrap();
        assert_ne!(dup, fd);
        assert_eq!(table.dup_to(fd, dup + 1).unwrap(), dup + 1);
        assert!(table.close(fd));
        assert!(table.get(dup).is_some());
        assert_eq!(table.flags(dup), Ok(0));
        assert_eq!(table.set_flags(dup, FD_CLOEXEC), Ok(()));
        assert_eq!(table.flags(dup), Ok(FD_CLOEXEC));
        assert_eq!(table.set_flags(dup, 2), Err(DescriptorError::InvalidFlags));
        assert_eq!(table.dup_to(99, 0), Err(DescriptorError::BadDescriptor));
    }

    #[test]
    fn dup_to_respects_the_minimum_and_the_limit() {
        let mut table = FileTable::new();
        assert!(table.close(2));
        let fd = table.insert(FileDescriptor::Stdin).unwrap();
        assert_eq!(fd, 2);
        assert_eq!(table.dup_to(fd, 10).unwrap(), 10);
        assert_eq!(
            table.dup_to(fd, MAX_OPEN_FILES as i32),
            Err(DescriptorError::TableFull)
        );
    }

    #[test]
    fn threads_share_the_process_until_the_last_exits() {
        let mut process = empty_process();
        let child = process.spawn_thread(CpuState::new(0x2000, 0x7000), None);
        assert_ne!(child, process.pid());
        assert_eq!(process.threads().len(), 2);

        // Exiting the child leaves the process alive.
        process.current = 1;
        assert!(!process.exit_current_thread(4));
        assert_eq!(process.exit_status(), None);
        // Exiting the main thread ends the process.
        process.current = 0;
        assert!(process.exit_current_thread(3));
        assert_eq!(process.exit_status(), Some(3));
    }

    #[test]
    fn exit_group_ends_every_thread() {
        let mut process = empty_process();
        process.spawn_thread(CpuState::new(0x2000, 0x7000), None);
        process.request_exit(9);
        assert!(process.threads().iter().all(|thread| thread.exited));
        assert_eq!(process.exit_status(), Some(9));
    }

    #[test]
    fn futex_wake_unblocks_a_waiter() {
        let mut process = empty_process();
        let child = process.spawn_thread(CpuState::new(0x2000, 0x7000), None);
        process.current = 1;
        process.block_current(0x3000, u32::MAX, None);
        assert!(process.has_blocked_threads());
        assert_eq!(process.wake_futex(0x4000, 1, None), 0);
        assert_eq!(process.wake_futex(0x3000, 1, None), 1);
        assert!(!process.has_blocked_threads());
        let thread = process.threads().iter().find(|t| t.tid == child).unwrap();
        assert_eq!(thread.cpu.x[0], 0);
    }

    #[test]
    fn futex_timeout_sets_etimedout() {
        let mut process = empty_process();
        let past = Instant::now() - std::time::Duration::from_millis(1);
        process.block_current(0x3000, u32::MAX, Some(past));
        assert_eq!(process.expire_futex_timeouts(), 1);
        assert!(!process.has_blocked_threads());
        assert_eq!(
            process.current_thread().cpu.x[0] as i64,
            -(errno::ETIMEDOUT) as i64
        );
    }

    #[test]
    fn a_fully_blocked_process_yields_instead_of_spinning() {
        let temp = TempDir::new("process-blocked");
        let root = temp.path().join("root");
        std::fs::create_dir_all(&root).unwrap();
        let mut kernel = Kernel::new(Vfs::new(&root).unwrap(), HeadlessHost::new());
        let mut process = empty_process();
        process.block_current(0x3000, u32::MAX, None);
        assert_eq!(process.run_slice(10, &mut kernel), RunOutcome::Running);
    }

    #[test]
    fn thread_exit_clears_child_tid_and_wakes_waiters() {
        let mut process = empty_process();
        process
            .memory
            .map(0x4000, crate::memory::PAGE_SIZE, Permissions::READ_WRITE)
            .unwrap();
        // The main thread waits on the address the child will clear.
        process.block_current(0x4000, u32::MAX, None);
        let child = process.spawn_thread(CpuState::new(0x2000, 0x7000), Some(0x4000));
        process.memory.write_u32(0x4000, child).unwrap();
        process.current = 1;
        assert!(!process.exit_current_thread(0));
        assert_eq!(process.memory.read_u32(0x4000).unwrap(), 0);
        assert!(!process.has_blocked_threads());
        assert_eq!(process.threads()[0].cpu.x[0], 0);
    }
}
