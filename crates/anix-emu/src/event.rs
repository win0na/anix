//! Event notification objects: eventfd, timerfd and epoll.
//!
//! These objects live in the process descriptor table as shared handles, so
//! `dup` and `fork` inherit them the way Linux inherits an open file
//! description. Each guest descriptor operation is non-blocking: the runtime
//! never parks a host thread inside a descriptor syscall, so a read that would
//! wait reports `EAGAIN` and the guest polls (or blocks in epoll with a finite
//! timeout, which the syscall layer services with a bounded sleep loop).

use std::collections::BTreeMap;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::syscall::{CLOCK_MONOTONIC, CLOCK_REALTIME};

/// Linux `O_NONBLOCK` / `EFD_NONBLOCK` / `TFD_NONBLOCK`.
pub(crate) const O_NONBLOCK: i32 = 0o4000;
/// Linux `O_CLOEXEC` / `EFD_CLOEXEC` / `TFD_CLOEXEC` / `EPOLL_CLOEXEC`.
pub(crate) const O_CLOEXEC: i32 = 0o2_000_000;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

/// Largest eventfd counter value: `u64::MAX` is reserved as an error marker.
const EVENTFD_MAX: u64 = u64::MAX - 1;

#[derive(Debug)]
struct EventFdState {
    count: u64,
    semaphore: bool,
    nonblocking: bool,
}

/// A shared eventfd open file description.
#[derive(Clone, Debug)]
pub struct EventFd {
    state: Arc<Mutex<EventFdState>>,
}

impl EventFd {
    /// Creates an eventfd with `initial` count, semaphore and non-blocking
    /// flags stored from `eventfd2`.
    pub fn new(initial: u64, semaphore: bool, nonblocking: bool) -> Self {
        Self {
            state: Arc::new(Mutex::new(EventFdState {
                count: initial.min(EVENTFD_MAX),
                semaphore,
                nonblocking,
            })),
        }
    }

    /// Whether `EFD_NONBLOCK` was requested (reported by `F_GETFL`).
    pub fn nonblocking(&self) -> bool {
        lock(&self.state).nonblocking
    }

    /// Reads the 8-byte counter into `buf`.
    pub fn read_into(&self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.len() < 8 {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        let mut state = lock(&self.state);
        if state.count == 0 {
            // Linux blocks here unless EFD_NONBLOCK is set; the runtime never
            // blocks a host thread, so both modes report EAGAIN.
            return Err(io::Error::from(io::ErrorKind::WouldBlock));
        }
        let value = if state.semaphore {
            state.count = state.count.saturating_sub(1);
            1
        } else {
            let value = state.count;
            state.count = 0;
            value
        };
        buf[..8].copy_from_slice(&value.to_le_bytes());
        Ok(8)
    }

    /// Adds the 8-byte value from `buf` to the counter.
    pub fn write(&self, buf: &[u8]) -> io::Result<usize> {
        if buf.len() < 8 {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        let value = u64::from_le_bytes(buf[..8].try_into().expect("8 bytes"));
        if value == u64::MAX {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        let mut state = lock(&self.state);
        match state.count.checked_add(value) {
            Some(total) if total <= EVENTFD_MAX => state.count = total,
            _ => return Err(io::Error::from(io::ErrorKind::WouldBlock)),
        }
        Ok(8)
    }

    /// True when the counter is non-zero.
    pub fn readable(&self) -> bool {
        lock(&self.state).count > 0
    }

    /// True when a write would fit below the counter limit.
    pub fn writable(&self) -> bool {
        lock(&self.state).count < EVENTFD_MAX
    }
}

#[derive(Debug)]
struct TimerFdState {
    clock: i32,
    nonblocking: bool,
    interval: Duration,
    deadline: Option<Instant>,
    ticks: u64,
}

/// A shared timerfd open file description.
#[derive(Clone, Debug)]
pub struct TimerFd {
    state: Arc<Mutex<TimerFdState>>,
}

impl TimerFd {
    /// Creates a disarmed timerfd for `clock`.
    pub fn new(clock: i32, nonblocking: bool) -> Self {
        Self {
            state: Arc::new(Mutex::new(TimerFdState {
                clock,
                nonblocking,
                interval: Duration::ZERO,
                deadline: None,
                ticks: 0,
            })),
        }
    }

    /// The clock the timer was created with.
    pub fn clock(&self) -> i32 {
        lock(&self.state).clock
    }

    /// Whether `TFD_NONBLOCK` was requested (reported by `F_GETFL`).
    pub fn nonblocking(&self) -> bool {
        lock(&self.state).nonblocking
    }

    /// Reprograms the timer with `interval` and an absolute host deadline.
    ///
    /// A `None` deadline leaves the timer disarmed. Reprogramming drops any
    /// unread expirations.
    pub fn set(&self, interval: Duration, deadline: Option<Instant>) {
        let mut state = lock(&self.state);
        state.interval = interval;
        state.deadline = deadline;
        state.ticks = 0;
    }

    /// Returns `(interval, remaining)` for `timerfd_gettime`.
    pub fn current(&self) -> (Duration, Duration) {
        let now = Instant::now();
        let mut state = lock(&self.state);
        advance(&mut state, now);
        let remaining = state
            .deadline
            .map(|deadline| deadline.saturating_duration_since(now))
            .unwrap_or(Duration::ZERO);
        (state.interval, remaining)
    }

    /// Reads and clears the current expiration count.
    pub fn read_into(&self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.len() < 8 {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        let mut state = lock(&self.state);
        advance(&mut state, Instant::now());
        if state.ticks == 0 {
            return Err(io::Error::from(io::ErrorKind::WouldBlock));
        }
        let ticks = state.ticks;
        state.ticks = 0;
        buf[..8].copy_from_slice(&ticks.to_le_bytes());
        Ok(8)
    }

    /// True when at least one expiration is pending.
    pub fn readable(&self) -> bool {
        let mut state = lock(&self.state);
        advance(&mut state, Instant::now());
        state.ticks > 0
    }
}

/// Counts expirations up to `now`, keeping periodic timers armed.
fn advance(state: &mut TimerFdState, now: Instant) {
    let Some(deadline) = state.deadline else {
        return;
    };
    if now < deadline {
        return;
    }
    if state.interval.is_zero() {
        state.ticks = state.ticks.saturating_add(1);
        state.deadline = None;
        return;
    }
    let elapsed = now.duration_since(deadline);
    let interval_ns = state.interval.as_nanos().max(1);
    let count = 1u128 + elapsed.as_nanos() / interval_ns;
    let count = u64::try_from(count).unwrap_or(u64::MAX);
    state.ticks = state.ticks.saturating_add(count);
    let advance_ns = interval_ns.saturating_mul(count as u128);
    let advance = duration_from_nanos(advance_ns);
    state.deadline = deadline
        .checked_add(advance)
        .or_else(|| now.checked_add(state.interval));
    if state.deadline.is_none() {
        state.interval = Duration::ZERO;
    }
}

fn duration_from_nanos(nanos: u128) -> Duration {
    let seconds = (nanos / 1_000_000_000).min(u64::MAX as u128) as u64;
    let subsec = (nanos % 1_000_000_000) as u32;
    Duration::new(seconds, subsec)
}

/// `EPOLLIN`.
pub const EPOLLIN: u32 = 0x001;
/// `EPOLLPRI`.
pub const EPOLLPRI: u32 = 0x002;
/// `EPOLLOUT`.
pub const EPOLLOUT: u32 = 0x004;
/// `EPOLLERR`.
pub const EPOLLERR: u32 = 0x008;
/// `EPOLLHUP`.
pub const EPOLLHUP: u32 = 0x010;
/// `EPOLLRDHUP`.
pub const EPOLLRDHUP: u32 = 0x2000;
/// `EPOLLEXCLUSIVE`.
pub const EPOLLEXCLUSIVE: u32 = 1 << 28;
/// `EPOLLWAKEUP`.
pub const EPOLLWAKEUP: u32 = 1 << 29;
/// `EPOLLONESHOT`.
pub const EPOLLONESHOT: u32 = 1 << 30;
/// `EPOLLET`.
pub const EPOLLET: u32 = 1 << 31;

/// `EPOLL_CTL_ADD`.
pub const EPOLL_CTL_ADD: i32 = 1;
/// `EPOLL_CTL_DEL`.
pub const EPOLL_CTL_DEL: i32 = 2;
/// `EPOLL_CTL_MOD`.
pub const EPOLL_CTL_MOD: i32 = 3;

/// One watched descriptor in an epoll instance.
#[derive(Clone, Debug)]
pub struct EpollWatch {
    /// Requested event mask, including `EPOLLET` and `EPOLLONESHOT` flags.
    pub events: u32,
    /// Guest user data returned with the event.
    pub data: u64,
    /// Set after an `EPOLLONESHOT` watch reported an event until `MOD`.
    pub disabled: bool,
    /// Last readiness mask reported for an edge-triggered watch.
    pub last_ready: u32,
}

/// A failed `epoll_ctl` registration change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EpollCtlError {
    /// `EPOLL_CTL_ADD` for a descriptor already registered.
    Exists,
    /// `EPOLL_CTL_MOD` or `EPOLL_CTL_DEL` for a descriptor not registered.
    NotFound,
}

#[derive(Clone, Debug, Default)]
struct EpollState {
    watches: BTreeMap<i32, EpollWatch>,
}

/// A shared epoll instance open file description.
#[derive(Clone, Debug)]
pub struct EpollInstance {
    state: Arc<Mutex<EpollState>>,
}

impl EpollInstance {
    /// Creates an empty epoll instance.
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(EpollState::default())),
        }
    }

    /// A per-process copy for `fork`, so closing a watched descriptor in the
    /// child cannot remove the parent's registration.
    pub fn fork_copy(&self) -> Self {
        Self {
            state: Arc::new(Mutex::new(lock(&self.state).clone())),
        }
    }

    /// Snapshot of all watched descriptors, keyed by guest fd.
    pub fn watches(&self) -> Vec<(i32, EpollWatch)> {
        lock(&self.state)
            .watches
            .iter()
            .map(|(fd, watch)| (*fd, watch.clone()))
            .collect()
    }

    /// Registers a new descriptor watch.
    pub fn add(&self, fd: i32, events: u32, data: u64) -> Result<(), EpollCtlError> {
        let mut state = lock(&self.state);
        if state.watches.contains_key(&fd) {
            return Err(EpollCtlError::Exists);
        }
        state.watches.insert(
            fd,
            EpollWatch {
                events,
                data,
                disabled: false,
                last_ready: 0,
            },
        );
        Ok(())
    }

    /// Replaces the event mask and user data of an existing watch.
    pub fn modify(&self, fd: i32, events: u32, data: u64) -> Result<(), EpollCtlError> {
        let mut state = lock(&self.state);
        let Some(watch) = state.watches.get_mut(&fd) else {
            return Err(EpollCtlError::NotFound);
        };
        watch.events = events;
        watch.data = data;
        watch.disabled = false;
        watch.last_ready = 0;
        Ok(())
    }

    /// Removes a watch.
    pub fn delete(&self, fd: i32) -> Result<(), EpollCtlError> {
        let mut state = lock(&self.state);
        if state.watches.remove(&fd).is_some() {
            Ok(())
        } else {
            Err(EpollCtlError::NotFound)
        }
    }

    /// Drops a watch when its guest descriptor closes.
    pub fn remove_watch(&self, fd: i32) {
        lock(&self.state).watches.remove(&fd);
    }

    /// Records an event report for `fd`, applying one-shot and edge state.
    pub fn record_reported(&self, fd: i32, ready: u32) {
        let mut state = lock(&self.state);
        if let Some(watch) = state.watches.get_mut(&fd) {
            if watch.events & EPOLLONESHOT != 0 {
                watch.disabled = true;
            }
            if watch.events & EPOLLET != 0 {
                watch.last_ready = ready;
            }
        }
    }

    /// Clears the remembered readiness of an edge-triggered watch.
    pub fn reset_edge(&self, fd: i32) {
        let mut state = lock(&self.state);
        if let Some(watch) = state.watches.get_mut(&fd) {
            if watch.events & EPOLLET != 0 {
                watch.last_ready = 0;
            }
        }
    }
}

impl Default for EpollInstance {
    fn default() -> Self {
        Self::new()
    }
}

/// True for a supported timer clock id.
pub fn valid_clock(clock: i32) -> bool {
    clock == CLOCK_REALTIME || clock == CLOCK_MONOTONIC
}
