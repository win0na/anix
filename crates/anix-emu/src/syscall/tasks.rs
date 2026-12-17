//! Thread, futex and time syscalls: `clone`, `gettid`, `futex`, `wait4`,
//! `sched_yield`, `nanosleep` and `clock_nanosleep`.
//!
//! `clone` supports thread creation only (`CLONE_THREAD | CLONE_VM`).
//! Process creation (`fork`, `vfork`, `clone` without `CLONE_THREAD`) is not
//! implemented because iOS provides no `fork`; `wait4` consequently reports
//! `ECHILD`. `CLONE_SETTLS` is accepted and ignored because the CPU model has
//! no thread-pointer register.
//!
//! `futex` supports `WAIT`, `WAKE`, `WAIT_BITSET` and `WAKE_BITSET` against
//! in-process waiters, with timeouts decoded from the guest timespec. Sleeping
//! syscalls complete immediately: the runtime has no wall-clock suspension
//! primitive, so `nanosleep`/`clock_nanosleep` validate their arguments, zero
//! the remainder and return success.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::host::Host;
use crate::process::Process;

use super::{errno, Kernel, CLOCK_MONOTONIC, CLOCK_REALTIME};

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
/// `CLONE_SETTLS`: set the child thread pointer (accepted, ignored).
pub const CLONE_SETTLS: u64 = 0x0008_0000;
/// `CLONE_PARENT_SETTID`: store the child tid at the parent pointer.
pub const CLONE_PARENT_SETTID: u64 = 0x0010_0000;
/// `CLONE_CHILD_CLEARTID`: clear and futex-wake the child pointer on exit.
pub const CLONE_CHILD_CLEARTID: u64 = 0x0020_0000;
/// `CLONE_CHILD_SETTID`: store the child tid at the child pointer.
pub const CLONE_CHILD_SETTID: u64 = 0x0100_0000;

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
    | CLONE_CHILD_CLEARTID;

impl<H: Host> Kernel<H> {
    /// `clone(flags, stack, parent_tid, tls, child_tid)` for threads only.
    ///
    /// A zero `stack` keeps the parent's stack pointer. `CLONE_SETTLS` is
    /// accepted but has no effect because the CPU model has no thread
    /// pointer register.
    pub(super) fn sys_clone(
        &mut self,
        process: &mut Process,
        flags: u64,
        stack: u64,
        parent_tid: u64,
        _tls: u64,
        child_tid: u64,
    ) -> i64 {
        // The low byte is the child's exit signal; threads must pass zero.
        if flags & 0xFF != 0 {
            return -(errno::EINVAL) as i64;
        }
        if flags & !CLONE_SUPPORTED != 0 {
            return -(errno::EINVAL) as i64;
        }
        // Thread creation is the only supported form: no new process, no new
        // address space.
        if flags & CLONE_VM == 0 || flags & CLONE_THREAD == 0 {
            return -(errno::EINVAL) as i64;
        }
        if flags & CLONE_SIGHAND == 0 {
            // Linux requires CLONE_SIGHAND together with CLONE_THREAD.
            return -(errno::EINVAL) as i64;
        }
        if flags & CLONE_PARENT_SETTID != 0
            && process
                .memory
                .check_access(parent_tid, 4, crate::memory::Permissions::WRITE)
                .is_err()
        {
            return -(errno::EFAULT) as i64;
        }
        if flags & (CLONE_CHILD_SETTID | CLONE_CHILD_CLEARTID) != 0
            && process
                .memory
                .check_access(child_tid, 4, crate::memory::Permissions::WRITE)
                .is_err()
        {
            return -(errno::EFAULT) as i64;
        }

        // The child resumes after the `svc` with x0 = 0 and the requested
        // stack; everything else is inherited from the parent.
        let mut cpu = process.current_thread().cpu;
        cpu.x[0] = 0;
        if stack != 0 {
            cpu.sp = stack;
        }
        let clear_child_tid = (flags & CLONE_CHILD_CLEARTID != 0).then_some(child_tid);
        let tid = process.spawn_thread(cpu, clear_child_tid);
        if flags & CLONE_PARENT_SETTID != 0 {
            let _ = process.memory.write_u32(parent_tid, tid);
        }
        if flags & CLONE_CHILD_SETTID != 0 {
            let _ = process.memory.write_u32(child_tid, tid);
        }
        tid as i64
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
    /// Guest process creation is unsupported, so there are never children to
    /// reap: the call returns `ECHILD` without touching either pointer, as
    /// Linux does with no children. Threads are not waitable.
    pub(super) fn sys_wait4(
        &mut self,
        _process: &mut Process,
        _pid: i32,
        _status: u64,
        _options: i32,
        _rusage: u64,
    ) -> i64 {
        -(errno::ECHILD) as i64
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
    use super::super::test_support::{call, setup};
    use super::*;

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
}
