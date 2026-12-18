//! Event notification syscalls: `epoll_create1`, `epoll_ctl`, `epoll_pwait`,
//! `eventfd`/`eventfd2`, and `timerfd_create`/`timerfd_settime`/
//! `timerfd_gettime`.
//!
//! aarch64 has no separate `epoll_wait` number; libc implements it on top of
//! `epoll_pwait`, which is the call translated here. The epoll instance,
//! eventfd counter and timerfd state live in the process descriptor table as
//! shared open file descriptions (`crate::event`). Watches map guest fds,
//! close cleanup removes them when the watched descriptor closes, and process
//! exit drops the descriptors with the table.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::event::{
    EpollCtlError, EpollInstance, EventFd, TimerFd, EPOLLERR, EPOLLHUP, EPOLLONESHOT,
    EPOLLET, EPOLL_CTL_ADD, EPOLL_CTL_DEL, EPOLL_CTL_MOD, O_CLOEXEC, O_NONBLOCK,
};
use crate::host::Host;
use crate::memory::Permissions;
use crate::process::{FileDescriptor, Process, FD_CLOEXEC};

use super::{
    errno, Kernel, CLOCK_MONOTONIC, CLOCK_REALTIME,
};

/// `EFD_SEMAPHORE`.
pub const EFD_SEMAPHORE: i32 = 1;

/// `TFD_TIMER_ABSTIME`.
pub const TFD_TIMER_ABSTIME: i32 = 1;
/// `TFD_TIMER_CANCEL_ON_SET`.
pub const TFD_TIMER_CANCEL_ON_SET: i32 = 2;

/// Largest number of epoll events returned by one wait.
pub const MAX_EPOLL_EVENTS: i32 = 1024;
/// Largest timeout honored before the bounded wait loop stops.
const MAX_EPOLL_WAIT_MS: u64 = 1000;
/// Size of an aarch64 packed `struct epoll_event`: u32 events, u64 data.
const EPOLL_EVENT_SIZE: u64 = 12;
/// Size of a guest `struct itimerspec`: two timespecs.
const ITIMERSPEC_SIZE: u64 = 32;

impl<H: Host> Kernel<H> {
    /// `eventfd2(initval, flags)`.
    pub(super) fn sys_eventfd2(
        &mut self,
        process: &mut Process,
        initval: u64,
        flags: i32,
    ) -> i64 {
        if flags & !(O_CLOEXEC | O_NONBLOCK | EFD_SEMAPHORE) != 0 {
            return -(errno::EINVAL) as i64;
        }
        let initial = u64::from(initval as u32);
        let fd = match process.fds.insert(FileDescriptor::EventFd(EventFd::new(
            initial,
            flags & EFD_SEMAPHORE != 0,
            flags & O_NONBLOCK != 0,
        ))) {
            Ok(fd) => fd,
            Err(err) => return -(err.errno()) as i64,
        };
        if flags & O_CLOEXEC != 0 {
            let _ = process.fds.set_flags(fd, FD_CLOEXEC);
        }
        fd as i64
    }

    /// `epoll_create1(flags)`.
    pub(super) fn sys_epoll_create1(&mut self, process: &mut Process, flags: i32) -> i64 {
        if flags & !O_CLOEXEC != 0 {
            return -(errno::EINVAL) as i64;
        }
        let fd = match process
            .fds
            .insert(FileDescriptor::Epoll(EpollInstance::new()))
        {
            Ok(fd) => fd,
            Err(err) => return -(err.errno()) as i64,
        };
        if flags & O_CLOEXEC != 0 {
            let _ = process.fds.set_flags(fd, FD_CLOEXEC);
        }
        fd as i64
    }

    /// `epoll_ctl(epfd, op, fd, event)`.
    pub(super) fn sys_epoll_ctl(
        &mut self,
        process: &mut Process,
        epfd: i32,
        op: i32,
        fd: i32,
        event: u64,
    ) -> i64 {
        if !matches!(op, EPOLL_CTL_ADD | EPOLL_CTL_DEL | EPOLL_CTL_MOD) {
            return -(errno::EINVAL) as i64;
        }
        let epoll = match process.fds.get(epfd) {
            Some(FileDescriptor::Epoll(instance)) => instance.clone(),
            Some(_) => return -(errno::EINVAL) as i64,
            None => return -(errno::EBADF) as i64,
        };
        match process.fds.get(fd) {
            None => return -(errno::EBADF) as i64,
            Some(FileDescriptor::Epoll(_)) => return -(errno::ELOOP) as i64,
            Some(_) => {}
        }
        let result = if op == EPOLL_CTL_DEL {
            epoll.delete(fd)
        } else {
            let (events, data) = match read_epoll_event(process, event) {
                Ok(decoded) => decoded,
                Err(err) => return -(err as i64),
            };
            if op == EPOLL_CTL_ADD {
                epoll.add(fd, events, data)
            } else {
                epoll.modify(fd, events, data)
            }
        };
        match result {
            Ok(()) => 0,
            Err(EpollCtlError::Exists) => -(errno::EEXIST) as i64,
            Err(EpollCtlError::NotFound) => -(errno::ENOENT) as i64,
        }
    }

    /// `epoll_pwait(epfd, events, maxevents, timeout, sigmask, sigsetsize)`.
    ///
    /// `timeout` is milliseconds: `0` polls once, `-1` polls once because the
    /// runtime has no blocking wait, and a positive timeout polls in a bounded
    /// sleep loop up to the deadline (capped at [`MAX_EPOLL_WAIT_MS`]).
    pub(super) fn sys_epoll_pwait(
        &mut self,
        process: &mut Process,
        epfd: i32,
        events_addr: u64,
        maxevents: i32,
        timeout: i32,
        sigmask: u64,
        sigsetsize: u64,
    ) -> i64 {
        if maxevents <= 0 || maxevents > MAX_EPOLL_EVENTS {
            return -(errno::EINVAL) as i64;
        }
        if timeout < -1 {
            return -(errno::EINVAL) as i64;
        }
        if sigmask != 0 {
            if sigsetsize != super::signals::KERNEL_SIGSET_SIZE {
                return -(errno::EINVAL) as i64;
            }
            let mut mask = [0u8; 8];
            if process.memory.read(sigmask, &mut mask).is_err() {
                return -(errno::EFAULT) as i64;
            }
            // The temporary mask has no effect: signals are delivered at the
            // next syscall boundary.
        }
        let epoll = match process.fds.get(epfd) {
            Some(FileDescriptor::Epoll(instance)) => instance.clone(),
            Some(_) => return -(errno::EINVAL) as i64,
            None => return -(errno::EBADF) as i64,
        };
        let maxevents = maxevents as usize;
        let total = (maxevents as u64).saturating_mul(EPOLL_EVENT_SIZE);
        if process
            .memory
            .check_access(events_addr, total, Permissions::WRITE)
            .is_err()
        {
            return -(errno::EFAULT) as i64;
        }
        let deadline = if timeout > 0 {
            let millis = (timeout as u64).min(MAX_EPOLL_WAIT_MS);
            Instant::now().checked_add(Duration::from_millis(millis))
        } else {
            None
        };
        loop {
            let ready = self.epoll_collect(process, &epoll, maxevents);
            if !ready.is_empty() {
                for (index, (events, data)) in ready.iter().enumerate() {
                    let offset = (index as u64) * EPOLL_EVENT_SIZE;
                    let bytes = encode_epoll_event(*events, *data);
                    if process.memory.write(events_addr + offset, &bytes).is_err() {
                        return -(errno::EFAULT) as i64;
                    }
                }
                return ready.len() as i64;
            }
            if process.has_pending_deliverable_signal() {
                return -(errno::EINTR) as i64;
            }
            let Some(deadline) = deadline else {
                // timeout == 0, or -1 without a blocking-wait model.
                return 0;
            };
            let now = Instant::now();
            if now >= deadline {
                return 0;
            }
            let remaining = deadline.saturating_duration_since(now);
            std::thread::sleep(remaining.min(Duration::from_millis(1)));
        }
    }

    /// Evaluates ready watches for `epoll`, updating one-shot and edge state
    /// for the events that will be returned.
    fn epoll_collect(
        &mut self,
        process: &Process,
        epoll: &EpollInstance,
        maxevents: usize,
    ) -> Vec<(u32, u64)> {
        let watches = epoll.watches();
        let mut ready = Vec::new();
        let mut reported = Vec::new();
        let mut cleared_edges = Vec::new();
        for (fd, watch) in watches {
            if watch.disabled {
                continue;
            }
            let Some(descriptor) = process.fds.get(fd) else {
                continue;
            };
            let raw = super::polling::descriptor_ready(&mut self.host, descriptor);
            let mut events = (raw & watch.events) | (raw & (EPOLLERR | EPOLLHUP));
            if watch.events & EPOLLET != 0 {
                if events == 0 {
                    cleared_edges.push(fd);
                    continue;
                }
                if events & !watch.last_ready == 0 {
                    continue;
                }
            }
            if events == 0 {
                continue;
            }
            if ready.len() >= maxevents {
                // Leave the remaining watch state alone so a later call can
                // report it.
                continue;
            }
            // Keep the event mask to occurrence bits; control flags stay in
            // the registration only.
            events &= !(EPOLLONESHOT | EPOLLET);
            if events == 0 {
                continue;
            }
            ready.push((events, watch.data));
            reported.push((fd, events));
        }
        for fd in cleared_edges {
            epoll.reset_edge(fd);
        }
        for (fd, events) in reported {
            epoll.record_reported(fd, events);
        }
        ready
    }

    /// `timerfd_create(clockid, flags)`.
    pub(super) fn sys_timerfd_create(
        &mut self,
        process: &mut Process,
        clock: i32,
        flags: i32,
    ) -> i64 {
        if flags & !(O_CLOEXEC | O_NONBLOCK) != 0 {
            return -(errno::EINVAL) as i64;
        }
        if !crate::event::valid_clock(clock) {
            return -(errno::EINVAL) as i64;
        }
        let fd = match process.fds.insert(FileDescriptor::TimerFd(TimerFd::new(
            clock,
            flags & O_NONBLOCK != 0,
        ))) {
            Ok(fd) => fd,
            Err(err) => return -(err.errno()) as i64,
        };
        if flags & O_CLOEXEC != 0 {
            let _ = process.fds.set_flags(fd, FD_CLOEXEC);
        }
        fd as i64
    }

    /// `timerfd_settime(fd, flags, new_value, old_value)`.
    pub(super) fn sys_timerfd_settime(
        &mut self,
        process: &mut Process,
        fd: i32,
        flags: i32,
        new_value: u64,
        old_value: u64,
    ) -> i64 {
        if flags & !(TFD_TIMER_ABSTIME | TFD_TIMER_CANCEL_ON_SET) != 0 {
            return -(errno::EINVAL) as i64;
        }
        if flags & TFD_TIMER_CANCEL_ON_SET != 0 && flags & TFD_TIMER_ABSTIME == 0 {
            return -(errno::EINVAL) as i64;
        }
        let timer = match process.fds.get(fd) {
            Some(FileDescriptor::TimerFd(timer)) => timer.clone(),
            Some(_) => return -(errno::EINVAL) as i64,
            None => return -(errno::EBADF) as i64,
        };
        let (interval, value) = match read_itimerspec(process, new_value) {
            Ok(spec) => spec,
            Err(err) => return -(err as i64),
        };
        if old_value != 0
            && process
                .memory
                .check_access(old_value, ITIMERSPEC_SIZE, Permissions::WRITE)
                .is_err()
        {
            return -(errno::EFAULT) as i64;
        }
        let deadline = if value.is_zero() {
            None
        } else if flags & TFD_TIMER_ABSTIME != 0 {
            match absolute_deadline(&self.boot, timer.clock(), value) {
                Ok(deadline) => Some(deadline),
                Err(err) => return -(err as i64),
            }
        } else {
            match Instant::now().checked_add(value) {
                Some(deadline) => Some(deadline),
                None => return -(errno::EINVAL) as i64,
            }
        };
        let (previous_interval, previous_remaining) = timer.current();
        timer.set(interval, deadline);
        if old_value != 0 {
            let bytes = encode_itimerspec(previous_interval, previous_remaining);
            if process.memory.write(old_value, &bytes).is_err() {
                return -(errno::EFAULT) as i64;
            }
        }
        0
    }

    /// `timerfd_gettime(fd, curr_value)`.
    pub(super) fn sys_timerfd_gettime(
        &mut self,
        process: &mut Process,
        fd: i32,
        curr_value: u64,
    ) -> i64 {
        let timer = match process.fds.get(fd) {
            Some(FileDescriptor::TimerFd(timer)) => timer.clone(),
            Some(_) => return -(errno::EINVAL) as i64,
            None => return -(errno::EBADF) as i64,
        };
        let (interval, remaining) = timer.current();
        let bytes = encode_itimerspec(interval, remaining);
        if process.memory.write(curr_value, &bytes).is_err() {
            return -(errno::EFAULT) as i64;
        }
        0
    }
}

fn read_epoll_event(process: &Process, addr: u64) -> Result<(u32, u64), i32> {
    if addr == 0 {
        return Err(errno::EFAULT);
    }
    let mut bytes = [0u8; EPOLL_EVENT_SIZE as usize];
    process
        .memory
        .read(addr, &mut bytes)
        .map_err(|_| errno::EFAULT)?;
    let events = u32::from_le_bytes(bytes[0..4].try_into().expect("4 bytes"));
    let data = u64::from_le_bytes(bytes[4..12].try_into().expect("8 bytes"));
    Ok((events, data))
}

fn encode_epoll_event(events: u32, data: u64) -> [u8; EPOLL_EVENT_SIZE as usize] {
    let mut bytes = [0u8; EPOLL_EVENT_SIZE as usize];
    bytes[0..4].copy_from_slice(&events.to_le_bytes());
    bytes[4..12].copy_from_slice(&data.to_le_bytes());
    bytes
}

fn read_itimerspec(process: &Process, addr: u64) -> Result<(Duration, Duration), i32> {
    if addr == 0 {
        return Err(errno::EFAULT);
    }
    let mut bytes = [0u8; ITIMERSPEC_SIZE as usize];
    process
        .memory
        .read(addr, &mut bytes)
        .map_err(|_| errno::EFAULT)?;
    let interval = decode_timespec(&bytes[0..16])?;
    let value = decode_timespec(&bytes[16..32])?;
    Ok((interval, value))
}

fn decode_timespec(bytes: &[u8]) -> Result<Duration, i32> {
    let seconds = i64::from_le_bytes(bytes[0..8].try_into().expect("8 bytes"));
    let nanos = i64::from_le_bytes(bytes[8..16].try_into().expect("8 bytes"));
    if seconds < 0 || !(0..1_000_000_000).contains(&nanos) {
        return Err(errno::EINVAL);
    }
    Ok(Duration::new(seconds as u64, nanos as u32))
}

fn encode_itimerspec(interval: Duration, remaining: Duration) -> [u8; ITIMERSPEC_SIZE as usize] {
    let mut bytes = [0u8; ITIMERSPEC_SIZE as usize];
    bytes[0..16].copy_from_slice(&encode_timespec(interval));
    bytes[16..32].copy_from_slice(&encode_timespec(remaining));
    bytes
}

fn encode_timespec(duration: Duration) -> [u8; 16] {
    let seconds = duration.as_secs().min(i64::MAX as u64) as i64;
    let nanos = i64::from(duration.subsec_nanos());
    let mut bytes = [0u8; 16];
    bytes[0..8].copy_from_slice(&seconds.to_le_bytes());
    bytes[8..16].copy_from_slice(&nanos.to_le_bytes());
    bytes
}

fn absolute_deadline(
    boot: &Instant,
    clock: i32,
    target: Duration,
) -> Result<Instant, i32> {
    let now_instant = Instant::now();
    match clock {
        CLOCK_MONOTONIC => {
            let now = boot.elapsed();
            if target <= now {
                Ok(now_instant)
            } else {
                now_instant
                    .checked_add(target - now)
                    .ok_or(errno::EINVAL)
            }
        }
        CLOCK_REALTIME => {
            let target_time = UNIX_EPOCH.checked_add(target).ok_or(errno::EINVAL)?;
            let now = SystemTime::now();
            if target_time <= now {
                Ok(now_instant)
            } else {
                now_instant
                    .checked_add(target_time.duration_since(now).unwrap_or_default())
                    .ok_or(errno::EINVAL)
            }
        }
        _ => Err(errno::EINVAL),
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{call, setup};
    use super::super::{errno, nr};
    use super::*;
    use crate::event::{EPOLLIN, EPOLLOUT, EPOLLRDHUP};
    use crate::net::GuestSocket;
    use crate::process::FileDescriptor;

    const EPOLL_CLOEXEC: i32 = O_CLOEXEC;

    fn write_epoll_event(process: &mut Process, at: u64, events: u32, data: u64) {
        let bytes = encode_epoll_event(events, data);
        process.memory.write(at, &bytes).unwrap();
    }

    fn read_epoll_event_guest(process: &Process, at: u64) -> (u32, u64) {
        let mut bytes = [0u8; 12];
        process.memory.read(at, &mut bytes).unwrap();
        let events = u32::from_le_bytes(bytes[0..4].try_into().unwrap());
        let data = u64::from_le_bytes(bytes[4..12].try_into().unwrap());
        (events, data)
    }

    fn create_epoll(kernel: &mut Kernel<crate::host::HeadlessHost>, process: &mut Process) -> i32 {
        let fd = call(
            kernel,
            process,
            nr::EPOLL_CREATE1,
            [EPOLL_CLOEXEC as u64, 0, 0, 0, 0, 0],
        );
        assert!(fd >= 3, "epoll_create1 returned {fd}");
        fd as i32
    }

    #[test]
    fn epoll_pipe_readiness_ctl_mod_del_and_errors() {
        let (_temp, mut kernel, mut process) = setup("epoll-pipe");
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PIPE2,
                [0x1100, 0, 0, 0, 0, 0]
            ),
            0
        );
        let read_fd = process.memory.read_u32(0x1100).unwrap() as i32;
        let write_fd = process.memory.read_u32(0x1104).unwrap() as i32;
        let epfd = create_epoll(&mut kernel, &mut process);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FCNTL,
                [epfd as u64, 1, 0, 0, 0, 0]
            ),
            FD_CLOEXEC as i64
        );

        write_epoll_event(&mut process, 0x1000, EPOLLIN, 0xAABB_CCDD);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::EPOLL_CTL,
                [epfd as u64, EPOLL_CTL_ADD as u64, read_fd as u64, 0x1000, 0, 0]
            ),
            0
        );
        // Adding twice is EEXIST; watching the epoll itself is ELOOP.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::EPOLL_CTL,
                [epfd as u64, EPOLL_CTL_ADD as u64, read_fd as u64, 0x1000, 0, 0]
            ),
            -(errno::EEXIST) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::EPOLL_CTL,
                [epfd as u64, EPOLL_CTL_ADD as u64, epfd as u64, 0x1000, 0, 0]
            ),
            -(errno::ELOOP) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::EPOLL_CTL,
                [epfd as u64, EPOLL_CTL_ADD as u64, 99, 0x1000, 0, 0]
            ),
            -(errno::EBADF) as i64
        );
        // Invalid op and pointer.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::EPOLL_CTL,
                [epfd as u64, 9, read_fd as u64, 0x1000, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        write_epoll_event(&mut process, 0x1008, EPOLLIN, 0x1111);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::EPOLL_CTL,
                [epfd as u64, EPOLL_CTL_ADD as u64, write_fd as u64, 0xDEAD_0000, 0, 0]
            ),
            -(errno::EFAULT) as i64
        );

        // Empty pipe: nothing ready with timeout zero.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::EPOLL_PWAIT,
                [epfd as u64, 0x1200, 4, 0, 0, 0]
            ),
            0
        );
        // Argument validation.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::EPOLL_PWAIT,
                [epfd as u64, 0x1200, 0, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::EPOLL_PWAIT,
                [epfd as u64, 0x1200, 1, (-2i32) as u64, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::EPOLL_PWAIT,
                [epfd as u64, 0xDEAD_0000, 1, 0, 0, 0]
            ),
            -(errno::EFAULT) as i64
        );

        // A byte in the pipe reports the level-triggered event each wait.
        process.memory.write(0x1300, b"x").unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::WRITE,
                [write_fd as u64, 0x1300, 1, 0, 0, 0]
            ),
            1
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::EPOLL_PWAIT,
                [epfd as u64, 0x1200, 4, 0, 0, 0]
            ),
            1
        );
        let (events, data) = read_epoll_event_guest(&process, 0x1200);
        assert_eq!(events, EPOLLIN);
        assert_eq!(data, 0xAABB_CCDD);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::EPOLL_PWAIT,
                [epfd as u64, 0x1200, 4, 0, 0, 0]
            ),
            1
        );

        // MOD updates user data and mask; DEL removes the watch.
        write_epoll_event(&mut process, 0x1008, EPOLLIN, 0x2222_3333);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::EPOLL_CTL,
                [epfd as u64, EPOLL_CTL_MOD as u64, read_fd as u64, 0x1008, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::EPOLL_PWAIT,
                [epfd as u64, 0x1200, 4, 0, 0, 0]
            ),
            1
        );
        assert_eq!(read_epoll_event_guest(&process, 0x1200).1, 0x2222_3333);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::EPOLL_CTL,
                [epfd as u64, EPOLL_CTL_MOD as u64, write_fd as u64, 0x1008, 0, 0]
            ),
            -(errno::ENOENT) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::EPOLL_CTL,
                [epfd as u64, EPOLL_CTL_DEL as u64, read_fd as u64, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::EPOLL_PWAIT,
                [epfd as u64, 0x1200, 4, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::EPOLL_CTL,
                [epfd as u64, EPOLL_CTL_DEL as u64, read_fd as u64, 0, 0, 0]
            ),
            -(errno::ENOENT) as i64
        );

        // Closing a watched descriptor removes its watch; closing epoll is EBADF.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::EPOLL_CTL,
                [epfd as u64, EPOLL_CTL_ADD as u64, read_fd as u64, 0x1000, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::CLOSE,
                [read_fd as u64, 0, 0, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::EPOLL_PWAIT,
                [epfd as u64, 0x1200, 4, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::CLOSE,
                [epfd as u64, 0, 0, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::EPOLL_PWAIT,
                [epfd as u64, 0x1200, 4, 0, 0, 0]
            ),
            -(errno::EBADF) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::EPOLL_CTL,
                [epfd as u64, EPOLL_CTL_DEL as u64, write_fd as u64, 0, 0, 0]
            ),
            -(errno::EBADF) as i64
        );
    }

    #[test]
    fn epoll_unix_stream_readiness_and_hangup() {
        let (_temp, mut kernel, mut process) = setup("epoll-unix");
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SOCKETPAIR,
                [
                    super::super::sockets::AF_UNIX as u64,
                    super::super::sockets::SOCK_STREAM as u64,
                    0,
                    0x1100,
                    0,
                    0
                ]
            ),
            0
        );
        let first = process.memory.read_u32(0x1100).unwrap() as i32;
        let second = process.memory.read_u32(0x1104).unwrap() as i32;
        let epfd = create_epoll(&mut kernel, &mut process);
        write_epoll_event(&mut process, 0x1000, EPOLLIN | EPOLLRDHUP, 0x77);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::EPOLL_CTL,
                [epfd as u64, EPOLL_CTL_ADD as u64, first as u64, 0x1000, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::EPOLL_PWAIT,
                [epfd as u64, 0x1200, 4, 0, 0, 0]
            ),
            0
        );
        process.memory.write(0x1300, b"hi").unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::WRITE,
                [second as u64, 0x1300, 2, 0, 0, 0]
            ),
            2
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::EPOLL_PWAIT,
                [epfd as u64, 0x1200, 4, 0, 0, 0]
            ),
            1
        );
        let (events, data) = read_epoll_event_guest(&process, 0x1200);
        assert!(events & EPOLLIN != 0);
        assert_eq!(data, 0x77);

        // Closing the peer leaves buffered data readable and reports HUP/RDHUP.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::CLOSE,
                [second as u64, 0, 0, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::EPOLL_PWAIT,
                [epfd as u64, 0x1200, 4, 0, 0, 0]
            ),
            1
        );
        let (events, _) = read_epoll_event_guest(&process, 0x1200);
        assert!(events & EPOLLIN != 0);
        assert!(events & EPOLLHUP != 0);
        assert!(events & EPOLLRDHUP != 0);
    }

    #[test]
    fn epoll_udp_datagram_readiness() {
        let (_temp, mut kernel, mut process) = setup("epoll-udp");
        let receiver = GuestSocket::new_datagram();
        receiver
            .bind("127.0.0.1:0".parse().unwrap())
            .expect("bind udp receiver");
        let address = receiver.local_addr().unwrap().unwrap();
        let sender = GuestSocket::new_datagram();
        let recv_fd = process
            .fds
            .insert(FileDescriptor::Socket(receiver))
            .unwrap();
        let epfd = create_epoll(&mut kernel, &mut process);
        write_epoll_event(&mut process, 0x1000, EPOLLIN, 0x1234);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::EPOLL_CTL,
                [epfd as u64, EPOLL_CTL_ADD as u64, recv_fd as u64, 0x1000, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::EPOLL_PWAIT,
                [epfd as u64, 0x1200, 4, 0, 0, 0]
            ),
            0
        );
        sender.send_to(b"ping", Some(address)).expect("send udp");
        let mut ready = 0;
        for _ in 0..10_000 {
            ready = call(
                &mut kernel,
                &mut process,
                nr::EPOLL_PWAIT,
                [epfd as u64, 0x1200, 4, 0, 0, 0],
            );
            if ready != 0 {
                break;
            }
            std::thread::yield_now();
        }
        assert_eq!(ready, 1);
        let (events, data) = read_epoll_event_guest(&process, 0x1200);
        assert!(events & EPOLLIN != 0);
        assert_eq!(data, 0x1234);

        // A datagram socket is writable and a one-shot watch disables itself.
        write_epoll_event(
            &mut process,
            0x1008,
            EPOLLIN | EPOLLOUT | EPOLLONESHOT,
            0x4321,
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::EPOLL_CTL,
                [epfd as u64, EPOLL_CTL_MOD as u64, recv_fd as u64, 0x1008, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::EPOLL_PWAIT,
                [epfd as u64, 0x1200, 4, 0, 0, 0]
            ),
            1
        );
        let (events, _) = read_epoll_event_guest(&process, 0x1200);
        assert!(events & EPOLLIN != 0);
        assert!(events & EPOLLOUT != 0);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::EPOLL_PWAIT,
                [epfd as u64, 0x1200, 4, 0, 0, 0]
            ),
            0
        );
    }

    #[test]
    fn eventfd_counter_semaphore_and_nonblocking() {
        let (_temp, mut kernel, mut process) = setup("eventfd");
        let fd = call(
            &mut kernel,
            &mut process,
            nr::EVENTFD2,
            [5, 0, 0, 0, 0, 0],
        );
        assert!(fd >= 3);
        let fd = fd as i32;
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::READ,
                [fd as u64, 0x1000, 8, 0, 0, 0]
            ),
            8
        );
        assert_eq!(process.memory.read_u64(0x1000).unwrap(), 5);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::READ,
                [fd as u64, 0x1000, 8, 0, 0, 0]
            ),
            -(errno::EAGAIN) as i64
        );
        // Short write and short read are EINVAL.
        process.memory.write_u64(0x1010, 7).unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::WRITE,
                [fd as u64, 0x1010, 4, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::READ,
                [fd as u64, 0x1000, 4, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::WRITE,
                [fd as u64, 0x1010, 8, 0, 0, 0]
            ),
            8
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::READ,
                [fd as u64, 0x1000, 8, 0, 0, 0]
            ),
            8
        );
        assert_eq!(process.memory.read_u64(0x1000).unwrap(), 7);
        // Writing U64_MAX is EINVAL.
        process.memory.write_u64(0x1010, u64::MAX).unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::WRITE,
                [fd as u64, 0x1010, 8, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        // poll reports readable only when the counter is nonzero.
        process.memory
            .write(0x1200, &[fd.to_le_bytes(), [0u8; 4]].concat())
            .unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PPOLL,
                [0x1200, 1, 0, 0, 0, 0]
            ),
            0
        );
        process.memory.write_u64(0x1010, 1).unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::WRITE,
                [fd as u64, 0x1010, 8, 0, 0, 0]
            ),
            8
        );
        let mut pollfd = [0u8; 8];
        pollfd[0..4].copy_from_slice(&fd.to_le_bytes());
        pollfd[4..6].copy_from_slice(&1i16.to_le_bytes());
        process.memory.write(0x1200, &pollfd).unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PPOLL,
                [0x1200, 1, 0, 0, 0, 0]
            ),
            1
        );

        // Semaphore mode: each read consumes one unit.
        let sem = call(
            &mut kernel,
            &mut process,
            nr::EVENTFD2,
            [3, (EFD_SEMAPHORE | O_NONBLOCK) as u64, 0, 0, 0, 0],
        ) as i32;
        assert!(sem >= 3);
        for _ in 0..3 {
            assert_eq!(
                call(
                    &mut kernel,
                    &mut process,
                    nr::READ,
                    [sem as u64, 0x1000, 8, 0, 0, 0]
                ),
                8
            );
            assert_eq!(process.memory.read_u64(0x1000).unwrap(), 1);
        }
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::READ,
                [sem as u64, 0x1000, 8, 0, 0, 0]
            ),
            -(errno::EAGAIN) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::EVENTFD2,
                [0, 8, 0, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        // Legacy eventfd number has no flags.
        let legacy = call(&mut kernel, &mut process, nr::EVENTFD, [9, 0, 0, 0, 0, 0]);
        assert!(legacy >= 3);
    }

    #[test]
    fn timerfd_one_shot_expiry_and_interval() {
        let (_temp, mut kernel, mut process) = setup("timerfd");
        let fd = call(
            &mut kernel,
            &mut process,
            nr::TIMERFD_CREATE,
            [CLOCK_MONOTONIC as u64, O_NONBLOCK as u64, 0, 0, 0, 0],
        );
        assert!(fd >= 3);
        let fd = fd as i32;
        // itimerspec: interval 0, value 5 ms.
        let mut spec = [0u8; 32];
        spec[16..24].copy_from_slice(&0i64.to_le_bytes());
        spec[24..32].copy_from_slice(&5_000_000i64.to_le_bytes());
        process.memory.write(0x1000, &spec).unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::TIMERFD_SETTIME,
                [fd as u64, 0, 0x1000, 0x1100, 0, 0]
            ),
            0
        );
        // Immediately unexpired: EAGAIN.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::READ,
                [fd as u64, 0x1200, 8, 0, 0, 0]
            ),
            -(errno::EAGAIN) as i64
        );
        std::thread::sleep(Duration::from_millis(10));
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::READ,
                [fd as u64, 0x1200, 8, 0, 0, 0]
            ),
            8
        );
        assert_eq!(process.memory.read_u64(0x1200).unwrap(), 1);
        // One-shot disarms after firing.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::READ,
                [fd as u64, 0x1200, 8, 0, 0, 0]
            ),
            -(errno::EAGAIN) as i64
        );
        // gettime reports the disarmed value as zero.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::TIMERFD_GETTIME,
                [fd as u64, 0x1100, 0, 0, 0, 0]
            ),
            0
        );
        assert_eq!(process.memory.read_u64(0x1110).unwrap(), 0);

        // Periodic 1 ms timer counts expirations and can be read via poll.
        let mut spec = [0u8; 32];
        spec[0..8].copy_from_slice(&0i64.to_le_bytes());
        spec[8..16].copy_from_slice(&1_000_000i64.to_le_bytes());
        spec[16..24].copy_from_slice(&0i64.to_le_bytes());
        spec[24..32].copy_from_slice(&1_000_000i64.to_le_bytes());
        process.memory.write(0x1000, &spec).unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::TIMERFD_SETTIME,
                [fd as u64, 0, 0x1000, 0, 0, 0]
            ),
            0
        );
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::READ,
                [fd as u64, 0x1200, 8, 0, 0, 0]
            ),
            8
        );
        assert!(process.memory.read_u64(0x1200).unwrap() >= 1);
        // Disarm.
        process.memory.write(0x1000, &[0u8; 32]).unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::TIMERFD_SETTIME,
                [fd as u64, 0, 0x1000, 0, 0, 0]
            ),
            0
        );
        // Invalid timespec layout is EINVAL; bad clock is EINVAL.
        process.memory.write(0x1000, &[0xffu8; 32]).unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::TIMERFD_SETTIME,
                [fd as u64, 0, 0x1000, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::TIMERFD_CREATE,
                [99, 0, 0, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::TIMERFD_GETTIME,
                [99, 0x1100, 0, 0, 0, 0]
            ),
            -(errno::EBADF) as i64
        );
    }
}
