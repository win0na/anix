//! Process, thread, futex and time syscalls: `clone`, `execve`, `wait4`,
//! `gettid`, `futex`, `sched_yield`, `nanosleep` and `clock_nanosleep`.
//!
//! `clone` supports both thread creation (`CLONE_THREAD | CLONE_VM`) and
//! process creation (no `CLONE_VM`, exit signal zero or `SIGCHLD`, which is
//! how aarch64 Linux implements `fork`; aarch64 has no separate `fork` or
//! `vfork` syscall numbers). A process child gets a deep copy of the address
//! space and inherits descriptors, cwd, umask and signal dispositions. A
//! `vfork`-style `clone(CLONE_VM | CLONE_VFORK | SIGCHLD)` is rejected with
//! `EINVAL` rather than sharing an address space between two processes.
//! `CLONE_SETTLS` sets the child thread's `tpidr_el0` from clone's `tls`
//! argument.
//!
//! `execve` loads a static aarch64 ELF64 image (or follows a `#!` script to
//! its interpreter) into the current process, replacing its address space,
//! initial stack, entry point and heap while preserving pid, open descriptors
//! other than `FD_CLOEXEC`, cwd and umask. Dynamic executables with
//! `PT_INTERP` are rejected with `ENOEXEC` because the dynamic linker is not
//! implemented. Failure leaves the old image untouched.
//!
//! `wait4` reaps zombie children, writes the Linux wait status and blocks the
//! calling thread when matching children exist but none has exited yet.
//! `WNOHANG` returns zero instead of blocking.
//!
//! `futex` supports `WAIT`, `WAKE`, `WAIT_BITSET` and `WAKE_BITSET` against
//! in-process waiters, with timeouts decoded from the guest timespec. Sleeping
//! syscalls complete immediately: the runtime has no wall-clock suspension
//! primitive, so `nanosleep`/`clock_nanosleep` validate their arguments, zero
//! the remainder and return success.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::host::Host;
use crate::loader::{self, LoadError, DEFAULT_STACK_SIZE, DEFAULT_STACK_TOP};
use crate::memory::{AddressSpace, Permissions, PAGE_SIZE};
use crate::process::{BrkRegion, Pid, Process, WaitRequest};
use crate::runner::DEFAULT_HEAP_SIZE;

use super::{bytes_to_path, errno, io_errno, read_path, Kernel, CLOCK_MONOTONIC, CLOCK_REALTIME};

/// `FUTEX_WAIT`.
pub const FUTEX_WAIT: i32 = 0;
/// `FUTEX_WAKE`.
pub const FUTEX_WAKE: i32 = 1;
/// `FUTEX_WAIT_BITSET`.
pub const FUTEX_WAIT_BITSET: i32 = 9;
/// `FUTEX_WAKE_BITSET`.
pub const FUTEX_WAKE_BITSET: i32 = 10;
/// `FUTEX_PRIVATE_FLAG`: accepted and ignored, there is one address space.
pub const FUTEX_PRIVATE_FLAG: i32 = 128;
/// `FUTEX_CLOCK_REALTIME`: the `WAIT_BITSET` timeout is absolute realtime.
pub const FUTEX_CLOCK_REALTIME: i32 = 256;

/// `CLONE_VM`: share the address space.
pub const CLONE_VM: u64 = 0x0000_0100;
/// `CLONE_FS`: share filesystem information.
pub const CLONE_FS: u64 = 0x0000_0200;
/// `CLONE_FILES`: share the descriptor table.
pub const CLONE_FILES: u64 = 0x0000_0400;
/// `CLONE_SIGHAND`: share signal handlers.
pub const CLONE_SIGHAND: u64 = 0x0000_0800;
/// `CLONE_THREAD`: place the child in the parent's thread group.
pub const CLONE_THREAD: u64 = 0x0001_0000;
/// `CLONE_SYSVSEM`: share System V semaphore undo state.
pub const CLONE_SYSVSEM: u64 = 0x0004_0000;
/// `CLONE_SETTLS`: set the child thread pointer from clone's `tls` argument.
pub const CLONE_SETTLS: u64 = 0x0008_0000;
/// `CLONE_PARENT_SETTID`: store the child tid at the parent pointer.
pub const CLONE_PARENT_SETTID: u64 = 0x0010_0000;
/// `CLONE_CHILD_CLEARTID`: clear and futex-wake the child pointer on exit.
pub const CLONE_CHILD_CLEARTID: u64 = 0x0020_0000;
/// `CLONE_CHILD_SETTID`: store the child tid at the child pointer.
pub const CLONE_CHILD_SETTID: u64 = 0x0100_0000;
/// `CLONE_DETACHED`: ignored by Linux since 2.6.2, but still set by glibc's
/// `pthread_create` on some arches.
pub const CLONE_DETACHED: u64 = 0x0040_0000;

/// `SIGCHLD`, the exit signal `fork` passes in clone's low byte.
pub const SIGCHLD: i32 = 17;
/// `WNOHANG` for `wait4`.
pub const WNOHANG: i32 = 1;

/// Size of a guest `struct rusage` on aarch64.
const RUSAGE_SIZE: u64 = 160;
/// Longest single argv/envp string accepted by `execve`.
const MAX_EXEC_STRING: usize = 128 * 1024;
/// Largest total argv/envp string bytes accepted by `execve`.
const MAX_EXEC_TOTAL: usize = 1024 * 1024;
/// Most argv/envp entries accepted by `execve`.
const MAX_EXEC_ARGS: usize = 16 * 1024;
/// Maximum `#!` interpreter nesting before `ELOOP`.
const MAX_INTERP_DEPTH: usize = 4;

/// `TIMER_ABSTIME` for `clock_nanosleep`.
pub const TIMER_ABSTIME: i32 = 1;

const CLONE_SUPPORTED: u64 = CLONE_VM
    | CLONE_FS
    | CLONE_FILES
    | CLONE_SIGHAND
    | CLONE_THREAD
    | CLONE_SYSVSEM
    | CLONE_SETTLS
    | CLONE_PARENT_SETTID
    | CLONE_CHILD_SETTID
    | CLONE_CHILD_CLEARTID
    | CLONE_DETACHED;

/// Flags accepted for process-creating clone (no `CLONE_VM`/`CLONE_THREAD`).
const PROCESS_CLONE_SUPPORTED: u64 =
    CLONE_PARENT_SETTID | CLONE_CHILD_SETTID | CLONE_CHILD_CLEARTID | CLONE_DETACHED;

impl<H: Host> Kernel<H> {
    /// `clone(flags, stack, parent_tid, tls, child_tid)`.
    ///
    /// With `CLONE_VM | CLONE_THREAD | CLONE_SIGHAND` this creates a thread
    /// sharing the process. Without `CLONE_VM` or `CLONE_THREAD` it creates a
    /// child process with a copied address space, the aarch64 implementation
    /// of `fork`: the exit signal must be zero or `SIGCHLD`, the child resumes
    /// after the `svc` with `x0 = 0`, and the parent receives the child's pid.
    /// A zero `stack` keeps the parent's stack pointer. `CLONE_SETTLS` sets
    /// the child's `tpidr_el0` to `tls`.
    pub(super) fn sys_clone(
        &mut self,
        process: &mut Process,
        flags: u64,
        stack: u64,
        parent_tid: u64,
        tls: u64,
        child_tid: u64,
    ) -> i64 {
        let exit_signal = (flags & 0xFF) as i32;
        let clone_flags = flags & !0xFF;

        if clone_flags & (CLONE_VM | CLONE_THREAD) != 0 {
            // Thread creation: the low byte must be zero and the shared
            // pieces Linux requires must all be present.
            if exit_signal != 0 {
                return -(errno::EINVAL) as i64;
            }
            if clone_flags & !CLONE_SUPPORTED != 0 {
                return -(errno::EINVAL) as i64;
            }
            if clone_flags & CLONE_VM == 0 || clone_flags & CLONE_THREAD == 0 {
                return -(errno::EINVAL) as i64;
            }
            if clone_flags & CLONE_SIGHAND == 0 {
                // Linux requires CLONE_SIGHAND together with CLONE_THREAD.
                return -(errno::EINVAL) as i64;
            }
            if clone_flags & CLONE_PARENT_SETTID != 0
                && process
                    .memory
                    .check_access(parent_tid, 4, Permissions::WRITE)
                    .is_err()
            {
                return -(errno::EFAULT) as i64;
            }
            if clone_flags & (CLONE_CHILD_SETTID | CLONE_CHILD_CLEARTID) != 0
                && process
                    .memory
                    .check_access(child_tid, 4, Permissions::WRITE)
                    .is_err()
            {
                return -(errno::EFAULT) as i64;
            }

            // The child resumes after the `svc` with x0 = 0 and the requested
            // stack; everything else is inherited from the parent, except
            // `tpidr_el0` when `CLONE_SETTLS` gives the child its own TLS.
            let mut cpu = process.current_thread().cpu;
            cpu.x[0] = 0;
            if stack != 0 {
                cpu.sp = stack;
            }
            if clone_flags & CLONE_SETTLS != 0 {
                cpu.tpidr_el0 = tls;
            }
            let clear_child_tid = (clone_flags & CLONE_CHILD_CLEARTID != 0).then_some(child_tid);
            let tid = process.spawn_thread(cpu, clear_child_tid);
            if clone_flags & CLONE_PARENT_SETTID != 0 {
                let _ = process.memory.write_u32(parent_tid, tid);
            }
            if clone_flags & CLONE_CHILD_SETTID != 0 {
                let _ = process.memory.write_u32(child_tid, tid);
            }
            return tid as i64;
        }

        // Process creation. aarch64 has no separate fork/vfork syscall
        // numbers; glibc and musl issue clone(SIGCHLD, 0, ...) here.
        if exit_signal != 0 && exit_signal != SIGCHLD {
            return -(errno::EINVAL) as i64;
        }
        if clone_flags & !PROCESS_CLONE_SUPPORTED != 0 {
            return -(errno::EINVAL) as i64;
        }
        if clone_flags & CLONE_PARENT_SETTID != 0
            && process
                .memory
                .check_access(parent_tid, 4, Permissions::WRITE)
                .is_err()
        {
            return -(errno::EFAULT) as i64;
        }
        if clone_flags & (CLONE_CHILD_SETTID | CLONE_CHILD_CLEARTID) != 0
            && process
                .memory
                .check_access(child_tid, 4, Permissions::WRITE)
                .is_err()
        {
            return -(errno::EFAULT) as i64;
        }

        let Some(pid) = self.allocate_pid(process.pid()) else {
            return -(errno::EAGAIN) as i64;
        };
        let mut child = process.fork_child(pid, process.pid());
        if stack != 0 {
            child.current_thread_mut().cpu.sp = stack;
        }
        if clone_flags & CLONE_CHILD_CLEARTID != 0 {
            child.set_main_thread_clear_child_tid(child_tid);
        }
        if clone_flags & CLONE_PARENT_SETTID != 0 {
            let _ = process.memory.write_u32(parent_tid, pid);
        }
        if clone_flags & CLONE_CHILD_SETTID != 0 {
            let _ = child.memory.write_u32(child_tid, pid);
        }
        self.processes.insert(pid, child);
        pid as i64
    }

    /// Allocates a fresh process identifier starting at 1000, skipping pids
    /// already in the table or currently running root processes.
    fn allocate_pid(&mut self, exclude: Pid) -> Option<Pid> {
        let start = self.next_pid.max(1000);
        let mut candidate = start;
        loop {
            if candidate != exclude
                && !self.processes.contains_key(candidate)
                && !self.active_externals.contains(&candidate)
            {
                self.next_pid = if candidate == u32::MAX {
                    1000
                } else {
                    candidate + 1
                };
                return Some(candidate);
            }
            candidate = if candidate == u32::MAX {
                1000
            } else {
                candidate + 1
            };
            if candidate == start {
                return None;
            }
        }
    }

    /// `gettid`: the current thread's id.
    pub(super) fn sys_gettid(&mut self, process: &mut Process) -> i64 {
        process.current_tid() as i64
    }

    /// `futex(uaddr, op, val, timeout, uaddr2, val3)`.
    pub(super) fn sys_futex(
        &mut self,
        process: &mut Process,
        uaddr: u64,
        op: i32,
        val: u32,
        timeout: u64,
        _uaddr2: u64,
        val3: u32,
    ) -> i64 {
        if uaddr % 4 != 0 {
            return -(errno::EINVAL) as i64;
        }
        let command = op & !(FUTEX_PRIVATE_FLAG | FUTEX_CLOCK_REALTIME);
        let realtime = op & FUTEX_CLOCK_REALTIME != 0;
        match command {
            FUTEX_WAIT => {
                let word = match process.memory.read_u32(uaddr) {
                    Ok(word) => word,
                    Err(_) => return -(errno::EFAULT) as i64,
                };
                if word != val {
                    return -(errno::EAGAIN) as i64;
                }
                let deadline = match self.futex_deadline(process, timeout, false, false) {
                    Ok(deadline) => deadline,
                    Err(errno) => return -(errno) as i64,
                };
                if deadline.is_some_and(|deadline| deadline <= Instant::now()) {
                    return -(errno::ETIMEDOUT) as i64;
                }
                process.block_current(uaddr, u32::MAX, deadline);
                0
            }
            FUTEX_WAIT_BITSET => {
                if val3 == 0 {
                    return -(errno::EINVAL) as i64;
                }
                let word = match process.memory.read_u32(uaddr) {
                    Ok(word) => word,
                    Err(_) => return -(errno::EFAULT) as i64,
                };
                if word & val3 != val & val3 {
                    return -(errno::EAGAIN) as i64;
                }
                let deadline = match self.futex_deadline(process, timeout, true, realtime) {
                    Ok(deadline) => deadline,
                    Err(errno) => return -(errno) as i64,
                };
                if deadline.is_some_and(|deadline| deadline <= Instant::now()) {
                    return -(errno::ETIMEDOUT) as i64;
                }
                process.block_current(uaddr, val3, deadline);
                0
            }
            FUTEX_WAKE => process.wake_futex(uaddr, val as usize, None) as i64,
            FUTEX_WAKE_BITSET => {
                if val3 == 0 {
                    return -(errno::EINVAL) as i64;
                }
                process.wake_futex(uaddr, val as usize, Some(val3)) as i64
            }
            _ => -(errno::ENOSYS) as i64,
        }
    }

    /// Decodes a futex timeout into an [`Instant`] deadline.
    ///
    /// A null pointer means no timeout. `WAIT` timeouts are relative;
    /// `WAIT_BITSET` timeouts are absolute against the monotonic clock, or
    /// against realtime when `FUTEX_CLOCK_REALTIME` was set.
    fn futex_deadline(
        &self,
        process: &Process,
        timeout: u64,
        absolute: bool,
        realtime: bool,
    ) -> Result<Option<Instant>, i32> {
        if timeout == 0 {
            return Ok(None);
        }
        let (seconds, nanos) = read_timespec(process, timeout)?;
        let requested = Duration::new(seconds as u64, nanos as u32);
        if !absolute {
            return Ok(Some(Instant::now() + requested));
        }
        if realtime {
            let target = UNIX_EPOCH + requested;
            let now = SystemTime::now();
            if target <= now {
                return Ok(Some(Instant::now()));
            }
            return Ok(Some(
                Instant::now() + target.duration_since(now).unwrap_or_default(),
            ));
        }
        // Monotonic absolute: convert through the kernel's boot instant.
        let now = self.boot.elapsed();
        if requested <= now {
            return Ok(Some(Instant::now()));
        }
        Ok(Some(Instant::now() + (requested - now)))
    }

    /// `wait4(pid, status, options, rusage)`.
    ///
    /// Reaps a zombie matching the pid selector immediately. If matching
    /// children exist but none has exited, `WNOHANG` returns zero and
    /// otherwise the calling thread parks until a child exits; completion
    /// writes the status and returns the child pid. No matching children is
    /// `ECHILD` without touching either pointer. Threads are not waitable.
    pub(super) fn sys_wait4(
        &mut self,
        process: &mut Process,
        pid: i32,
        status: u64,
        options: i32,
        rusage: u64,
    ) -> i64 {
        let wait = WaitRequest {
            pid,
            options,
            status_addr: status,
            rusage_addr: rusage,
        };
        if let Some((child_pid, code)) =
            self.reap_matching_zombie(process.pid(), process.pgid(), pid)
        {
            return match write_wait_result(process, &wait, code) {
                Ok(()) => child_pid as i64,
                Err(err) => -(err as i64),
            };
        }
        if !self.has_matching_child(process.pid(), process.pgid(), pid) {
            return -(errno::ECHILD) as i64;
        }
        if options & WNOHANG != 0 {
            return 0;
        }
        if status != 0 && process.memory.check_access(status, 4, Permissions::WRITE).is_err() {
            return -(errno::EFAULT) as i64;
        }
        if rusage != 0
            && process
                .memory
                .check_access(rusage, RUSAGE_SIZE, Permissions::WRITE)
                .is_err()
        {
            return -(errno::EFAULT) as i64;
        }
        let thread = process.current_thread_mut();
        thread.wait = Some(wait);
        thread.blocked = true;
        0
    }

    /// Completes every blocked `wait4` whose child has now exited.
    pub(crate) fn try_complete_wait(&mut self, process: &mut Process) {
        let thread_count = process.threads().len();
        for index in 0..thread_count {
            let Some(wait) = process.threads()[index].wait else {
                continue;
            };
            let Some((child_pid, code)) =
                self.reap_matching_zombie(process.pid(), process.pgid(), wait.pid)
            else {
                continue;
            };
            let result = match write_wait_result(process, &wait, code) {
                Ok(()) => child_pid as i64,
                Err(err) => -(err as i64),
            };
            let thread = &mut process.threads_mut()[index];
            thread.wait = None;
            thread.blocked = false;
            thread.cpu.x[0] = result as u64;
        }
    }

    /// Removes and returns the status of a zombie child matching `selector`.
    fn reap_matching_zombie(
        &mut self,
        parent_pid: Pid,
        parent_pgid: Pid,
        selector: i32,
    ) -> Option<(Pid, i32)> {
        let pid = self.processes.iter().find_map(|(pid, child)| {
            (child.ppid() == parent_pid
                && child.is_exited()
                && child_matches_selector(child, parent_pgid, selector))
            .then_some(pid)
        })?;
        let child = self.processes.remove(pid)?;
        self.vfs.remove_proc(pid);
        Some((pid, child.wait_status()))
    }

    /// Whether this process has a child matching `selector`, alive or zombie.
    fn has_matching_child(&self, parent_pid: Pid, parent_pgid: Pid, selector: i32) -> bool {
        self.processes.iter().any(|(_, child)| {
            child.ppid() == parent_pid && child_matches_selector(child, parent_pgid, selector)
        })
    }

    /// Whether any process table entry can execute an instruction.
    pub(crate) fn has_runnable_table(&self) -> bool {
        self.processes.iter().any(|(_, process)| process.has_runnable_thread())
    }

    /// Runs up to `budget` instructions from runnable processes in the table.
    ///
    /// Returns the number of instructions executed. Exited processes stay in
    /// the table as zombies for a parent's `wait4`, unless they have no parent
    /// (ppid zero), in which case they are reaped automatically.
    pub(crate) fn run_table_slice(&mut self, budget: u64) -> u64 {
        let mut used = 0;
        while used < budget {
            self.complete_table_waits();
            let Some(pid) = self.next_runnable_table_pid() else {
                break;
            };
            let Some(mut process) = self.processes.remove(pid) else {
                break;
            };
            let executed = process.step_one(self);
            let exited = process.is_exited();
            let auto_reap = exited && process.ppid() == 0;
            if !auto_reap {
                self.processes.insert(pid, process);
            }
            if executed {
                used += 1;
            }
        }
        used
    }

    /// Completes blocked `wait4` requests of processes in the table.
    fn complete_table_waits(&mut self) {
        let pids: Vec<Pid> = self
            .processes
            .iter()
            .filter(|(_, process)| process.has_waiting_threads())
            .map(|(pid, _)| pid)
            .collect();
        for pid in pids {
            if let Some(mut process) = self.processes.remove(pid) {
                self.try_complete_wait(&mut process);
                self.processes.insert(pid, process);
            }
        }
    }

    /// Picks the next runnable process in pid order, round-robin.
    fn next_runnable_table_pid(&mut self) -> Option<Pid> {
        let pids: Vec<(Pid, bool)> = self
            .processes
            .iter()
            .map(|(pid, process)| (pid, process.has_runnable_thread()))
            .collect();
        if pids.is_empty() {
            return None;
        }
        let start = pids
            .iter()
            .position(|(pid, _)| *pid > self.schedule_cursor)
            .unwrap_or(0);
        for offset in 0..pids.len() {
            let (pid, runnable) = pids[(start + offset) % pids.len()];
            if runnable {
                self.schedule_cursor = pid;
                return Some(pid);
            }
        }
        None
    }

    /// Reparents or reaps the children of an exited process.
    ///
    /// Children are reparented to init (pid 1) when it exists, otherwise to
    /// ppid zero, and zombies with no parent left are removed immediately.
    pub(crate) fn process_exited(&mut self, pid: Pid) {
        self.active_externals.remove(&pid);
        let init_alive = self.active_externals.contains(&1)
            || self
                .processes
                .get(1)
                .is_some_and(|process| !process.is_exited());
        let reparent_to = if pid == 1 {
            0
        } else if init_alive {
            1
        } else {
            0
        };
        let children: Vec<Pid> = self
            .processes
            .iter()
            .filter(|(_, child)| child.ppid() == pid)
            .map(|(child_pid, _)| child_pid)
            .collect();
        for child_pid in children {
            let zombie = match self.processes.get_mut(child_pid) {
                Some(child) => {
                    child.set_ppid(reparent_to);
                    child.is_exited()
                }
                None => continue,
            };
            if reparent_to == 0 && zombie {
                self.processes.remove(child_pid);
                self.vfs.remove_proc(child_pid);
            }
        }
    }

    /// `execve(filename, argv, envp)`.
    ///
    /// Builds the replacement image, stack and heap completely before
    /// touching the current process, so every failure leaves the old image
    /// runnable. Supports static aarch64 ELF64 images and `#!` scripts;
    /// `PT_INTERP` executables are rejected as `ENOEXEC`.
    pub(super) fn sys_execve(
        &mut self,
        process: &mut Process,
        filename: u64,
        argv: u64,
        envp: u64,
    ) -> Result<(), i32> {
        let path = read_path(process, filename)?;
        let argv = read_string_vector(process, argv)?;
        let env = read_string_vector(process, envp)?;
        let prepared = self.prepare_exec(process, path, argv, env)?;
        process.replace_image(
            prepared.memory,
            prepared.entry,
            prepared.sp,
            prepared.brk,
            prepared.exe,
            prepared.argv,
            prepared.env,
        );
        Ok(())
    }

    /// Resolves an executable, follows `#!` scripts, and loads the final ELF
    /// into a fresh address space with its initial stack and heap.
    fn prepare_exec(
        &self,
        process: &Process,
        path: PathBuf,
        argv: Vec<Vec<u8>>,
        env: Vec<Vec<u8>>,
    ) -> Result<PreparedExec, i32> {
        let mut current_path = path;
        let mut current_path_bytes = path_bytes(&current_path);
        let mut current_argv = argv;
        for depth in 0..MAX_INTERP_DEPTH {
            let resolved = self
                .vfs
                .resolve(process.cwd(), &current_path)
                .map_err(|err| err.errno())?;
            if resolved.host.as_os_str().is_empty() {
                return Err(errno::EACCES);
            }
            let metadata = fs::metadata(&resolved.host).map_err(|err| io_errno(&err))?;
            if !metadata.is_file() || !host_executable(&metadata) {
                return Err(errno::EACCES);
            }
            let image = fs::read(&resolved.host).map_err(|err| io_errno(&err))?;
            if let Some(script) = parse_shebang(&image)? {
                if depth + 1 >= MAX_INTERP_DEPTH {
                    return Err(errno::ELOOP);
                }
                let mut next_argv = Vec::with_capacity(current_argv.len() + 3);
                next_argv.push(script.interpreter_bytes.clone());
                if let Some(arg) = script.arg {
                    next_argv.push(arg);
                }
                next_argv.push(current_path_bytes);
                next_argv.extend(current_argv.iter().skip(1).cloned());
                current_path = script.interpreter;
                current_path_bytes = script.interpreter_bytes;
                current_argv = next_argv;
                continue;
            }

            let mut memory = AddressSpace::new();
            let loaded = loader::load(&image, &mut memory, crate::runner::DEFAULT_LOAD_BIAS)
                .map_err(load_errno)?;
            let sp = loader::build_initial_stack(
                &mut memory,
                DEFAULT_STACK_TOP,
                DEFAULT_STACK_SIZE,
                &current_argv,
                &env,
                &loaded.auxv(),
            )
            .map_err(load_errno)?;
            let heap_base = loaded
                .end
                .checked_add(PAGE_SIZE - 1)
                .map(|end| end & !(PAGE_SIZE - 1))
                .ok_or(errno::ENOMEM)?;
            memory
                .map(heap_base, DEFAULT_HEAP_SIZE, Permissions::READ_WRITE)
                .map_err(|_| errno::ENOMEM)?;
            let heap_limit = heap_base
                .checked_add(DEFAULT_HEAP_SIZE)
                .ok_or(errno::ENOMEM)?;
            let brk = Some(BrkRegion {
                base: heap_base,
                current: heap_base,
                limit: heap_limit,
            });
            return Ok(PreparedExec {
                memory,
                entry: loaded.entry,
                sp,
                brk,
                exe: resolved.guest.clone(),
                argv: current_argv,
                env,
            });
        }
        Err(errno::ELOOP)
    }

    /// `sched_yield`: the run loop already round-robins threads.
    pub(super) fn sys_sched_yield(&mut self, _process: &mut Process) -> i64 {
        0
    }

    /// `nanosleep(request, remaining)`.
    ///
    /// The runtime cannot suspend a guest thread, so the call validates the
    /// timespec, zeroes `remaining` and returns as if the sleep completed.
    pub(super) fn sys_nanosleep(
        &mut self,
        process: &mut Process,
        request: u64,
        remaining: u64,
    ) -> i64 {
        if request == 0 {
            return -(errno::EFAULT) as i64;
        }
        if let Err(errno) = read_timespec(process, request) {
            return -(errno) as i64;
        }
        if remaining != 0 && process.memory.write(remaining, &[0u8; 16]).is_err() {
            return -(errno::EFAULT) as i64;
        }
        0
    }

    /// `clock_nanosleep(clockid, flags, request, remaining)`.
    ///
    /// Like [`Kernel::sys_nanosleep`], it validates and returns success
    /// without sleeping. With `TIMER_ABSTIME`, `remaining` is not written,
    /// matching Linux.
    pub(super) fn sys_clock_nanosleep(
        &mut self,
        process: &mut Process,
        clock: i32,
        flags: i32,
        request: u64,
        remaining: u64,
    ) -> i64 {
        if clock != CLOCK_REALTIME && clock != CLOCK_MONOTONIC {
            return -(errno::EINVAL) as i64;
        }
        if flags & !TIMER_ABSTIME != 0 {
            return -(errno::EINVAL) as i64;
        }
        if request == 0 {
            return -(errno::EFAULT) as i64;
        }
        if let Err(errno) = read_timespec(process, request) {
            return -(errno) as i64;
        }
        if flags & TIMER_ABSTIME == 0
            && remaining != 0
            && process.memory.write(remaining, &[0u8; 16]).is_err()
        {
            return -(errno::EFAULT) as i64;
        }
        0
    }
}

/// A validated replacement image ready to install with `execve`.
struct PreparedExec {
    memory: AddressSpace,
    entry: u64,
    sp: u64,
    brk: Option<BrkRegion>,
    exe: PathBuf,
    argv: Vec<Vec<u8>>,
    env: Vec<Vec<u8>>,
}

/// Parsed `#!` interpreter line.
struct ScriptInterpreter {
    interpreter: PathBuf,
    interpreter_bytes: Vec<u8>,
    arg: Option<Vec<u8>>,
}

fn child_matches_selector(child: &Process, parent_pgid: Pid, selector: i32) -> bool {
    match selector {
        0 => child.pgid() == parent_pgid,
        -1 => true,
        pid if pid > 0 => child.pid() == pid as Pid,
        pid => child.pgid() == pid.unsigned_abs(),
    }
}

fn write_wait_result(process: &mut Process, wait: &WaitRequest, code: i32) -> Result<(), i32> {
    if wait.status_addr != 0 {
        process
            .memory
            .write_u32(wait.status_addr, code as u32)
            .map_err(|_| errno::EFAULT)?;
    }
    if wait.rusage_addr != 0 {
        let zeros = [0u8; RUSAGE_SIZE as usize];
        process
            .memory
            .write(wait.rusage_addr, &zeros)
            .map_err(|_| errno::EFAULT)?;
    }
    Ok(())
}

/// Reads a NUL-terminated guest `argv`/`envp` vector.
fn read_string_vector(process: &Process, addr: u64) -> Result<Vec<Vec<u8>>, i32> {
    if addr == 0 {
        return Ok(Vec::new());
    }
    let mut strings = Vec::new();
    let mut total = 0usize;
    let mut cursor = addr;
    loop {
        let pointer = process.memory.read_u64(cursor).map_err(|_| errno::EFAULT)?;
        cursor = cursor.checked_add(8).ok_or(errno::EFAULT)?;
        if pointer == 0 {
            break;
        }
        if strings.len() >= MAX_EXEC_ARGS {
            return Err(errno::E2BIG);
        }
        let string = process
            .memory
            .read_c_string(pointer, MAX_EXEC_STRING)
            .map_err(|_| errno::EFAULT)?;
        total = total.saturating_add(string.len() + 1);
        if total > MAX_EXEC_TOTAL {
            return Err(errno::E2BIG);
        }
        strings.push(string);
    }
    Ok(strings)
}

fn parse_shebang(image: &[u8]) -> Result<Option<ScriptInterpreter>, i32> {
    if !image.starts_with(b"#!") {
        return Ok(None);
    }
    let limit = image.len().min(256);
    let rest = &image[2..limit];
    let line_end = rest
        .iter()
        .position(|byte| *byte == b'\n')
        .unwrap_or(rest.len());
    let line = &rest[..line_end];
    let mut position = 0;
    while position < line.len() && matches!(line[position], b' ' | b'\t') {
        position += 1;
    }
    let start = position;
    while position < line.len() && !matches!(line[position], b' ' | b'\t') {
        position += 1;
    }
    if start == position {
        return Err(errno::ENOEXEC);
    }
    let interpreter_bytes = line[start..position].to_vec();
    while position < line.len() && matches!(line[position], b' ' | b'\t') {
        position += 1;
    }
    let mut arg_end = line.len();
    while arg_end > position && matches!(line[arg_end - 1], b' ' | b'\t' | b'\r') {
        arg_end -= 1;
    }
    let arg = (position < arg_end).then(|| line[position..arg_end].to_vec());
    Ok(Some(ScriptInterpreter {
        interpreter: bytes_to_path(&interpreter_bytes),
        interpreter_bytes,
        arg,
    }))
}

fn load_errno(err: LoadError) -> i32 {
    match err {
        LoadError::Memory(_) => errno::ENOMEM,
        LoadError::StackTooSmall { .. } => errno::E2BIG,
        LoadError::DynamicExecutable { .. } => errno::ENOEXEC,
        LoadError::Truncated { .. }
        | LoadError::BadMagic
        | LoadError::NotElf64
        | LoadError::NotLittleEndian
        | LoadError::UnsupportedMachine(_)
        | LoadError::UnsupportedType(_)
        | LoadError::BadProgramHeader { .. }
        | LoadError::SegmentOutsideImage { .. } => errno::ENOEXEC,
    }
}

fn host_executable(metadata: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        true
    }
}

fn path_bytes(path: &Path) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        path.to_string_lossy().into_owned().into_bytes()
    }
}

/// Reads and validates a guest `timespec`.
pub(super) fn read_timespec(process: &Process, addr: u64) -> Result<(i64, i64), i32> {
    let mut bytes = [0u8; 16];
    process
        .memory
        .read(addr, &mut bytes)
        .map_err(|_| errno::EFAULT)?;
    let seconds = i64::from_le_bytes(bytes[..8].try_into().expect("8 bytes"));
    let nanos = i64::from_le_bytes(bytes[8..].try_into().expect("8 bytes"));
    if seconds < 0 || !(0..1_000_000_000).contains(&nanos) {
        return Err(errno::EINVAL);
    }
    Ok((seconds, nanos))
}

#[cfg(test)]
mod tests {
    use super::super::nr;
    use super::super::test_support::{call, setup, write_path, SCRATCH};
    use super::*;
    use crate::process::{FileDescriptor, RunOutcome, FD_CLOEXEC, SIG_DFL};
    use crate::test_image::{elf_with_interp, tiny_elf, ET_EXEC};
    use std::fs;
    use std::path::Path;

    fn set_mode(path: &Path, mode: u32) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        #[cfg(not(unix))]
        {
            let _ = (path, mode);
        }
    }

    fn words_bytes(words: &[u32], data: &[u8]) -> Vec<u8> {
        let mut bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        bytes.extend_from_slice(data);
        bytes
    }

    fn child_write_exit_code(status: u32) -> Vec<u8> {
        let mov_status = 0xD280_0000 | ((status & 0xFFFF) << 5); // movz x0, #status
        words_bytes(
            &[
                0xD280_0020, // movz x0, #1 (stdout)
                0x1000_00E1, // adr x1, msg
                0xD280_0062, // movz x2, #3
                0xD280_0808, // movz x8, #64 (write)
                0xD400_0001, // svc
                mov_status,
                0xD280_0BA8, // movz x8, #93 (exit)
                0xD400_0001, // svc
            ],
            b"ok\n",
        )
    }

    fn exit_code_only(status: u32) -> Vec<u8> {
        let mov_status = 0xD280_0000 | ((status & 0xFFFF) << 5);
        words_bytes(
            &[
                mov_status,
                0xD280_0BA8, // movz x8, #93 (exit)
                0xD400_0001, // svc
            ],
            b"",
        )
    }

    fn clone_flags() -> u64 {
        CLONE_VM
            | CLONE_FS
            | CLONE_FILES
            | CLONE_SIGHAND
            | CLONE_THREAD
            | CLONE_SYSVSEM
            | CLONE_SETTLS
    }

    #[test]
    fn clone_creates_a_thread_sharing_memory() {
        let (_temp, mut kernel, mut process) = setup("clone");
        let flags = clone_flags() | CLONE_PARENT_SETTID | CLONE_CHILD_SETTID | CLONE_CHILD_CLEARTID;
        let tid = call(
            &mut kernel,
            &mut process,
            nr::CLONE,
            [flags, 0x9000, 0x1000, 0, 0x1004, 0],
        );
        assert!(tid > 0, "clone failed: {tid}");
        let tid = tid as u32;
        assert_eq!(process.threads().len(), 2);
        // The parent's tid pointer and the child's clear-tid pointer both hold
        // the new thread id.
        assert_eq!(process.memory.read_u32(0x1000).unwrap(), tid);
        assert_eq!(process.memory.read_u32(0x1004).unwrap(), tid);
        let child = process.threads().iter().find(|t| t.tid == tid).unwrap();
        assert_eq!(child.cpu.x[0], 0);
        assert_eq!(child.cpu.sp, 0x9000);
        assert_eq!(child.clear_child_tid, Some(0x1004));
    }

    #[test]
    fn clone_sets_child_thread_pointer_with_settls() {
        let (_temp, mut kernel, mut process) = setup("clone-tls");
        process.current_thread_mut().cpu.tpidr_el0 = 0x1111_2222_3333_4444;
        let tid = call(
            &mut kernel,
            &mut process,
            nr::CLONE,
            [clone_flags(), 0x9000, 0, 0x5555_6666_7777_8888, 0, 0],
        );
        assert!(tid > 0, "clone failed: {tid}");
        let child = process
            .threads()
            .iter()
            .find(|t| t.tid == tid as u32)
            .unwrap();
        assert_eq!(child.cpu.tpidr_el0, 0x5555_6666_7777_8888);
        // The parent's thread pointer is untouched.
        assert_eq!(
            process.threads()[0].cpu.tpidr_el0,
            0x1111_2222_3333_4444
        );

        // Without CLONE_SETTLS the child inherits the parent's pointer.
        let tid = call(
            &mut kernel,
            &mut process,
            nr::CLONE,
            [clone_flags() & !CLONE_SETTLS, 0x9000, 0, 0xAAAA, 0, 0],
        );
        assert!(tid > 0);
        let child = process
            .threads()
            .iter()
            .find(|t| t.tid == tid as u32)
            .unwrap();
        assert_eq!(
            child.cpu.tpidr_el0,
            0x1111_2222_3333_4444
        );
    }

    #[test]
    fn clone_ignores_detached_flag() {
        let (_temp, mut kernel, mut process) = setup("clone-detached");
        let flags = clone_flags() | CLONE_DETACHED;
        let tid = call(
            &mut kernel,
            &mut process,
            nr::CLONE,
            [flags, 0x9000, 0, 0, 0, 0],
        );
        assert!(tid > 0, "clone failed: {tid}");
        assert_eq!(process.threads().len(), 2);
        let tid = tid as u32;
        let child = process.threads().iter().find(|t| t.tid == tid).unwrap();
        assert_eq!(child.clear_child_tid, None);
        assert_eq!(child.cpu.sp, 0x9000);
    }

    #[test]
    fn clone_rejects_process_creation_and_bad_flags() {
        let (_temp, mut kernel, mut process) = setup("clone-invalid");
        // fork-like clone: no CLONE_THREAD.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::CLONE,
                [CLONE_VM | CLONE_SIGHAND, 0, 0, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        // Thread without shared signal handlers.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::CLONE,
                [CLONE_VM | CLONE_THREAD, 0, 0, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        // Exit signal in the low byte.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::CLONE,
                [clone_flags() | 17, 0, 0, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        // Unsupported namespace flag.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::CLONE,
                [clone_flags() | 0x0002_0000, 0, 0, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        assert_eq!(process.threads().len(), 1);
    }

    #[test]
    fn clone_validates_tid_pointers_before_creating_a_thread() {
        let (_temp, mut kernel, mut process) = setup("clone-efault");
        let flags = clone_flags() | CLONE_PARENT_SETTID;
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::CLONE,
                [flags, 0x9000, 0xDEAD_0000, 0, 0, 0]
            ),
            -(errno::EFAULT) as i64
        );
        assert_eq!(process.threads().len(), 1);
    }

    #[test]
    fn gettid_returns_the_current_thread() {
        let (_temp, mut kernel, mut process) = setup("gettid");
        let main = process.current_tid();
        assert_eq!(
            call(&mut kernel, &mut process, nr::GETTID, [0; 6]),
            main as i64
        );
    }

    #[test]
    fn futex_wait_wakes_and_reports_mismatch() {
        let (_temp, mut kernel, mut process) = setup("futex");
        process.memory.write_u32(0x1000, 1).unwrap();

        // Mismatched value: EAGAIN, nothing blocks.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FUTEX,
                [0x1000, FUTEX_WAIT as u64, 2, 0, 0, 0]
            ),
            -(errno::EAGAIN) as i64
        );
        assert!(!process.has_blocked_threads());

        // Matching value: the thread parks.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FUTEX,
                [0x1000, FUTEX_WAIT as u64, 1, 0, 0, 0]
            ),
            0
        );
        assert!(process.has_blocked_threads());
        assert_eq!(process.futex_waiters(), 1);

        // A plain wake unparks it.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FUTEX,
                [0x1000, FUTEX_WAKE as u64, 1, 0, 0, 0]
            ),
            1
        );
        assert!(!process.has_blocked_threads());
    }

    #[test]
    fn futex_timeout_is_decoded() {
        let (_temp, mut kernel, mut process) = setup("futex-timeout");
        process.memory.write_u32(0x1000, 1).unwrap();
        // A zero timespec is already expired.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FUTEX,
                [0x1000, FUTEX_WAIT as u64, 1, 0x1100, 0, 0]
            ),
            -(errno::ETIMEDOUT) as i64
        );
        // A malformed timespec is EINVAL.
        process
            .memory
            .write(0x1108, &500_0000_000i64.to_le_bytes())
            .unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FUTEX,
                [0x1000, FUTEX_WAIT as u64, 1, 0x1100, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        // WAIT_BITSET with an empty bitset is invalid.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FUTEX,
                [0x1000, FUTEX_WAIT_BITSET as u64, 1, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        // A bad futex address is EFAULT, an unaligned one EINVAL.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FUTEX,
                [0xDEAD_0000, FUTEX_WAIT as u64, 1, 0, 0, 0]
            ),
            -(errno::EFAULT) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FUTEX,
                [0x1001, FUTEX_WAIT as u64, 1, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
    }

    #[test]
    fn sleep_syscalls_validate_and_zero_the_remainder() {
        let (_temp, mut kernel, mut process) = setup("sleep");
        // 1s.
        let mut request = [0u8; 16];
        request[0..8].copy_from_slice(&1i64.to_le_bytes());
        process.memory.write(0x1000, &request).unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::NANOSLEEP,
                [0x1000, 0x1100, 0, 0, 0, 0]
            ),
            0
        );
        let mut remaining = [1u8; 16];
        process.memory.read(0x1100, &mut remaining).unwrap();
        assert_eq!(remaining, [0u8; 16]);

        // Invalid nanoseconds.
        process
            .memory
            .write(0x1008, &2_000_000_000i64.to_le_bytes())
            .unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::NANOSLEEP,
                [0x1000, 0, 0, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        // Bad request pointer.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::NANOSLEEP,
                [0xDEAD_0000, 0, 0, 0, 0, 0]
            ),
            -(errno::EFAULT) as i64
        );

        process.memory.write(0x1008, &0i64.to_le_bytes()).unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::CLOCK_NANOSLEEP,
                [CLOCK_MONOTONIC as u64, 0, 0x1000, 0x1100, 0, 0]
            ),
            0
        );
        // Unknown clock or flag.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::CLOCK_NANOSLEEP,
                [99, 0, 0x1000, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::CLOCK_NANOSLEEP,
                [CLOCK_MONOTONIC as u64, 2, 0x1000, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
    }

    #[test]
    fn wait4_has_no_children_to_report() {
        let (_temp, mut kernel, mut process) = setup("wait4");
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::WAIT4,
                [(-1i64) as u64, 0x1000, 0, 0x1100, 0, 0]
            ),
            -(errno::ECHILD) as i64
        );
    }

    #[test]
    fn sched_yield_succeeds() {
        let (_temp, mut kernel, mut process) = setup("yield");
        assert_eq!(call(&mut kernel, &mut process, nr::SCHED_YIELD, [0; 6]), 0);
    }

    #[test]
    fn run_slice_gives_forked_child_turns_while_parent_spins() {
        let (_temp, mut kernel, mut process) = setup("fork-fair");
        process
            .memory
            .protect(SCRATCH, PAGE_SIZE, Permissions::READ_WRITE_EXECUTE)
            .unwrap();
        process.memory.write(SCRATCH, &child_write_exit_code(7)).unwrap();
        process.memory.write_u32(SCRATCH + 0x200, 0x1400_0000).unwrap();
        let child_pid = call(
            &mut kernel,
            &mut process,
            nr::CLONE,
            [SIGCHLD as u64, 0, 0, 0, 0, 0],
        ) as u32;
        process.current_thread_mut().cpu.pc = SCRATCH + 0x200;
        for _ in 0..200 {
            assert_eq!(
                process.run_slice(1, &mut kernel),
                RunOutcome::BudgetExhausted
            );
        }
        assert_eq!(kernel.host.stdout, b"ok\n");
        let child = kernel.process(child_pid).expect("zombie child");
        assert!(child.is_exited());
        assert_eq!(child.exit_status(), Some(7));
    }

    #[test]
    fn fork_child_writes_then_exits_and_parent_wait4_reaps_it() {
        let (_temp, mut kernel, mut process) = setup("fork-wait");
        process
            .memory
            .protect(SCRATCH, PAGE_SIZE, Permissions::READ_WRITE_EXECUTE)
            .unwrap();
        process
            .memory
            .write(SCRATCH, &child_write_exit_code(7))
            .unwrap();
        // Parent parks in an infinite branch after wait4 while preserving x0.
        process.memory.write_u32(SCRATCH + 0x200, 0x1400_0000).unwrap();

        let child_pid = call(
            &mut kernel,
            &mut process,
            nr::CLONE,
            [SIGCHLD as u64, 0, 0, 0, 0, 0],
        );
        assert!(child_pid >= 1000, "clone failed: {child_pid}");
        let child_pid = child_pid as u32;
        {
            let child = kernel.process(child_pid).expect("child registered");
            assert_eq!(child.ppid(), process.pid());
            assert_eq!(child.current_thread().cpu.x[0], 0);
            assert_eq!(child.current_thread().cpu.pc, SCRATCH);
        }
        assert_eq!(call(&mut kernel, &mut process, nr::GETPPID, [0; 6]), 0);
        process.current_thread_mut().cpu.pc = SCRATCH + 0x200;

        // WNOHANG reports no exited child without blocking.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::WAIT4,
                [(-1i64) as u64, 0x2000, WNOHANG as u64, 0, 0, 0]
            ),
            0
        );
        assert!(!process.has_blocked_threads());

        // Without WNOHANG the parent parks until the child runs and exits.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::WAIT4,
                [(-1i64) as u64, 0x2000, 0, 0, 0, 0]
            ),
            0
        );
        assert!(process.has_blocked_threads());
        assert!(process.current_thread().wait.is_some());

        let outcome = process.run_slice(100, &mut kernel);
        assert_eq!(outcome, RunOutcome::BudgetExhausted);
        assert!(!process.has_blocked_threads());
        assert_eq!(process.current_thread().cpu.x[0], child_pid as u64);
        assert_eq!(process.memory.read_u32(0x2000).unwrap(), 7 << 8);
        assert_eq!(kernel.host.stdout, b"ok\n");
        assert!(kernel.process(child_pid).is_none());
        assert_eq!(process.exit_status(), None);
    }

    #[test]
    fn exited_child_becomes_a_zombie_until_wait4_reaps_it() {
        let (_temp, mut kernel, mut process) = setup("zombie");
        process
            .memory
            .protect(SCRATCH, PAGE_SIZE, Permissions::READ_WRITE_EXECUTE)
            .unwrap();
        process.memory.write(SCRATCH, &exit_code_only(5)).unwrap();
        let child_pid = call(
            &mut kernel,
            &mut process,
            nr::CLONE,
            [SIGCHLD as u64, 0, 0, 0, 0, 0],
        ) as u32;
        assert!(!kernel.process(child_pid).unwrap().is_exited());

        assert_eq!(kernel.run_table_slice(10), 3);
        {
            let child = kernel.process(child_pid).expect("zombie remains in table");
            assert!(child.is_exited());
            assert_eq!(child.exit_status(), Some(5));
            assert_eq!(child.wait_status(), 5 << 8);
        }
        process.memory.write_u32(0x2000, 0).unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::WAIT4,
                [child_pid as u64, 0x2000, 0, 0, 0, 0]
            ),
            child_pid as i64
        );
        assert_eq!(process.memory.read_u32(0x2000).unwrap(), 5 << 8);
        assert!(kernel.process(child_pid).is_none());
        assert_eq!(kernel.process_count(), 0);
        // The zombie is gone, so another wait reports ECHILD.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::WAIT4,
                [child_pid as u64, 0x2000, 0, 0, 0, 0]
            ),
            -(errno::ECHILD) as i64
        );
    }

    #[test]
    fn fork_inherits_shared_descriptors_and_cloexec_flags() {
        let (_temp, mut kernel, mut process) = setup("fork-fds");
        let cloexec_fd = process.fds.insert(FileDescriptor::Stdin).unwrap();
        let kept_fd = process.fds.insert(FileDescriptor::Stdin).unwrap();
        process.fds.set_flags(cloexec_fd, FD_CLOEXEC).unwrap();

        let child_pid = call(
            &mut kernel,
            &mut process,
            nr::CLONE,
            [SIGCHLD as u64, 0, 0, 0, 0, 0],
        ) as u32;
        let child = kernel.process(child_pid).unwrap();
        assert!(child.fds.get(cloexec_fd).is_some());
        assert_eq!(child.fds.flags(cloexec_fd), Ok(FD_CLOEXEC));
        assert_eq!(child.fds.flags(kept_fd), Ok(0));
        // The child's address space is independent of the parent's.
        process.memory.write_u32(0x1800, 0x1111_2222).unwrap();
        assert_eq!(kernel.process(child_pid).unwrap().memory.read_u32(0x1800).unwrap(), 0);
    }

    #[test]
    fn orphaned_zombie_children_are_reaped_when_the_parent_exits() {
        let (_temp, mut kernel, mut process) = setup("orphan");
        process
            .memory
            .protect(SCRATCH, PAGE_SIZE, Permissions::READ_WRITE_EXECUTE)
            .unwrap();
        process.memory.write(SCRATCH, &exit_code_only(0)).unwrap();
        let child_pid = call(
            &mut kernel,
            &mut process,
            nr::CLONE,
            [SIGCHLD as u64, 0, 0, 0, 0, 0],
        ) as u32;
        assert_eq!(kernel.run_table_slice(10), 3);
        assert!(kernel.process(child_pid).unwrap().is_exited());

        process.request_exit(0);
        assert_eq!(process.run_slice(1, &mut kernel), RunOutcome::Exited(0));
        assert!(kernel.process(child_pid).is_none());
        assert_eq!(kernel.process_count(), 0);
    }

    #[test]
    fn execve_replaces_image_closes_cloexec_and_resets_handlers() {
        let (_temp, mut kernel, mut process) = setup("execve");
        let root = kernel.vfs.root().to_path_buf();
        fs::create_dir_all(root.join("bin")).unwrap();
        let program = root.join("bin").join("tiny");
        fs::write(&program, tiny_elf(ET_EXEC)).unwrap();
        set_mode(&program, 0o755);

        // Install a caught signal handler; execve must reset it.
        let mut action = [0u8; 32];
        action[0..8].copy_from_slice(&0x5000u64.to_le_bytes());
        process.memory.write(0x1300, &action).unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::RT_SIGACTION,
                [10, 0x1300, 0, 8, 0, 0]
            ),
            0
        );
        assert_eq!(process.signals().action(10).unwrap().handler, 0x5000);

        let cloexec_fd = process.fds.insert(FileDescriptor::Stdin).unwrap();
        let kept_fd = process.fds.insert(FileDescriptor::Stdin).unwrap();
        process.fds.set_flags(cloexec_fd, FD_CLOEXEC).unwrap();

        write_path(&mut process, 0x1000, "/bin/tiny");
        process.memory.write_u64(0x1100, 0x1000).unwrap();
        process.memory.write_u64(0x1108, 0).unwrap();
        process.memory.write_u64(0x1120, 0).unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::EXECVE,
                [0x1000, 0x1100, 0x1120, 0, 0, 0]
            ),
            0
        );

        assert_eq!(process.pid(), 7);
        assert!(!process.memory.is_mapped(0x1000));
        assert_eq!(process.current_thread().cpu.pc, 0x400078);
        assert_eq!(process.current_thread().cpu.x[0], 0);
        assert_eq!(process.signals().action(10).unwrap().handler, SIG_DFL);
        assert!(process.fds.get(cloexec_fd).is_none());
        assert!(process.fds.get(kept_fd).is_some());
        assert_eq!(process.run_slice(1000, &mut kernel), RunOutcome::Exited(3));
        assert_eq!(kernel.host.stdout, b"ok\n");
    }

    #[test]
    fn execve_rejects_bad_images_and_leaves_the_old_process_runnable() {
        let (_temp, mut kernel, mut process) = setup("exec-errors");
        let root = kernel.vfs.root().to_path_buf();
        fs::write(root.join("bad"), b"not an elf").unwrap();
        set_mode(&root.join("bad"), 0o755);
        fs::write(root.join("noexec"), tiny_elf(ET_EXEC)).unwrap();
        fs::write(
            root.join("dynamic"),
            elf_with_interp("/lib/ld-musl-aarch64.so.1"),
        )
        .unwrap();
        set_mode(&root.join("dynamic"), 0o755);

        process.memory.write_u32(0x1800, 0xCAFE_BABE).unwrap();
        let pages = process.memory.mapped_pages();
        let cases: [(&str, i64); 5] = [
            ("/missing", -(errno::ENOENT) as i64),
            ("/bad", -(errno::ENOEXEC) as i64),
            ("/noexec", -(errno::EACCES) as i64),
            ("/dynamic", -(errno::ENOEXEC) as i64),
            ("/", -(errno::EACCES) as i64),
        ];
        for (path, expected) in cases {
            write_path(&mut process, 0x1000, path);
            assert_eq!(
                call(
                    &mut kernel,
                    &mut process,
                    nr::EXECVE,
                    [0x1000, 0, 0, 0, 0, 0]
                ),
                expected,
                "execve({path})"
            );
            assert_eq!(process.memory.read_u32(0x1800).unwrap(), 0xCAFE_BABE);
            assert_eq!(process.memory.mapped_pages(), pages);
            assert!(process.exit_status().is_none());
            assert_eq!(process.threads().len(), 1);
        }
        assert_eq!(call(&mut kernel, &mut process, nr::GETPID, [0; 6]), 7);
        assert_eq!(process.current_thread().cpu.pc, SCRATCH);
    }

    #[test]
    fn execve_runs_a_shebang_script() {
        let (_temp, mut kernel, mut process) = setup("exec-script");
        let root = kernel.vfs.root().to_path_buf();
        fs::create_dir_all(root.join("bin")).unwrap();
        let program = root.join("bin").join("tiny");
        fs::write(&program, tiny_elf(ET_EXEC)).unwrap();
        set_mode(&program, 0o755);
        let script = root.join("script");
        fs::write(&script, b"#!/bin/tiny\n").unwrap();
        set_mode(&script, 0o755);

        write_path(&mut process, 0x1000, "/script");
        process.memory.write_u64(0x1100, 0x1000).unwrap();
        process.memory.write_u64(0x1108, 0).unwrap();
        process.memory.write_u64(0x1120, 0).unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::EXECVE,
                [0x1000, 0x1100, 0x1120, 0, 0, 0]
            ),
            0
        );
        assert_eq!(process.run_slice(1000, &mut kernel), RunOutcome::Exited(3));
        assert_eq!(kernel.host.stdout, b"ok\n");
    }
}
