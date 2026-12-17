//! Signal syscalls: `rt_sigaction`, `rt_sigprocmask`, `rt_sigreturn`, `kill`.
//!
//! This is a documented subset. The runtime keeps per-process dispositions,
//! a blocked mask and a pending set, but never enters a guest signal handler
//! because there is no signal-frame machinery. `kill` therefore applies only
//! the default action: terminating signals end the process, ignored/stop
//! signals are dropped, and a signal with a guest handler is recorded as
//! pending. `rt_sigreturn` has no frame to return from and reports `EINVAL`.

use crate::host::Host;
use crate::process::{Process, SignalAction, SIG_DFL, SIG_IGN};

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

    /// `rt_sigreturn`: a documented stub.
    ///
    /// No signal handler is ever entered, so there is no frame to return
    /// from. The runtime refuses rather than restoring registers from
    /// guest-controlled stack memory.
    pub(super) fn sys_rt_sigreturn(&mut self, _process: &mut Process) -> i64 {
        -(errno::EINVAL) as i64
    }

    /// `kill(pid, sig)` for the guest process itself.
    ///
    /// Only this process exists, so `pid` must name it (`pid > 0` equal to the
    /// guest pid), or be `0`/`-1`, which mean "every process the caller may
    /// signal". Anything else is `ESRCH`. Signal `0` only checks existence.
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
        let action = process.signals().action(signal as u64).unwrap_or_default();
        if action.handler == SIG_IGN {
            return 0;
        }
        if action.handler != SIG_DFL {
            // Recorded but never delivered: there is no signal frame.
            process.signals_mut().set_pending(signal as u64);
            return 0;
        }
        match default_action(signal) {
            DefaultAction::Terminate => {
                process.request_exit(128 + signal);
                0
            }
            DefaultAction::Ignore => 0,
        }
    }
}

/// What the default disposition of a signal does in this runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DefaultAction {
    /// End the process.
    Terminate,
    /// Drop the signal. This covers signals Linux ignores by default and
    /// stop/continue signals, which the runtime does not model.
    Ignore,
}

fn default_action(signal: i32) -> DefaultAction {
    match signal {
        // SIGCHLD, SIGCONT, SIGURG, SIGWINCH.
        17 | 18 | 23 | 28 => DefaultAction::Ignore,
        // SIGSTOP, SIGTSTP, SIGTTIN, SIGTTOU: stopping is not supported.
        19 | 20 | 21 | 22 => DefaultAction::Ignore,
        _ => DefaultAction::Terminate,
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
    use super::super::nr;
    use super::super::test_support::{call, setup};
    use super::*;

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
    fn kill_records_handled_signals_but_never_delivers_them() {
        let (_temp, mut kernel, mut process) = setup("kill-handler");
        let mut action = [0u8; 32];
        action[0..8].copy_from_slice(&0x4000u64.to_le_bytes());
        process.memory.write(0x1000, &action).unwrap();
        assert_eq!(sigaction(&mut kernel, &mut process, 10, 0x1000, 0), 0);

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
        assert_eq!(process.signals().pending(), 1 << 9);
        assert_eq!(process.exit_status(), None);

        // SIG_IGN drops the signal entirely.
        action[0..8].copy_from_slice(&SIG_IGN.to_le_bytes());
        process.memory.write(0x1000, &action).unwrap();
        assert_eq!(sigaction(&mut kernel, &mut process, 12, 0x1000, 0), 0);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::KILL,
                [pid as u64, 12, 0, 0, 0, 0]
            ),
            0
        );
        assert_eq!(process.signals().pending(), 1 << 9);
    }

    #[test]
    fn sigreturn_is_a_documented_stub() {
        let (_temp, mut kernel, mut process) = setup("sigreturn");
        assert_eq!(
            call(&mut kernel, &mut process, nr::RT_SIGRETURN, [0; 6]),
            -(errno::EINVAL) as i64
        );
    }
}
