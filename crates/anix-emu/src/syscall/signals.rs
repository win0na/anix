//! Signal syscalls: `rt_sigaction`, `rt_sigprocmask`, `rt_sigreturn`, `kill`
//! and `tgkill`.
//!
//! Dispositions, the blocked mask and the pending sets are kept by
//! [`crate::process::SignalState`] and each thread. The syscalls here only
//! record state and queue signals; [`crate::process::Process::deliver_pending_signals`]
//! runs at the end of every dispatch and applies the disposition: a caught
//! signal gets a frame on the guest stack and runs the handler, a default
//! action terminates or drops it, and blocked signals stay pending until
//! `rt_sigprocmask` unblocks them.
//!
//! `raise(3)` is a libc wrapper over `tgkill`, so there is no separate syscall
//! for it here; [`crate::process::Process::raise_signal`] models the wrapper.

use crate::host::Host;
use crate::process::{Process, SignalAction};

use super::{errno, Kernel};

/// `SIG_BLOCK`.
pub const SIG_BLOCK: i32 = 0;
/// `SIG_UNBLOCK`.
pub const SIG_UNBLOCK: i32 = 1;
/// `SIG_SETMASK`.
pub const SIG_SETMASK: i32 = 2;

/// Size of the guest `sigset_t` in the aarch64 kernel ABI.
pub const KERNEL_SIGSET_SIZE: u64 = 8;

/// `SIGKILL`, which cannot be caught, blocked or ignored.
pub const SIGKILL: i32 = 9;
/// `SIGSTOP`, which cannot be caught, blocked or ignored.
pub const SIGSTOP: i32 = 19;

/// Size of the guest `struct sigaction` on aarch64.
const SIGACTION_SIZE: u64 = 32;

impl<H: Host> Kernel<H> {
    /// `rt_sigaction(sig, act, oldact, sigsetsize)`.
    pub(super) fn sys_rt_sigaction(
        &mut self,
        process: &mut Process,
        signal: i32,
        act: u64,
        oldact: u64,
        size: u64,
    ) -> i64 {
        if size != KERNEL_SIGSET_SIZE {
            return -(errno::EINVAL) as i64;
        }
        if !(1..=64).contains(&signal) {
            return -(errno::EINVAL) as i64;
        }
        if signal == SIGKILL || signal == SIGSTOP {
            return -(errno::EINVAL) as i64;
        }
        let action = if act != 0 {
            let mut bytes = [0u8; SIGACTION_SIZE as usize];
            if process.memory.read(act, &mut bytes).is_err() {
                return -(errno::EFAULT) as i64;
            }
            Some(SignalAction {
                handler: u64::from_le_bytes(bytes[0..8].try_into().expect("8 bytes")),
                flags: u64::from_le_bytes(bytes[8..16].try_into().expect("8 bytes")),
                restorer: u64::from_le_bytes(bytes[16..24].try_into().expect("8 bytes")),
                mask: u64::from_le_bytes(bytes[24..32].try_into().expect("8 bytes")),
            })
        } else {
            None
        };
        let previous = process.signals().action(signal as u64).unwrap_or_default();
        // Linux copies the old action out before installing the new one.
        if oldact != 0 {
            let bytes = encode_sigaction(&previous);
            if process.memory.write(oldact, &bytes).is_err() {
                return -(errno::EFAULT) as i64;
            }
        }
        if let Some(action) = action {
            process.signals_mut().set_action(signal as u64, action);
        }
        0
    }

    /// `rt_sigprocmask(how, set, oldset, sigsetsize)`.
    pub(super) fn sys_rt_sigprocmask(
        &mut self,
        process: &mut Process,
        how: i32,
        set: u64,
        oldset: u64,
        size: u64,
    ) -> i64 {
        if size != KERNEL_SIGSET_SIZE {
            return -(errno::EINVAL) as i64;
        }
        if !matches!(how, SIG_BLOCK | SIG_UNBLOCK | SIG_SETMASK) {
            return -(errno::EINVAL) as i64;
        }
        let requested = if set != 0 {
            let mut bytes = [0u8; KERNEL_SIGSET_SIZE as usize];
            if process.memory.read(set, &mut bytes).is_err() {
                return -(errno::EFAULT) as i64;
            }
            Some(u64::from_le_bytes(bytes))
        } else {
            None
        };
        let old = process.signals().mask();
        if oldset != 0 && process.memory.write(oldset, &old.to_le_bytes()).is_err() {
            return -(errno::EFAULT) as i64;
        }
        if let Some(mask) = requested {
            let updated = match how {
                SIG_BLOCK => old | mask,
                SIG_UNBLOCK => old & !mask,
                SIG_SETMASK => mask,
                _ => unreachable!("how was validated"),
            };
            // SIGKILL and SIGSTOP cannot be blocked; Linux drops them
            // silently rather than failing.
            let unblockable = (1u64 << (SIGKILL - 1)) | (1u64 << (SIGSTOP - 1));
            process.signals_mut().set_mask(updated & !unblockable);
        }
        0
    }

    /// `rt_sigreturn`: restores the frame the handler was entered with.
    ///
    /// Returns `None` when the frame was restored (the caller must not touch
    /// `x0`), or the `EINVAL` error result when the stack pointer does not
    /// name a valid frame.
    pub(super) fn sys_rt_sigreturn(&mut self, process: &mut Process) -> Option<i64> {
        match process.sigreturn() {
            Ok(()) => None,
            Err(errno) => Some(-(errno as i64)),
        }
    }

    /// `kill(pid, sig)` for the guest process itself.
    ///
    /// Only this process exists, so `pid` must name it (`pid > 0` equal to the
    /// guest pid), or be `0`/`-1`, which mean "every process the caller may
    /// signal". Anything else is `ESRCH`. Signal `0` only checks existence.
    /// The signal is queued and delivered by the dispatcher.
    pub(super) fn sys_kill(&mut self, process: &mut Process, pid: i32, signal: i32) -> i64 {
        let targets_self = pid == process.pid() as i32 || pid == 0 || pid == -1;
        if !targets_self {
            return -(errno::ESRCH) as i64;
        }
        if !(0..=64).contains(&signal) {
            return -(errno::EINVAL) as i64;
        }
        if signal == 0 {
            return 0;
        }
        process.queue_signal(signal);
        0
    }

    /// `tgkill(tgid, tid, sig)`: sends `sig` to one thread of this process.
    ///
    /// The thread group must be this process and `tid` a live thread, else
    /// `ESRCH`. Signal `0` only checks existence.
    pub(super) fn sys_tgkill(
        &mut self,
        process: &mut Process,
        tgid: i32,
        tid: i32,
        signal: i32,
    ) -> i64 {
        if tgid != process.pid() as i32 {
            return -(errno::ESRCH) as i64;
        }
        if !(0..=64).contains(&signal) {
            return -(errno::EINVAL) as i64;
        }
        if tid <= 0 || !process.queue_thread_signal(tid as u32, signal) {
            return -(errno::ESRCH) as i64;
        }
        0
    }
}

fn encode_sigaction(action: &SignalAction) -> [u8; SIGACTION_SIZE as usize] {
    let mut bytes = [0u8; SIGACTION_SIZE as usize];
    bytes[0..8].copy_from_slice(&action.handler.to_le_bytes());
    bytes[8..16].copy_from_slice(&action.flags.to_le_bytes());
    bytes[16..24].copy_from_slice(&action.restorer.to_le_bytes());
    bytes[24..32].copy_from_slice(&action.mask.to_le_bytes());
    bytes
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{call, setup};
    use super::super::{nr, DispatchOutcome};
    use super::*;
    use crate::process::{SIG_DFL, SIG_IGN};

    fn sigaction(
        kernel: &mut Kernel<crate::host::HeadlessHost>,
        process: &mut Process,
        signal: i32,
        act: u64,
        oldact: u64,
    ) -> i64 {
        call(
            kernel,
            process,
            nr::RT_SIGACTION,
            [signal as u64, act, oldact, KERNEL_SIGSET_SIZE, 0, 0],
        )
    }

    #[test]
    fn sigaction_roundtrips_through_the_guest_struct() {
        let (_temp, mut kernel, mut process) = setup("sigaction");
        let mut action = [0u8; 32];
        action[0..8].copy_from_slice(&0x1234u64.to_le_bytes()); // handler
        action[8..16].copy_from_slice(&4u64.to_le_bytes()); // SA_SIGINFO
        action[24..32].copy_from_slice(&0b1010u64.to_le_bytes()); // mask
        process.memory.write(0x1000, &action).unwrap();

        assert_eq!(sigaction(&mut kernel, &mut process, 2, 0x1000, 0x1100), 0);
        let mut old = [0u8; 32];
        process.memory.read(0x1100, &mut old).unwrap();
        // The previous disposition was SIG_DFL.
        assert_eq!(u64::from_le_bytes(old[0..8].try_into().unwrap()), SIG_DFL);

        assert_eq!(sigaction(&mut kernel, &mut process, 2, 0, 0x1100), 0);
        process.memory.read(0x1100, &mut old).unwrap();
        assert_eq!(u64::from_le_bytes(old[0..8].try_into().unwrap()), 0x1234);
        assert_eq!(u64::from_le_bytes(old[24..32].try_into().unwrap()), 0b1010);

        // SIGKILL and SIGSTOP cannot be caught, and sigsetsize must be 8.
        assert_eq!(
            sigaction(&mut kernel, &mut process, SIGKILL, 0x1000, 0),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            sigaction(&mut kernel, &mut process, SIGSTOP, 0x1000, 0),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::RT_SIGACTION,
                [2, 0x1000, 0, 16, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        // Invalid pointers.
        assert_eq!(
            sigaction(&mut kernel, &mut process, 2, 0xDEAD_0000, 0),
            -(errno::EFAULT) as i64
        );
        assert_eq!(
            sigaction(&mut kernel, &mut process, 2, 0, 0xDEAD_0000),
            -(errno::EFAULT) as i64
        );
    }

    #[test]
    fn sigprocmask_blocks_and_restores() {
        let (_temp, mut kernel, mut process) = setup("sigprocmask");
        process
            .memory
            .write(0x1000, &0b101u64.to_le_bytes())
            .unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::RT_SIGPROCMASK,
                [SIG_BLOCK as u64, 0x1000, 0x1100, KERNEL_SIGSET_SIZE, 0, 0]
            ),
            0
        );
        assert_eq!(process.signals().mask(), 0b101);
        let mut old = [0u8; 8];
        process.memory.read(0x1100, &mut old).unwrap();
        assert_eq!(u64::from_le_bytes(old), 0);

        // Unblock one bit.
        process.memory.write(0x1000, &0b1u64.to_le_bytes()).unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::RT_SIGPROCMASK,
                [SIG_UNBLOCK as u64, 0x1000, 0x1100, KERNEL_SIGSET_SIZE, 0, 0]
            ),
            0
        );
        assert_eq!(process.signals().mask(), 0b100);
        process.memory.read(0x1100, &mut old).unwrap();
        assert_eq!(u64::from_le_bytes(old), 0b101);

        // SIGKILL and SIGSTOP never enter the mask.
        let unblockable = (1u64 << (SIGKILL - 1)) | (1u64 << (SIGSTOP - 1));
        process
            .memory
            .write(0x1000, &unblockable.to_le_bytes())
            .unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::RT_SIGPROCMASK,
                [SIG_SETMASK as u64, 0x1000, 0, KERNEL_SIGSET_SIZE, 0, 0]
            ),
            0
        );
        assert_eq!(process.signals().mask(), 0);

        // Bad how, size and pointer.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::RT_SIGPROCMASK,
                [9, 0, 0, KERNEL_SIGSET_SIZE, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::RT_SIGPROCMASK,
                [SIG_BLOCK as u64, 0, 0, 4, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::RT_SIGPROCMASK,
                [SIG_BLOCK as u64, 0xDEAD_0000, 0, KERNEL_SIGSET_SIZE, 0, 0]
            ),
            -(errno::EFAULT) as i64
        );
    }

    #[test]
    fn kill_targets_only_this_process_and_applies_default_actions() {
        let (_temp, mut kernel, mut process) = setup("kill");
        let pid = process.pid() as i32;

        // Signal 0 only checks existence.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::KILL,
                [pid as u64, 0, 0, 0, 0, 0]
            ),
            0
        );
        // No other process exists.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::KILL,
                [pid as u64 + 1, 0, 0, 0, 0, 0]
            ),
            -(errno::ESRCH) as i64
        );
        // Invalid signal number.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::KILL,
                [pid as u64, 65, 0, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );

        // A terminating default action ends the process.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::KILL,
                [pid as u64, 15, 0, 0, 0, 0]
            ),
            0
        );
        assert_eq!(process.exit_status(), Some(128 + 15));
    }

    #[test]
    fn caught_signal_pushes_a_frame_and_sigreturn_restores_it() {
        let (_temp, mut kernel, mut process) = setup("signal-frame");
        // Move the stack into the mapped scratch pages.
        process.current_thread_mut().cpu.sp = 0x4000;
        {
            let cpu = &mut process.current_thread_mut().cpu;
            for (index, slot) in cpu.x.iter_mut().enumerate() {
                *slot = 0x1000 + index as u64;
            }
            cpu.pc = 0x1234;
            cpu.nzcv = 0xA000_0000;
        }
        // Install a handler for SIGUSR1 that blocks SIGUSR2.
        let mut action = [0u8; 32];
        action[0..8].copy_from_slice(&0x4444u64.to_le_bytes());
        action[24..32].copy_from_slice(&(1u64 << 10).to_le_bytes());
        process.memory.write(0x1000, &action).unwrap();
        assert_eq!(sigaction(&mut kernel, &mut process, 10, 0x1000, 0), 0);

        let pid = process.pid() as u64;
        let before = {
            let cpu = &mut process.current_thread_mut().cpu;
            cpu.x[8] = nr::KILL;
            cpu.x[0] = pid;
            cpu.x[1] = 10;
            *cpu
        };
        assert_eq!(kernel.dispatch(&mut process), DispatchOutcome::Continue);

        let handler = process.current_thread().cpu;
        assert_eq!(handler.pc, 0x4444);
        assert_eq!(handler.x[0], 10);
        assert_eq!(handler.x[30] & 0x3, 0);
        assert_ne!(handler.x[30], 0);
        assert!(
            process
                .memory
                .permissions(handler.x[30])
                .expect("trampoline is mapped")
                .execute
        );
        assert!(handler.sp < before.sp);
        // The handler runs with the signal and its own mask blocked.
        assert_eq!(process.signals().mask(), (1 << 9) | (1 << 10));

        // The handler returns to the trampoline, which calls rt_sigreturn.
        process.current_thread_mut().cpu.x[8] = nr::RT_SIGRETURN;
        assert_eq!(kernel.dispatch(&mut process), DispatchOutcome::Continue);
        // `kill` wrote its result into x0 before the frame was built, so that
        // is the one register the restore cannot bring back to `before`.
        let mut expected = before;
        expected.x[0] = 0;
        assert_eq!(process.current_thread().cpu, expected);
        assert_eq!(process.signals().mask(), 0);
    }

    #[test]
    fn blocked_signal_stays_pending_until_unblocked() {
        let (_temp, mut kernel, mut process) = setup("signal-block");
        process.current_thread_mut().cpu.sp = 0x4000;
        let mut action = [0u8; 32];
        action[0..8].copy_from_slice(&0x4444u64.to_le_bytes());
        process.memory.write(0x1000, &action).unwrap();
        assert_eq!(sigaction(&mut kernel, &mut process, 10, 0x1000, 0), 0);

        process.memory.write(0x1100, &(1u64 << 9).to_le_bytes()).unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::RT_SIGPROCMASK,
                [SIG_BLOCK as u64, 0x1100, 0, KERNEL_SIGSET_SIZE, 0, 0]
            ),
            0
        );
        let pc = process.current_thread().cpu.pc;
        let pid = process.pid();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::KILL,
                [pid as u64, 10, 0, 0, 0, 0]
            ),
            0
        );
        // Blocked: pending, and the handler has not run.
        assert!(process.signals().is_pending(10));
        assert_eq!(process.current_thread().cpu.pc, pc);

        // Unblocking delivers it at the end of the syscall, so `x0` holds the
        // signal number the handler was entered with, not the syscall result.
        let _ = call(
            &mut kernel,
            &mut process,
            nr::RT_SIGPROCMASK,
            [SIG_UNBLOCK as u64, 0x1100, 0, KERNEL_SIGSET_SIZE, 0, 0]
        );
        // Unblocking delivers it at the end of the syscall.
        assert!(!process.signals().is_pending(10));
        assert_eq!(process.current_thread().cpu.pc, 0x4444);
    }

    #[test]
    fn sigkill_terminates_even_when_blocking_is_attempted() {
        let (_temp, mut kernel, mut process) = setup("signal-sigkill");
        let pid = process.pid();
        // SIGKILL can never enter the blocked mask.
        process
            .memory
            .write(0x1000, &(1u64 << (SIGKILL - 1)).to_le_bytes())
            .unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::RT_SIGPROCMASK,
                [SIG_BLOCK as u64, 0x1000, 0, KERNEL_SIGSET_SIZE, 0, 0]
            ),
            0
        );
        assert_eq!(process.signals().mask(), 0);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::KILL,
                [pid as u64, SIGKILL as u64, 0, 0, 0, 0]
            ),
            0
        );
        assert_eq!(process.exit_status(), Some(128 + SIGKILL));
        assert!(!process.signals().is_pending(SIGKILL as u64));
    }

    #[test]
    fn default_actions_terminate_or_are_ignored() {
        let (_temp, mut kernel, mut process) = setup("signal-defaults");
        let pid = process.pid();
        // SIGCHLD and SIGCONT are ignored by default.
        for signal in [17u64, 18] {
            assert_eq!(
                call(&mut kernel, &mut process, nr::KILL, [pid as u64, signal, 0, 0, 0, 0]),
                0
            );
            assert_eq!(process.exit_status(), None);
            assert!(!process.signals().is_pending(signal));
        }
        // SIGSEGV and SIGTERM terminate with the Linux exit status.
        for signal in [11u64, 15] {
            let (_temp, mut kernel, mut process) = setup("signal-terminate");
            let pid = process.pid();
            assert_eq!(
                call(&mut kernel, &mut process, nr::KILL, [pid as u64, signal, 0, 0, 0, 0]),
                0
            );
            assert_eq!(process.exit_status(), Some(128 + signal as i32));
        }
    }

    #[test]
    fn sig_ign_drops_the_signal() {
        let (_temp, mut kernel, mut process) = setup("signal-ignore");
        let mut action = [0u8; 32];
        action[0..8].copy_from_slice(&SIG_IGN.to_le_bytes());
        process.memory.write(0x1000, &action).unwrap();
        assert_eq!(sigaction(&mut kernel, &mut process, 12, 0x1000, 0), 0);

        let pid = process.pid();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::KILL,
                [pid as u64, 12, 0, 0, 0, 0]
            ),
            0
        );
        assert!(!process.signals().is_pending(12));
        assert_eq!(process.exit_status(), None);
    }

    #[test]
    fn process_and_thread_pending_sets_are_separate() {
        let (_temp, mut kernel, mut process) = setup("signal-pending");
        // Block SIGUSR1 and SIGUSR2 so neither is delivered.
        let blocked = (1u64 << 9) | (1u64 << 11);
        process.memory.write(0x1000, &blocked.to_le_bytes()).unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::RT_SIGPROCMASK,
                [SIG_SETMASK as u64, 0x1000, 0, KERNEL_SIGSET_SIZE, 0, 0]
            ),
            0
        );
        let pid = process.pid();
        let tid = process.current_tid();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::KILL,
                [pid as u64, 10, 0, 0, 0, 0]
            ),
            0
        );
        assert!(process.signals().is_pending(10));
        assert_eq!(process.threads()[0].pending, 0);

        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::TGKILL,
                [pid as u64, tid as u64, 12, 0, 0, 0]
            ),
            0
        );
        assert_eq!(process.threads()[0].pending, 1 << 11);
        assert!(!process.signals().is_pending(12));

        // Unknown thread, wrong thread group, invalid signal.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::TGKILL,
                [pid as u64, tid as u64 + 99, 12, 0, 0, 0]
            ),
            -(errno::ESRCH) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::TGKILL,
                [pid as u64 + 1, tid as u64, 12, 0, 0, 0]
            ),
            -(errno::ESRCH) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::TGKILL,
                [pid as u64, tid as u64, 65, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
    }

    #[test]
    fn raise_queues_on_the_calling_thread() {
        let (_temp, mut kernel, mut process) = setup("signal-raise");
        // Block SIGUSR1 so the signal stays queued.
        process.memory.write(0x1000, &(1u64 << 9).to_le_bytes()).unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::RT_SIGPROCMASK,
                [SIG_BLOCK as u64, 0x1000, 0, KERNEL_SIGSET_SIZE, 0, 0]
            ),
            0
        );
        assert_eq!(process.raise_signal(10), Ok(()));
        assert_eq!(process.threads()[0].pending, 1 << 9);
        assert_eq!(process.raise_signal(65), Err(errno::EINVAL));
        // Signal 0 does nothing, like kill's existence check.
        assert_eq!(process.raise_signal(0), Ok(()));
    }

    #[test]
    fn sigreturn_without_a_frame_is_einval() {
        let (_temp, mut kernel, mut process) = setup("sigreturn");
        assert_eq!(
            call(&mut kernel, &mut process, nr::RT_SIGRETURN, [0; 6]),
            -(errno::EINVAL) as i64
        );
    }
}
