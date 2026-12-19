//! Guest processes, threads, and the run loop.
//!
//! A [`Process`] owns one emulated address space and one or more [`Thread`]s,
//! each with its own [`CpuState`]. [`Process::run_slice`] executes a bounded
//! number of instructions and reports whether the process is still running,
//! exited with a status, or used up its budget.
//!
//! Threads are created by the guest `clone` syscall with `CLONE_THREAD`: they
//! share this process's address space, descriptor table and signal state.
//! Processes are created by `clone` without `CLONE_VM` (the aarch64 way to
//! implement `fork`): the child gets a deep copy of the address space,
//! inherited descriptors, working directory, umask and signal dispositions,
//! and a fresh pid. [`ProcessTable`] holds children created by guest
//! processes, including zombies until their parent reaps them with `wait4`.
//!
//! Descriptors are entries in a [`FileTable`]. A [`FileDescriptor`] can be
//! duplicated: `dup` clones the entry, and files, pipe ends and sockets are
//! reference-counted so every duplicate refers to the same open file
//! description, exactly like Linux.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use crate::cpu::{self, CpuError, CpuState, Step};
use crate::event::{EpollInstance, EventFd, TimerFd};
use crate::host::Host;
use crate::memory::{AddressSpace, MemoryError, Permissions, MMAP_BASE, PAGE_SIZE};
use crate::net::GuestSocket;
use crate::pipe::PipeEnd;
use crate::syscall::{errno, DispatchOutcome, Kernel};
use crate::unix::UnixSocket;
use crate::vfs::{OpenFile, ProcFdTarget, ProcSnapshot};

/// Guest process identifier.
pub type Pid = u32;
/// Guest thread identifier.
pub type Tid = u32;

/// Largest number of descriptors one guest process may hold open.
pub const MAX_OPEN_FILES: usize = 1024;

/// Default file creation mask for a new guest process.
pub const DEFAULT_UMASK: u32 = 0o022;

/// Number of resource limits modeled by `prlimit64`.
pub const RLIMIT_COUNT: usize = 16;

/// Linux `RLIM_INFINITY`.
const RLIM_INFINITY: u64 = u64::MAX;

fn default_comm() -> [u8; 16] {
    let mut comm = [0u8; 16];
    comm[..4].copy_from_slice(b"anix");
    comm
}

pub(crate) fn comm_from_path(path: &Path) -> [u8; 16] {
    let mut comm = [0u8; 16];
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy())
        .unwrap_or_default();
    let bytes = name.as_bytes();
    let count = bytes.len().min(15);
    comm[..count].copy_from_slice(&bytes[..count]);
    comm
}

fn default_rlimits() -> [(u64, u64); RLIMIT_COUNT] {
    let mut limits = [(RLIM_INFINITY, RLIM_INFINITY); RLIMIT_COUNT];
    // RLIMIT_STACK: 8 MiB soft, unlimited hard.
    limits[3] = (8 * 1024 * 1024, RLIM_INFINITY);
    // RLIMIT_CORE: no core dumps by default.
    limits[4] = (0, RLIM_INFINITY);
    // RLIMIT_NOFILE: the runtime's descriptor table limit, with room to raise.
    limits[7] = (MAX_OPEN_FILES as u64, 1_048_576);
    // RLIMIT_NICE and RLIMIT_RTPRIO cannot be raised by the guest identity.
    limits[13] = (0, 0);
    limits[14] = (0, 0);
    limits
}

/// `FD_CLOEXEC`, the only per-descriptor flag the runtime tracks.
pub const FD_CLOEXEC: i32 = 1;

/// Number of signals the runtime models (1 through 64).
pub const NSIGNALS: usize = 64;

/// `SIG_DFL`: the default disposition.
pub const SIG_DFL: u64 = 0;
/// `SIG_IGN`: ignore the signal.
pub const SIG_IGN: u64 = 1;

/// `SA_SIGINFO`: the handler takes three arguments.
///
/// Stored and reported back, but the frame still passes the signal number in
/// `x0`; the `siginfo` and `ucontext` arguments are not built.
pub const SA_SIGINFO: u64 = 0x0000_0004;
/// `SA_RESTART`: restart interruptible calls.
///
/// Stored and reported back; it has no effect because the runtime never
/// blocks a syscall.
pub const SA_RESTART: u64 = 0x1000_0000;
/// `SA_NODEFER`: do not block the delivered signal inside its handler.
pub const SA_NODEFER: u64 = 0x4000_0000;
/// `SA_RESETHAND`: reset the disposition to `SIG_DFL` on delivery.
pub const SA_RESETHAND: u64 = 0x8000_0000;

/// Magic at the base of a frame pushed for a caught signal.
const SIGFRAME_MAGIC: u64 = 0x5349_4746_524D_4531;
/// Size of one signal frame in bytes.
const SIGFRAME_SIZE: u64 = 320;
/// Size of the guest `siginfo_t` written by `rt_sigtimedwait`.
const SIGINFO_SIZE: usize = 128;
/// Offset of the saved signal number.
const SIGFRAME_SIGNAL: usize = 8;
/// Offset of the saved signal mask.
const SIGFRAME_MASK: usize = 16;
/// Offset of the saved condition flags.
const SIGFRAME_NZCV: usize = 24;
/// Offset of the saved program counter.
const SIGFRAME_PC: usize = 32;
/// Offset of the saved stack pointer.
const SIGFRAME_SP: usize = 40;
/// Offset of the first saved general register (`x0`).
const SIGFRAME_X: usize = 48;

/// Instruction that loads `x8` with the `rt_sigreturn` number.
const TRAMPOLINE_MOV_X8: u32 = 0xD280_1168; // movz x8, #139
/// Instruction that enters the kernel.
const TRAMPOLINE_SVC: u32 = 0xD400_0001; // svc #0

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

/// A `wait4` call blocked until a matching child exits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WaitRequest {
    /// Child selector (`pid` argument of `wait4`).
    pub pid: i32,
    /// `wait4` options, including `WNOHANG`.
    pub options: i32,
    /// Guest pointer for the wait status, or zero.
    pub status_addr: u64,
    /// Guest pointer for `struct rusage`, or zero.
    pub rusage_addr: u64,
}

/// A `rt_sigtimedwait` call blocked until a matching signal or deadline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SigWaitRequest {
    /// Signal set the thread is waiting for.
    pub mask: u64,
    /// Guest `siginfo_t` output address, or zero.
    pub siginfo_addr: u64,
    /// Deadline after which the wait returns `EAGAIN`, or `None` for no
    /// timeout.
    pub deadline: Option<Instant>,
}

/// Alternate signal stack configured for a thread by `sigaltstack`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AltStack {
    /// Base address (`ss_sp`).
    pub sp: u64,
    /// Size in bytes (`ss_size`).
    pub size: u64,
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
    /// Set while the thread is parked on a futex or blocked in `wait4`.
    pub blocked: bool,
    /// Address cleared and futex-woken when the thread exits
    /// (`CLONE_CHILD_CLEARTID`).
    pub clear_child_tid: Option<u64>,
    /// Thread-directed pending signals (`tgkill`), as a bit set.
    ///
    /// Process-directed signals (`kill`) are pending in the process-wide
    /// [`SignalState`] instead.
    pub pending: u64,
    /// Alternate signal stack, or `None` when disabled.
    pub altstack: Option<AltStack>,
    /// Pending blocked `wait4` request, if any.
    pub wait: Option<WaitRequest>,
    /// Pending blocked `rt_sigtimedwait` request, if any.
    pub sigwait: Option<SigWaitRequest>,
    /// Pending blocking `ppoll` request, if any.
    pub poll_wait: Option<PollWait>,
    /// Pending blocking `read` request, if any.
    pub read_wait: Option<ReadWait>,
}

/// A thread parked in `ppoll` with no timeout waiting for descriptor readiness.
#[derive(Clone, Copy, Debug)]
pub struct PollWait {
    /// Guest address of the `struct pollfd` array.
    pub fds_addr: u64,
    /// Number of entries in the array.
    pub nfds: u64,
}

/// A thread parked in `read` on a descriptor that would block.
#[derive(Clone, Copy, Debug)]
pub struct ReadWait {
    /// Descriptor being read.
    pub fd: i32,
    /// Guest destination buffer.
    pub buffer: u64,
    /// Maximum byte count.
    pub count: u64,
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
    /// An AF_UNIX socket, stream or datagram.
    Unix(UnixSocket),
    /// An eventfd counter.
    EventFd(EventFd),
    /// A timerfd timer.
    TimerFd(TimerFd),
    /// An epoll instance.
    Epoll(EpollInstance),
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

#[derive(Clone, Debug)]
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
        if self.entries[newfd as usize].descriptor.is_some() {
            self.remove_epoll_watches(newfd);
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
        if !matches!(
            self.entries.get(fd as usize),
            Some(slot) if slot.descriptor.is_some()
        ) {
            return false;
        }
        self.remove_epoll_watches(fd);
        if let Some(slot) = self.entries.get_mut(fd as usize) {
            slot.descriptor = None;
            slot.cloexec = false;
        }
        true
    }

    /// Removes `fd` from every epoll instance in this table.
    fn remove_epoll_watches(&self, fd: i32) {
        for slot in &self.entries {
            if let Some(FileDescriptor::Epoll(instance)) = &slot.descriptor {
                instance.remove_watch(fd);
            }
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

    /// Iterates over open descriptors with their numbers.
    pub fn open_entries(&self) -> impl Iterator<Item = (i32, &FileDescriptor)> {
        self.entries.iter().enumerate().filter_map(|(fd, slot)| {
            slot.descriptor
                .as_ref()
                .map(|descriptor| (fd as i32, descriptor))
        })
    }

    /// Closes every descriptor marked `FD_CLOEXEC`, for `execve`.
    pub fn close_cloexec(&mut self) {
        let closing: Vec<i32> = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, slot)| slot.cloexec && slot.descriptor.is_some())
            .map(|(index, _)| index as i32)
            .collect();
        for fd in closing {
            self.remove_epoll_watches(fd);
            if let Some(slot) = self.entries.get_mut(fd as usize) {
                slot.descriptor = None;
                slot.cloexec = false;
            }
        }
    }
}

impl Default for FileTable {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for FileTable {
    /// Clones a descriptor table for `fork`: ordinary open file descriptions
    /// stay shared, but epoll watch lists are copied per process so close
    /// cleanup in a child does not disturb the parent.
    fn clone(&self) -> Self {
        let entries = self
            .entries
            .iter()
            .map(|slot| Slot {
                descriptor: slot.descriptor.as_ref().map(|descriptor| match descriptor {
                    FileDescriptor::Epoll(instance) => {
                        FileDescriptor::Epoll(instance.fork_copy())
                    }
                    other => other.clone(),
                }),
                cloexec: slot.cloexec,
            })
            .collect();
        Self { entries }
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
/// Dispositions, the blocked mask and process-directed pending signals live
/// here; thread-directed pending signals live on each [`Thread`]. Delivery
/// happens at syscall boundaries ([`Process::deliver_pending_signals`]): a
/// caught signal pushes a frame on the guest stack, a default action exits or
/// is dropped, and an ignored signal is discarded.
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

    /// Removes `signal` from the pending set.
    pub fn clear_pending(&mut self, signal: u64) {
        if (1..=NSIGNALS as u64).contains(&signal) {
            self.pending &= !(1 << (signal - 1));
        }
    }

    /// True when `signal` is pending.
    pub fn is_pending(&self, signal: u64) -> bool {
        (1..=NSIGNALS as u64).contains(&signal) && self.pending & (1 << (signal - 1)) != 0
    }

    /// Copies inherited dispositions and mask for `fork`; pending signals are
    /// not inherited, as on Linux.
    fn clone_for_fork(&self) -> Self {
        Self {
            actions: self.actions.clone(),
            mask: self.mask,
            pending: 0,
        }
    }

    /// Resets dispositions for `execve`: caught handlers return to `SIG_DFL`,
    /// ignored signals stay ignored, and the blocked mask is preserved.
    fn reset_for_exec(&mut self) {
        for action in &mut self.actions {
            if action.handler != SIG_IGN {
                *action = SignalAction::default();
            }
        }
        self.pending = 0;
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
    ppid: Pid,
    threads: Vec<Thread>,
    /// The process address space.
    pub memory: AddressSpace,
    /// The process file descriptor table.
    pub fds: FileTable,
    brk: Option<BrkRegion>,
    exit_status: Option<i32>,
    exit_signal: Option<i32>,
    exit_reported: bool,
    in_table: bool,
    fault: Option<CpuError>,
    current: usize,
    next_tid: Tid,
    signals: SignalState,
    futex_waiters: Vec<FutexWaiter>,
    trampoline: Option<u64>,
    cwd: PathBuf,
    pgid: Pid,
    sid: Pid,
    umask: u32,
    comm: [u8; 16],
    exe: PathBuf,
    argv: Vec<Vec<u8>>,
    env: Vec<Vec<u8>>,
    dumpable: u32,
    pdeathsig: i32,
    no_new_privs: bool,
    rlimits: [(u64, u64); RLIMIT_COUNT],
}

impl Process {
    /// Creates a single-threaded process at `entry` with stack pointer `sp`.
    pub fn new(pid: Pid, memory: AddressSpace, entry: u64, sp: u64) -> Self {
        Self {
            pid,
            ppid: 0,
            threads: vec![Thread {
                tid: pid,
                cpu: CpuState::new(entry, sp),
                exited: false,
                blocked: false,
                clear_child_tid: None,
                pending: 0,
                altstack: None,
                wait: None,
                sigwait: None,
                poll_wait: None,
                read_wait: None,
            }],
            memory,
            fds: FileTable::new(),
            brk: None,
            exit_status: None,
            exit_signal: None,
            exit_reported: false,
            in_table: false,
            fault: None,
            current: 0,
            next_tid: pid.saturating_add(1),
            signals: SignalState::new(),
            futex_waiters: Vec::new(),
            trampoline: None,
            cwd: PathBuf::from("/"),
            pgid: pid,
            sid: pid,
            umask: DEFAULT_UMASK,
            comm: default_comm(),
            exe: PathBuf::from("/bin/anix"),
            argv: Vec::new(),
            env: Vec::new(),
            dumpable: 1,
            pdeathsig: 0,
            no_new_privs: false,
            rlimits: default_rlimits(),
        }
    }

    /// Process identifier.
    pub fn pid(&self) -> Pid {
        self.pid
    }

    /// Parent process identifier (`0` for the root process or an orphan with
    /// no init process to reparent to).
    pub fn ppid(&self) -> Pid {
        self.ppid
    }

    /// Sets the parent process identifier.
    pub fn set_ppid(&mut self, ppid: Pid) {
        self.ppid = ppid;
    }

    /// Whether this process was created by the kernel's process table rather
    /// than by the public [`Process::new`] entry point.
    pub(crate) fn in_table(&self) -> bool {
        self.in_table
    }

    /// Threads of this process.
    pub fn threads(&self) -> &[Thread] {
        &self.threads
    }

    /// Threads of this process, mutably.
    pub fn threads_mut(&mut self) -> &mut [Thread] {
        &mut self.threads
    }

    /// True once the process has exited (including while it is a zombie).
    pub fn is_exited(&self) -> bool {
        self.exit_status.is_some()
    }

    /// True when at least one thread can run now.
    pub fn has_runnable_thread(&self) -> bool {
        self.threads
            .iter()
            .any(|thread| !thread.exited && !thread.blocked)
    }

    /// True when a thread is blocked in `wait4`.
    pub fn has_waiting_threads(&self) -> bool {
        self.threads.iter().any(|thread| thread.wait.is_some())
    }

    /// True when a thread is parked in `ppoll`.
    pub fn has_poll_waiters(&self) -> bool {
        self.threads.iter().any(|thread| thread.poll_wait.is_some())
    }

    /// True when a thread is parked in `read`.
    pub fn has_read_waiters(&self) -> bool {
        self.threads.iter().any(|thread| thread.read_wait.is_some())
    }

    /// Linux wait status for a zombie process.
    pub fn wait_status(&self) -> i32 {
        if let Some(signal) = self.exit_signal {
            signal & 0x7f
        } else {
            (self.exit_status.unwrap_or(0) & 0xff) << 8
        }
    }

    /// Marks the exit as reported to the kernel process table once.
    pub(crate) fn note_exit_once(&mut self) -> bool {
        if self.exit_status.is_some() && !self.exit_reported {
            self.exit_reported = true;
            true
        } else {
            false
        }
    }

    /// Sets the main thread's `CLONE_CHILD_CLEARTID` address.
    pub fn set_main_thread_clear_child_tid(&mut self, address: u64) {
        if let Some(thread) = self.threads.first_mut() {
            thread.clear_child_tid = Some(address);
        }
    }

    /// Creates a forked child with a fresh pid and parent pid.
    ///
    /// The child has a deep copy of the address space, inherited descriptors
    /// (sharing their open file descriptions, including `FD_CLOEXEC` flags),
    /// working directory, umask, resource limits and signal dispositions. Only
    /// the calling thread survives, resuming after the `svc` with `x0 = 0`.
    pub fn fork_child(&self, pid: Pid, ppid: Pid) -> Self {
        let mut cpu = self.threads[self.current].cpu;
        cpu.x[0] = 0;
        Self {
            pid,
            ppid,
            threads: vec![Thread {
                tid: pid,
                cpu,
                exited: false,
                blocked: false,
                clear_child_tid: None,
                pending: 0,
                altstack: None,
                wait: None,
                sigwait: None,
                poll_wait: None,
                read_wait: None,
            }],
            memory: self.memory.clone(),
            fds: self.fds.clone(),
            brk: self.brk,
            exit_status: None,
            exit_signal: None,
            exit_reported: false,
            in_table: true,
            fault: None,
            current: 0,
            next_tid: pid.saturating_add(1),
            signals: self.signals.clone_for_fork(),
            futex_waiters: Vec::new(),
            trampoline: self.trampoline,
            cwd: self.cwd.clone(),
            pgid: self.pgid,
            sid: self.sid,
            umask: self.umask,
            comm: self.comm,
            exe: self.exe.clone(),
            argv: self.argv.clone(),
            env: self.env.clone(),
            dumpable: self.dumpable,
            pdeathsig: self.pdeathsig,
            no_new_privs: self.no_new_privs,
            rlimits: self.rlimits,
        }
    }

    /// Replaces the process image for a successful `execve`.
    ///
    /// The new address space, entry point, stack pointer and heap region have
    /// already been built and validated by the caller, so this cannot fail.
    /// Every other thread is discarded, caught signal handlers are reset,
    /// close-on-exec descriptors are closed and the new thread starts at
    /// `entry` with `sp`.
    pub fn replace_image(
        &mut self,
        memory: AddressSpace,
        entry: u64,
        sp: u64,
        brk: Option<BrkRegion>,
        exe: PathBuf,
        argv: Vec<Vec<u8>>,
        env: Vec<Vec<u8>>,
    ) {
        self.memory = memory;
        self.brk = brk;
        self.exit_status = None;
        self.exit_signal = None;
        self.exit_reported = false;
        self.fault = None;
        self.current = 0;
        self.next_tid = self.pid.saturating_add(1);
        self.threads = vec![Thread {
            tid: self.pid,
            cpu: CpuState::new(entry, sp),
            exited: false,
            blocked: false,
            clear_child_tid: None,
            pending: 0,
            altstack: None,
            wait: None,
            sigwait: None,
            poll_wait: None,
            read_wait: None,
        }];
        self.signals.reset_for_exec();
        self.futex_waiters.clear();
        self.trampoline = None;
        self.fds.close_cloexec();
        self.exe = exe;
        self.comm = comm_from_path(&self.exe);
        self.argv = argv;
        self.env = env;
        self.dumpable = 1;
        self.pdeathsig = 0;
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

    /// Guest working directory for relative path resolution.
    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    /// Replaces the guest working directory with a normalized absolute path.
    pub fn set_cwd(&mut self, cwd: PathBuf) {
        self.cwd = cwd;
    }

    /// Process group identifier.
    pub fn pgid(&self) -> Pid {
        self.pgid
    }

    /// Sets the process group identifier.
    pub fn set_pgid(&mut self, pgid: Pid) {
        self.pgid = pgid;
    }

    /// Session identifier.
    pub fn sid(&self) -> Pid {
        self.sid
    }

    /// Sets the session identifier.
    pub fn set_sid(&mut self, sid: Pid) {
        self.sid = sid;
    }

    /// Current file creation mask.
    pub fn umask(&self) -> u32 {
        self.umask
    }

    /// Replaces the file creation mask and returns the previous one.
    pub fn set_umask(&mut self, mask: u32) -> u32 {
        let previous = self.umask;
        self.umask = mask & 0o777;
        previous
    }

    /// NUL-padded task command name (`PR_GET_NAME`).
    pub fn comm(&self) -> &[u8; 16] {
        &self.comm
    }

    /// Replaces the task command name.
    pub fn set_comm(&mut self, comm: [u8; 16]) {
        self.comm = comm;
    }

    /// Guest path of the currently running executable.
    pub fn exe_path(&self) -> &Path {
        &self.exe
    }

    /// Replaces the guest executable path and task name.
    pub fn set_exe_path(&mut self, exe: impl Into<PathBuf>) {
        self.exe = exe.into();
        self.comm = comm_from_path(&self.exe);
    }

    /// Guest `argv` of the current image.
    pub fn argv(&self) -> &[Vec<u8>] {
        &self.argv
    }

    /// Replaces the guest `argv`.
    pub fn set_argv(&mut self, argv: Vec<Vec<u8>>) {
        self.argv = argv;
    }

    /// Guest `envp` of the current image.
    pub fn environment(&self) -> &[Vec<u8>] {
        &self.env
    }

    /// Replaces the guest `envp`.
    pub fn set_environment(&mut self, env: Vec<Vec<u8>>) {
        self.env = env;
    }

    /// Builds the snapshot the synthetic `/proc` exposes for this process.
    pub(crate) fn proc_snapshot(&self) -> ProcSnapshot {
        let mut fds = BTreeMap::new();
        for (fd, descriptor) in self.fds.open_entries() {
            let target = match descriptor {
                FileDescriptor::File(file) => {
                    let guard = file.lock().unwrap_or_else(PoisonError::into_inner);
                    ProcFdTarget::Path(guard.guest_path().to_path_buf())
                }
                FileDescriptor::Stdin
                | FileDescriptor::Stdout
                | FileDescriptor::Stderr
                | FileDescriptor::PipeRead(_)
                | FileDescriptor::PipeWrite(_) => ProcFdTarget::Pseudo(format!("pipe:[{fd}]")),
                FileDescriptor::Socket(_) | FileDescriptor::Unix(_) => {
                    ProcFdTarget::Pseudo(format!("socket:[{fd}]"))
                }
                FileDescriptor::EventFd(_) => {
                    ProcFdTarget::Pseudo("anon_inode:[eventfd]".to_owned())
                }
                FileDescriptor::TimerFd(_) => {
                    ProcFdTarget::Pseudo("anon_inode:[timerfd]".to_owned())
                }
                FileDescriptor::Epoll(_) => {
                    ProcFdTarget::Pseudo("anon_inode:[eventpoll]".to_owned())
                }
            };
            fds.insert(fd, target);
        }
        ProcSnapshot {
            pid: self.pid,
            ppid: self.ppid,
            pgrp: self.pgid,
            session: self.sid,
            umask: self.umask,
            comm: self.comm.to_vec(),
            exe: self.exe.clone(),
            cwd: self.cwd.clone(),
            argv: self.argv.clone(),
            env: self.env.clone(),
            fds,
            maps: String::new(),
            threads: self.threads.len(),
        }
    }

    /// Dumpable state reported by `PR_GET_DUMPABLE`.
    pub fn dumpable(&self) -> u32 {
        self.dumpable
    }

    /// Sets the dumpable state (`0`, `1` or `2`).
    pub fn set_dumpable(&mut self, dumpable: u32) {
        self.dumpable = dumpable;
    }

    /// Parent-death signal (`PR_GET_PDEATHSIG`).
    pub fn pdeathsig(&self) -> i32 {
        self.pdeathsig
    }

    /// Sets the parent-death signal.
    pub fn set_pdeathsig(&mut self, signal: i32) {
        self.pdeathsig = signal;
    }

    /// Whether `no_new_privs` is set.
    pub fn no_new_privs(&self) -> bool {
        self.no_new_privs
    }

    /// Sets `no_new_privs`.
    pub fn set_no_new_privs(&mut self) {
        self.no_new_privs = true;
    }

    /// Reads resource limit `resource`, if the index is in range.
    pub fn rlimit(&self, resource: usize) -> Option<(u64, u64)> {
        self.rlimits.get(resource).copied()
    }

    /// Replaces resource limit `resource`, if the index is in range.
    pub fn set_rlimit(&mut self, resource: usize, limit: (u64, u64)) -> bool {
        match self.rlimits.get_mut(resource) {
            Some(slot) => {
                *slot = limit;
                true
            }
            None => false,
        }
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
            pending: 0,
            altstack: None,
            wait: None,
            sigwait: None,
            poll_wait: None,
            read_wait: None,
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

    /// Queues a process-directed signal, as `kill` does.
    ///
    /// The signal is delivered when the process next reaches a syscall
    /// boundary: [`Process::deliver_pending_signals`] applies the disposition.
    pub fn queue_signal(&mut self, signal: i32) {
        if signal > 0 {
            self.signals.set_pending(signal as u64);
        }
    }

    /// Queues a thread-directed signal, as `tgkill` does.
    ///
    /// Returns false when no live thread has `tid`, which the caller reports
    /// as `ESRCH`.
    pub fn queue_thread_signal(&mut self, tid: Tid, signal: i32) -> bool {
        if signal <= 0 {
            return self
                .threads
                .iter()
                .any(|thread| thread.tid == tid && !thread.exited);
        }
        match self
            .threads
            .iter_mut()
            .find(|thread| thread.tid == tid && !thread.exited)
        {
            Some(thread) => {
                thread.pending |= 1 << (signal - 1);
                true
            }
            None => false,
        }
    }

    /// Queues `signal` for the calling thread, like libc `raise`.
    ///
    /// An invalid signal number is `EINVAL`; signal `0` is accepted and does
    /// nothing, like `kill`'s existence check.
    pub fn raise_signal(&mut self, signal: i32) -> Result<(), i32> {
        if !(0..=NSIGNALS as i32).contains(&signal) {
            return Err(errno::EINVAL);
        }
        let tid = self.current_tid();
        self.queue_thread_signal(tid, signal);
        Ok(())
    }

    /// Removes and returns the lowest pending signal in `mask` for the
    /// calling thread.
    ///
    /// Thread-directed pending signals take priority over process-directed
    /// ones, matching Linux's `dequeue_signal`.
    pub(crate) fn take_pending_signal(&mut self, mask: u64) -> Option<i32> {
        let index = self.current;
        self.take_pending_signal_for(index, mask)
    }

    fn take_pending_signal_for(&mut self, index: usize, mask: u64) -> Option<i32> {
        let available = (self.signals.pending() | self.threads[index].pending) & mask;
        if available == 0 {
            return None;
        }
        let signal = available.trailing_zeros() as i32 + 1;
        let bit = 1u64 << (signal - 1);
        if self.threads[index].pending & bit != 0 {
            self.threads[index].pending &= !bit;
        } else {
            self.signals.clear_pending(signal as u64);
        }
        Some(signal)
    }

    /// Completes blocked `rt_sigtimedwait` requests whose signal is pending
    /// or whose timeout has expired.
    ///
    /// A matching signal is consumed and its number becomes the syscall
    /// result, with a small zeroed `siginfo_t` written when requested.
    /// Expired waits return `EAGAIN`. Other blocked waits stay parked.
    pub(crate) fn try_complete_sigwaits(&mut self) {
        let now = Instant::now();
        let len = self.threads.len();
        for index in 0..len {
            if self.threads[index].exited {
                continue;
            }
            let Some(request) = self.threads[index].sigwait else {
                continue;
            };
            let result = if let Some(signal) = self.take_pending_signal_for(index, request.mask)
            {
                if request.siginfo_addr != 0 {
                    let mut info = [0u8; SIGINFO_SIZE];
                    info[0..4].copy_from_slice(&signal.to_le_bytes());
                    if self.memory.write(request.siginfo_addr, &info).is_ok() {
                        i64::from(signal)
                    } else {
                        -(errno::EFAULT) as i64
                    }
                } else {
                    i64::from(signal)
                }
            } else if request.deadline.is_some_and(|deadline| deadline <= now) {
                -(errno::EAGAIN) as i64
            } else {
                continue;
            };
            let thread = &mut self.threads[index];
            thread.sigwait = None;
            thread.blocked = false;
            thread.cpu.x[0] = result as u64;
        }
    }

    /// Delivers pending signals that are not blocked.
    ///
    /// At most one caught signal is delivered per call: it pushes a frame on
    /// the current thread's stack and redirects execution to the handler, so
    /// later signals are left for the handler's own syscall boundary (or for
    /// `rt_sigreturn`). Default actions exit the process; ignored signals are
    /// dropped and the next pending one is considered.
    pub fn deliver_pending_signals(&mut self) {
        for _ in 0..NSIGNALS {
            if self.exit_status.is_some() {
                return;
            }
            let Some(signal) = self.next_deliverable_signal() else {
                return;
            };
            self.clear_pending_signal(signal);
            let action = self.signals.action(signal as u64).unwrap_or_default();
            match action.handler {
                SIG_IGN => continue,
                SIG_DFL => {
                    if default_terminates(signal) {
                        self.request_signal_exit(signal);
                        return;
                    }
                    continue;
                }
                handler => {
                    if self.enter_handler(signal, handler, action).is_err() {
                        // No usable stack for the frame: Linux forces
                        // SIGSEGV when it cannot deliver.
                        self.request_exit(128 + 11);
                    }
                    return;
                }
            }
        }
    }

    /// Restores the state saved by the frame at the stack pointer.
    ///
    /// This is `rt_sigreturn`: the frame was pushed by
    /// [`Process::deliver_pending_signals`] before the handler ran. A bad
    /// magic or an unreadable frame is `EINVAL`, never a panic.
    pub fn sigreturn(&mut self) -> Result<(), i32> {
        let index = self.current;
        let cpu = self.threads[index].cpu;
        let mut bytes = [0u8; SIGFRAME_SIZE as usize];
        self.memory
            .read(cpu.sp, &mut bytes)
            .map_err(|_| errno::EINVAL)?;
        if read_u64(&bytes, 0) != SIGFRAME_MAGIC {
            return Err(errno::EINVAL);
        }
        let mut restored = cpu;
        restored.nzcv = read_u64(&bytes, SIGFRAME_NZCV) as u32;
        restored.pc = read_u64(&bytes, SIGFRAME_PC);
        restored.sp = read_u64(&bytes, SIGFRAME_SP);
        for (register, slot) in restored.x.iter_mut().enumerate() {
            *slot = read_u64(&bytes, SIGFRAME_X + register * 8);
        }
        self.threads[index].cpu = restored;
        self.signals.set_mask(read_u64(&bytes, SIGFRAME_MASK));
        Ok(())
    }

    /// True when an unblocked pending signal is waiting for delivery.
    ///
    /// Interruptible waits use this to report `EINTR` instead of blocking
    /// while the signal is queued.
    pub fn has_pending_deliverable_signal(&self) -> bool {
        self.next_deliverable_signal().is_some()
    }

    /// Lowest pending signal the current thread may receive.
    fn next_deliverable_signal(&self) -> Option<i32> {
        let pending = self.signals.pending() | self.threads[self.current].pending;
        // SIGKILL and SIGSTOP can never be in the mask (rt_sigprocmask drops
        // them), so the plain mask check is enough.
        let deliverable = pending & !self.signals.mask();
        if deliverable == 0 {
            None
        } else {
            Some(deliverable.trailing_zeros() as i32 + 1)
        }
    }

    /// Removes `signal` from both pending sets.
    fn clear_pending_signal(&mut self, signal: i32) {
        let bit = 1u64 << (signal - 1);
        if self.signals.pending() & bit != 0 {
            self.signals.clear_pending(signal as u64);
        }
        self.threads[self.current].pending &= !bit;
    }

    /// Builds a signal frame and redirects the current thread to `handler`.
    fn enter_handler(
        &mut self,
        signal: i32,
        handler: u64,
        action: SignalAction,
    ) -> Result<(), ()> {
        let trampoline = self.ensure_trampoline()?;
        let index = self.current;
        let mut cpu = self.threads[index].cpu;
        let old_mask = self.signals.mask();
        let frame = cpu
            .sp
            .checked_sub(SIGFRAME_SIZE)
            .ok_or(())?
            & !0xF;
        let mut bytes = [0u8; SIGFRAME_SIZE as usize];
        write_u64(&mut bytes, 0, SIGFRAME_MAGIC);
        write_u64(&mut bytes, SIGFRAME_SIGNAL, signal as u64);
        write_u64(&mut bytes, SIGFRAME_MASK, old_mask);
        write_u64(&mut bytes, SIGFRAME_NZCV, u64::from(cpu.nzcv));
        write_u64(&mut bytes, SIGFRAME_PC, cpu.pc);
        write_u64(&mut bytes, SIGFRAME_SP, cpu.sp);
        for (register, value) in cpu.x.iter().enumerate() {
            write_u64(&mut bytes, SIGFRAME_X + register * 8, *value);
        }
        self.memory.write(frame, &bytes).map_err(|_| ())?;

        let mut mask = old_mask | action.mask;
        if action.flags & SA_NODEFER == 0 {
            mask |= 1 << (signal - 1);
        }
        let unblockable = (1u64 << 8) | (1u64 << 18); // SIGKILL, SIGSTOP
        self.signals.set_mask(mask & !unblockable);
        if action.flags & SA_RESETHAND != 0 {
            self.signals
                .set_action(signal as u64, SignalAction::default());
        }

        cpu.sp = frame;
        cpu.pc = handler;
        cpu.x[0] = signal as u64;
        cpu.x[30] = trampoline;
        self.threads[index].cpu = cpu;
        Ok(())
    }

    /// Address of the `rt_sigreturn` trampoline, mapping it on first use.
    ///
    /// The page is placed in free guest address space and is executable, so a
    /// handler can `ret` into `movz x8, #139; svc #0` without depending on
    /// libc's restorer.
    fn ensure_trampoline(&mut self) -> Result<u64, ()> {
        if let Some(address) = self.trampoline {
            return Ok(address);
        }
        let address = self
            .memory
            .find_free_range(MMAP_BASE, PAGE_SIZE)
            .map_err(|_| ())?;
        self.memory
            .map(address, PAGE_SIZE, Permissions::READ_WRITE_EXECUTE)
            .map_err(|_| ())?;
        let mut code = Vec::with_capacity(8);
        code.extend_from_slice(&TRAMPOLINE_MOV_X8.to_le_bytes());
        code.extend_from_slice(&TRAMPOLINE_SVC.to_le_bytes());
        self.memory.write(address, &code).map_err(|_| ())?;
        self.memory
            .protect(address, PAGE_SIZE, Permissions::READ_EXECUTE)
            .map_err(|_| ())?;
        self.trampoline = Some(address);
        Ok(address)
    }

    /// Marks the process exited with `code`, as `exit_group` does.
    pub fn request_exit(&mut self, code: i32) {
        self.exit_status = Some(code & 0xFF);
        self.exit_signal = None;
        for thread in &mut self.threads {
            thread.exited = true;
            thread.blocked = false;
            thread.wait = None;
            thread.sigwait = None;
        }
        self.futex_waiters.clear();
    }

    /// Marks the process killed by `signal` with the same `128 + signal`
    /// status the runtime has always reported for terminating signals and
    /// faults.
    pub fn request_signal_exit(&mut self, signal: i32) {
        self.exit_status = Some(128 + signal);
        self.exit_signal = Some(signal);
        for thread in &mut self.threads {
            thread.exited = true;
            thread.blocked = false;
            thread.wait = None;
            thread.sigwait = None;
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
        self.threads[index].wait = None;
        self.threads[index].sigwait = None;
        self.futex_waiters.retain(|waiter| waiter.tid != tid);
        if let Some(address) = clear_child_tid {
            if self.memory.write_u32(address, 0).is_ok() {
                self.wake_futex(address, 1, None);
            }
        }
        if self.threads.iter().all(|thread| thread.exited) {
            self.exit_status = Some(code & 0xFF);
            self.exit_signal = None;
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

    /// Executes one instruction of the current runnable thread.
    ///
    /// Returns false when no thread can run. A fault exits the process and
    /// closes its descriptors. Exits are reported to the kernel process table
    /// once so orphans can be reparented and reaped.
    pub(crate) fn step_one<H: Host>(&mut self, kernel: &mut Kernel<H>) -> bool {
        if self.exit_status.is_some() {
            return false;
        }
        self.expire_futex_timeouts();
        let Some(index) = self.next_runnable() else {
            return false;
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
                let signal = err.signal();
                self.fault = Some(err);
                self.request_signal_exit(signal);
                // A crashed guest must not keep advisory locks alive.
                self.fds.close_all();
            }
        }
        if self.exit_status.is_some() && self.note_exit_once() {
            kernel.process_exited(self.pid());
        }
        true
    }

    /// Runs at most `budget` instructions.
    ///
    /// When every thread is parked the slice returns [`RunOutcome::Running`]
    /// immediately instead of spinning: a later slice expires futex timeouts
    /// or runs a woken thread. Processes in the kernel process table (forked
    /// children) share the instruction budget and run when this process is
    /// blocked in `wait4` or alongside it.
    pub fn run_slice<H: Host>(&mut self, budget: u64, kernel: &mut Kernel<H>) -> RunOutcome {
        if let Some(status) = self.exit_status {
            if self.note_exit_once() {
                kernel.process_exited(self.pid());
            }
            return RunOutcome::Exited(status);
        }
        let mut remaining = budget;
        while remaining > 0 {
            kernel.try_complete_wait(self);
            if kernel.poll_waiters > 0 || kernel.read_waiters > 0 {
                kernel.poll_check_countdown = kernel.poll_check_countdown.saturating_sub(1);
                if kernel.poll_check_countdown == 0 {
                    kernel.try_complete_poll_waits(self);
                    kernel.try_complete_read_waits(self);
                    kernel.try_complete_table_polls();
                    kernel.try_complete_table_reads();
                    if kernel.poll_waiters > 0 || kernel.read_waiters > 0 {
                        kernel.poll_check_countdown = 4096;
                    }
                }
            }
            self.try_complete_sigwaits();
            if self.has_runnable_thread() {
                if kernel.has_runnable_table() && kernel.table_turn {
                    let used = kernel.run_table_slice(1);
                    kernel.table_turn = false;
                    if used > 0 {
                        remaining = remaining.saturating_sub(used);
                        continue;
                    }
                }
                let table_runnable = kernel.has_runnable_table();
                let executed = self.step_one(kernel);
                kernel.table_turn = table_runnable;
                if executed {
                    remaining -= 1;
                }
                if let Some(status) = self.exit_status {
                    return RunOutcome::Exited(status);
                }
                if executed && remaining > 0 && kernel.has_runnable_table() {
                    let used = kernel.run_table_slice(1);
                    kernel.table_turn = false;
                    remaining = remaining.saturating_sub(used);
                }
                continue;
            }
            // Nothing in this process can run: expire futex deadlines, then
            // give the kernel's process table a chance to make progress.
            self.expire_futex_timeouts();
            if self.has_runnable_thread() {
                continue;
            }
            let used = kernel.run_table_slice(1);
            if used > 0 {
                kernel.table_turn = false;
                remaining = remaining.saturating_sub(used);
                continue;
            }
            if let Some(status) = self.exit_status {
                return RunOutcome::Exited(status);
            }
            if self.has_blocked_threads() || self.has_waiting_threads() {
                if kernel.poll_waiters > 0 || kernel.read_waiters > 0 {
                    kernel.poll_check_countdown = 0;
                }
                return RunOutcome::Running;
            }
            return RunOutcome::Exited(self.exit_status.unwrap_or(0));
        }
        RunOutcome::BudgetExhausted
    }

    fn next_runnable(&self) -> Option<usize> {
        let len = self.threads.len();
        (1..=len)
            .map(|offset| (self.current + offset) % len)
            .find(|index| !self.threads[*index].exited && !self.threads[*index].blocked)
    }
}

/// Processes created by the kernel on behalf of guest `clone` calls.
///
/// The root process passed to [`Process::run_slice`] lives outside the table.
/// Children stay here while they run and remain as zombies until `wait4`
/// reaps them or their parent exits.
#[derive(Debug, Default)]
pub struct ProcessTable {
    entries: BTreeMap<Pid, Process>,
}

impl ProcessTable {
    /// Creates an empty process table.
    pub fn new() -> Self {
        Self::default()
    }

    /// Looks up a process by pid.
    pub fn get(&self, pid: Pid) -> Option<&Process> {
        self.entries.get(&pid)
    }

    /// Looks up a process by pid, mutably.
    pub fn get_mut(&mut self, pid: Pid) -> Option<&mut Process> {
        self.entries.get_mut(&pid)
    }

    /// Whether a process with `pid` is in the table.
    pub fn contains_key(&self, pid: Pid) -> bool {
        self.entries.contains_key(&pid)
    }

    /// Inserts a process.
    pub fn insert(&mut self, pid: Pid, process: Process) {
        self.entries.insert(pid, process);
    }

    /// Removes and returns a process.
    pub fn remove(&mut self, pid: Pid) -> Option<Process> {
        self.entries.remove(&pid)
    }

    /// Number of processes in the table, zombies included.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the table is empty.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Iterates over processes in pid order.
    pub fn iter(&self) -> impl Iterator<Item = (Pid, &Process)> {
        self.entries.iter().map(|(pid, process)| (*pid, process))
    }
}

/// True when the default disposition of `signal` ends the process.
///
/// Stop/continue signals are ignored because the runtime does not model
/// stopped threads, and Linux's default-ignore signals stay ignored.
fn default_terminates(signal: i32) -> bool {
    !matches!(
        signal,
        // SIGCHLD, SIGCONT, SIGURG, SIGWINCH.
        17 | 18 | 23 | 28
        // SIGSTOP, SIGTSTP, SIGTTIN, SIGTTOU.
        | 19 | 20 | 21 | 22
    )
}

fn write_u64(buffer: &mut [u8], offset: usize, value: u64) {
    buffer[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

fn read_u64(buffer: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(buffer[offset..offset + 8].try_into().expect("8 bytes"))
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
    fn runnable_threads_take_turns() {
        let temp = TempDir::new("process-threads");
        let root = temp.path().join("root");
        std::fs::create_dir_all(&root).unwrap();
        let mut kernel = Kernel::new(Vfs::new(&root).unwrap(), HeadlessHost::new());
        let mut process = empty_process();
        process
            .memory
            .map(0x1000, 2 * crate::memory::PAGE_SIZE, Permissions::READ_WRITE_EXECUTE)
            .unwrap();
        // add x0, x0, #1 ; b .-4 at both thread entry points.
        process.memory.write_u32(0x1000, 0x9100_0400).unwrap();
        process.memory.write_u32(0x1004, 0x17FF_FFFF).unwrap();
        process.memory.write_u32(0x2000, 0x9100_0400).unwrap();
        process.memory.write_u32(0x2004, 0x17FF_FFFF).unwrap();
        process.current_thread_mut().cpu.pc = 0x1000;
        process.spawn_thread(CpuState::new(0x2000, 0x8000), None);
        for _ in 0..8 {
            assert!(process.step_one(&mut kernel));
        }
        assert_eq!(process.threads()[0].cpu.x[0], 2);
        assert_eq!(process.threads()[1].cpu.x[0], 2);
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
    fn fork_child_deep_copies_memory_and_inherits_descriptors() {
        let mut parent = empty_process();
        parent
            .memory
            .map(0x1000, crate::memory::PAGE_SIZE, Permissions::READ_WRITE)
            .unwrap();
        parent.memory.write_u32(0x1000, 0x1234_5678).unwrap();
        let fd = parent.fds.insert(FileDescriptor::Stdin).unwrap();
        parent.fds.set_flags(fd, FD_CLOEXEC).unwrap();

        let child = parent.fork_child(1000, parent.pid());
        assert_eq!(child.pid(), 1000);
        assert_eq!(child.ppid(), parent.pid());
        assert_eq!(child.threads().len(), 1);
        assert_eq!(child.current_thread().cpu.x[0], 0);
        assert_eq!(child.memory.read_u32(0x1000).unwrap(), 0x1234_5678);
        assert_eq!(child.fds.flags(fd), Ok(FD_CLOEXEC));

        // Writes in either address space are private after fork.
        parent.memory.write_u32(0x1000, 0xAAAA_BBBB).unwrap();
        assert_eq!(child.memory.read_u32(0x1000).unwrap(), 0x1234_5678);
        assert_eq!(parent.memory.read_u32(0x1000).unwrap(), 0xAAAA_BBBB);
        parent.fds.close(fd);
        assert!(child.fds.get(fd).is_some());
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
