//! Linux system call translation.
//!
//! [`Kernel`] dispatches on the guest's `x8` with arguments in `x0` through
//! `x5` and writes the result back to `x0` (a negative errno on failure). The
//! implemented subset covers the vertical slice (`write`, `read`, `exit`,
//! `exit_group`, `getpid`, `brk`, `clock_gettime`, `close`, `openat`) plus the
//! VFS metadata calls from the plan's "Store, VFS, and bootstrap" section:
//! `mkdirat`, `unlinkat`, `renameat`, `renameat2`, `linkat`, `symlinkat`,
//! `readlinkat`, `fchmodat`, `fchownat`, `utimensat`, `fstatat`, `fstat`,
//! `statx`, the `user.` extended attribute calls, and `flock`/`fcntl` locks.
//! Unknown numbers return `ENOSYS`; nothing here panics on guest input.
//!
//! aarch64 has no standalone `access`, `poll` or `readlink`: libc routes them
//! through `faccessat`, `ppoll` and `readlinkat`, which are the calls
//! implemented here. Likewise `pipe` is `pipe2` with zero flags.

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{MutexGuard, PoisonError};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::audio::PCM_DEVICE_FRAME_BYTES;
use crate::host::Host;
use crate::memory::{MAX_MAPPED_PAGES, PAGE_SIZE};
use crate::process::{FileDescriptor, Pid, Process, ProcessTable, SharedFile};
use crate::vfs::{
    self, GuestMetadata, GuestTimestamp, LockKind, LockSpec, OpenFile, RenameFlags, SetTime, Vfs,
    XattrFlags, MAX_XATTR_NAME, MAX_XATTR_VALUE,
};

mod events;
mod files;
pub mod mman;
mod polling;
mod signals;
mod sockets;
mod system;
mod tasks;
mod unix;
#[cfg(test)]
mod test_support;

/// Locks a shared open file description, recovering from a poisoned mutex.
fn lock_file(file: &SharedFile) -> MutexGuard<'_, OpenFile> {
    file.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Outcome of translating one syscall.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DispatchOutcome {
    /// Execution continues with the result in `x0`.
    Continue,
    /// The guest asked to exit with this status.
    Exit(i32),
}

/// Linux errno values used by the runtime.
pub mod errno {
    /// Operation not permitted.
    pub const EPERM: i32 = 1;
    /// No such file or directory.
    pub const ENOENT: i32 = 2;
    /// No such process.
    pub const ESRCH: i32 = 3;
    /// Interrupted system call.
    pub const EINTR: i32 = 4;
    /// I/O error.
    pub const EIO: i32 = 5;
    /// No such device or address.
    pub const ENXIO: i32 = 6;
    /// Argument list too long.
    pub const E2BIG: i32 = 7;
    /// Exec format error.
    pub const ENOEXEC: i32 = 8;
    /// Bad file descriptor.
    pub const EBADF: i32 = 9;
    /// No child processes.
    pub const ECHILD: i32 = 10;
    /// Resource temporarily unavailable.
    pub const EAGAIN: i32 = 11;
    /// Cannot allocate memory.
    pub const ENOMEM: i32 = 12;
    /// Permission denied.
    pub const EACCES: i32 = 13;
    /// Bad address.
    pub const EFAULT: i32 = 14;
    /// File exists.
    pub const EEXIST: i32 = 17;
    /// Invalid cross-device link.
    pub const EXDEV: i32 = 18;
    /// No such device.
    pub const ENODEV: i32 = 19;
    /// Not a directory.
    pub const ENOTDIR: i32 = 20;
    /// Is a directory.
    pub const EISDIR: i32 = 21;
    /// Invalid argument.
    pub const EINVAL: i32 = 22;
    /// Too many open files in the process.
    pub const EMFILE: i32 = 24;
    /// Not a typewriter.
    pub const ENOTTY: i32 = 25;
    /// File too large.
    pub const EFBIG: i32 = 27;
    /// No space left on device.
    pub const ENOSPC: i32 = 28;
    /// Illegal seek.
    pub const ESPIPE: i32 = 29;
    /// Read-only filesystem.
    pub const EROFS: i32 = 30;
    /// Broken pipe.
    pub const EPIPE: i32 = 32;
    /// Numerical result out of range.
    pub const ERANGE: i32 = 34;
    /// Function not implemented.
    pub const ENOSYS: i32 = 38;
    /// Directory not empty.
    pub const ENOTEMPTY: i32 = 39;
    /// Too many levels of symbolic links.
    pub const ELOOP: i32 = 40;
    /// No data available.
    pub const ENODATA: i32 = 61;
    /// Socket operation on non-socket.
    pub const ENOTSOCK: i32 = 88;
    /// Destination address required.
    pub const EDESTADDRREQ: i32 = 89;
    /// Message too long.
    pub const EMSGSIZE: i32 = 90;
    /// Protocol wrong type for socket.
    pub const EPROTOTYPE: i32 = 91;
    /// Protocol not available.
    pub const ENOPROTOOPT: i32 = 92;
    /// Protocol not supported.
    pub const EPROTONOSUPPORT: i32 = 93;
    /// Socket type not supported.
    pub const ESOCKTNOSUPPORT: i32 = 94;
    /// Operation not supported.
    pub const ENOTSUP: i32 = 95;
    /// Address family not supported.
    pub const EAFNOSUPPORT: i32 = 97;
    /// Address already in use.
    pub const EADDRINUSE: i32 = 98;
    /// Cannot assign requested address.
    pub const EADDRNOTAVAIL: i32 = 99;
    /// Network is down.
    pub const ENETDOWN: i32 = 100;
    /// Network is unreachable.
    pub const ENETUNREACH: i32 = 101;
    /// Connection aborted.
    pub const ECONNABORTED: i32 = 103;
    /// Connection reset.
    pub const ECONNRESET: i32 = 104;
    /// No buffer space available.
    pub const ENOBUFS: i32 = 105;
    /// Transport endpoint is already connected.
    pub const EISCONN: i32 = 106;
    /// Transport endpoint is not connected.
    pub const ENOTCONN: i32 = 107;
    /// Connection timed out.
    pub const ETIMEDOUT: i32 = 110;
    /// Connection refused.
    pub const ECONNREFUSED: i32 = 111;
    /// Host is unreachable.
    pub const EHOSTUNREACH: i32 = 113;
    /// Operation already in progress.
    pub const EALREADY: i32 = 114;
    /// Operation now in progress.
    pub const EINPROGRESS: i32 = 115;

    /// Translate a host errno value into the aarch64 Linux guest errno.
    ///
    /// On Linux both numbers are already the same. On Darwin the numeric
    /// values differ, so guest-visible errors must be translated or a macOS
    /// host returns Darwin numbers to Linux programs.
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    pub fn from_host(code: i32) -> i32 {
        if code == libc::EPERM { return EPERM; }
        if code == libc::ENOENT { return ENOENT; }
        if code == libc::ESRCH { return ESRCH; }
        if code == libc::EINTR { return EINTR; }
        if code == libc::EIO { return EIO; }
        if code == libc::ENXIO { return ENXIO; }
        if code == libc::E2BIG { return E2BIG; }
        if code == libc::ENOEXEC { return ENOEXEC; }
        if code == libc::EBADF { return EBADF; }
        if code == libc::ECHILD { return ECHILD; }
        if code == libc::EAGAIN { return EAGAIN; }
        if code == libc::ENOMEM { return ENOMEM; }
        if code == libc::EACCES { return EACCES; }
        if code == libc::EFAULT { return EFAULT; }
        if code == libc::EEXIST { return EEXIST; }
        if code == libc::EXDEV { return EXDEV; }
        if code == libc::ENODEV { return ENODEV; }
        if code == libc::ENOTDIR { return ENOTDIR; }
        if code == libc::EISDIR { return EISDIR; }
        if code == libc::EINVAL { return EINVAL; }
        if code == libc::EMFILE { return EMFILE; }
        if code == libc::ENOTTY { return ENOTTY; }
        if code == libc::EFBIG { return EFBIG; }
        if code == libc::ENOSPC { return ENOSPC; }
        if code == libc::ESPIPE { return ESPIPE; }
        if code == libc::EROFS { return EROFS; }
        if code == libc::EPIPE { return EPIPE; }
        if code == libc::ERANGE { return ERANGE; }
        if code == libc::ENOSYS { return ENOSYS; }
        if code == libc::ENOTEMPTY { return ENOTEMPTY; }
        if code == libc::ELOOP { return ELOOP; }
        if code == libc::ENODATA { return ENODATA; }
        if code == libc::ENOTSOCK { return ENOTSOCK; }
        if code == libc::EDESTADDRREQ { return EDESTADDRREQ; }
        if code == libc::EMSGSIZE { return EMSGSIZE; }
        if code == libc::EPROTOTYPE { return EPROTOTYPE; }
        if code == libc::ENOPROTOOPT { return ENOPROTOOPT; }
        if code == libc::EPROTONOSUPPORT { return EPROTONOSUPPORT; }
        if code == libc::ESOCKTNOSUPPORT { return ESOCKTNOSUPPORT; }
        if code == libc::ENOTSUP || code == libc::EOPNOTSUPP { return ENOTSUP; }
        if code == libc::EAFNOSUPPORT { return EAFNOSUPPORT; }
        if code == libc::EADDRINUSE { return EADDRINUSE; }
        if code == libc::EADDRNOTAVAIL { return EADDRNOTAVAIL; }
        if code == libc::ENETDOWN { return ENETDOWN; }
        if code == libc::ENETUNREACH { return ENETUNREACH; }
        if code == libc::ECONNABORTED { return ECONNABORTED; }
        if code == libc::ECONNRESET { return ECONNRESET; }
        if code == libc::ENOBUFS { return ENOBUFS; }
        if code == libc::EISCONN { return EISCONN; }
        if code == libc::ENOTCONN { return ENOTCONN; }
        if code == libc::ETIMEDOUT { return ETIMEDOUT; }
        if code == libc::ECONNREFUSED { return ECONNREFUSED; }
        if code == libc::EHOSTUNREACH { return EHOSTUNREACH; }
        if code == libc::EALREADY { return EALREADY; }
        if code == libc::EINPROGRESS { return EINPROGRESS; }
        EIO
    }

    /// Host errno passthrough on Linux, where guest and host values match.
    #[cfg(not(any(target_os = "macos", target_os = "ios")))]
    pub fn from_host(code: i32) -> i32 {
        code
    }
}

/// aarch64 Linux system call numbers implemented by the runtime.
pub mod nr {
    /// `setxattr`.
    pub const SETXATTR: u64 = 5;
    /// `lsetxattr`.
    pub const LSETXATTR: u64 = 6;
    /// `fsetxattr`.
    pub const FSETXATTR: u64 = 7;
    /// `getxattr`.
    pub const GETXATTR: u64 = 8;
    /// `lgetxattr`.
    pub const LGETXATTR: u64 = 9;
    /// `fgetxattr`.
    pub const FGETXATTR: u64 = 10;
    /// `listxattr`.
    pub const LISTXATTR: u64 = 11;
    /// `llistxattr`.
    pub const LLISTXATTR: u64 = 12;
    /// `flistxattr`.
    pub const FLISTXATTR: u64 = 13;
    /// `removexattr`.
    pub const REMOVEXATTR: u64 = 14;
    /// `lremovexattr`.
    pub const LREMOVEXATTR: u64 = 15;
    /// `fremovexattr`.
    pub const FREMOVEXATTR: u64 = 16;
    /// `dup`.
    pub const DUP: u64 = 23;
    /// `dup3`.
    pub const DUP3: u64 = 24;
    /// `fcntl`.
    pub const FCNTL: u64 = 25;
    /// `flock`.
    pub const FLOCK: u64 = 32;
    /// `mkdirat`.
    pub const MKDIRAT: u64 = 34;
    /// `unlinkat`.
    pub const UNLINKAT: u64 = 35;
    /// `symlinkat`.
    pub const SYMLINKAT: u64 = 36;
    /// `linkat`.
    pub const LINKAT: u64 = 37;
    /// `renameat`.
    pub const RENAMEAT: u64 = 38;
    /// `faccessat`.
    pub const FACESSAT: u64 = 48;
    /// `fchmod`.
    pub const FCHMOD: u64 = 52;
    /// `fchmodat`.
    pub const FCHMODAT: u64 = 53;
    /// `fchownat`.
    pub const FCHOWNAT: u64 = 54;
    /// `fchown`.
    pub const FCHOWN: u64 = 55;
    /// `openat`.
    pub const OPENAT: u64 = 56;
    /// `close`.
    pub const CLOSE: u64 = 57;
    /// `pipe2`.
    pub const PIPE2: u64 = 59;
    /// `getdents64`.
    pub const GETDENTS64: u64 = 61;
    /// `lseek`.
    pub const LSEEK: u64 = 62;
    /// `read`.
    pub const READ: u64 = 63;
    /// `write`.
    pub const WRITE: u64 = 64;
    /// `readv`.
    pub const READV: u64 = 65;
    /// `writev`.
    pub const WRITEV: u64 = 66;
    /// `pread64`.
    pub const PREAD64: u64 = 67;
    /// `pwrite64`.
    pub const PWRITE64: u64 = 68;
    /// `ppoll`.
    pub const PPOLL: u64 = 73;
    /// `readlinkat`.
    pub const READLINKAT: u64 = 78;
    /// `newfstatat`.
    pub const NEWFSTATAT: u64 = 79;
    /// `fstat`.
    pub const FSTAT: u64 = 80;
    /// `fsync`.
    pub const FSYNC: u64 = 82;
    /// `fdatasync`.
    pub const FDATASYNC: u64 = 83;
    /// `utimensat`.
    pub const UTIMENSAT: u64 = 88;
    /// `exit`.
    pub const EXIT: u64 = 93;
    /// `exit_group`.
    pub const EXIT_GROUP: u64 = 94;
    /// `timerfd_create`.
    pub const TIMERFD_CREATE: u64 = 85;
    /// `timerfd_settime`.
    pub const TIMERFD_SETTIME: u64 = 86;
    /// `timerfd_gettime`.
    pub const TIMERFD_GETTIME: u64 = 87;
    /// `futex`.
    pub const FUTEX: u64 = 98;
    /// `nanosleep`.
    pub const NANOSLEEP: u64 = 101;
    /// `clock_gettime`.
    pub const CLOCK_GETTIME: u64 = 113;
    /// `clock_nanosleep`.
    pub const CLOCK_NANOSLEEP: u64 = 115;
    /// `sched_yield`.
    pub const SCHED_YIELD: u64 = 124;
    /// `kill`.
    pub const KILL: u64 = 129;
    /// `tgkill`.
    pub const TGKILL: u64 = 131;
    /// `sigaltstack`.
    pub const SIGALTSTACK: u64 = 132;
    /// `rt_sigaction`.
    pub const RT_SIGACTION: u64 = 134;
    /// `rt_sigprocmask`.
    pub const RT_SIGPROCMASK: u64 = 135;
    /// `rt_sigtimedwait`.
    pub const RT_SIGTIMEDWAIT: u64 = 137;
    /// `rt_sigreturn`.
    pub const RT_SIGRETURN: u64 = 139;
    /// `getpid`.
    pub const GETPID: u64 = 172;
    /// `gettid`.
    pub const GETTID: u64 = 178;
    /// `sysinfo`.
    pub const SYSINFO: u64 = 179;
    /// `socket`.
    pub const SOCKET: u64 = 198;
    /// `bind`.
    pub const BIND: u64 = 200;
    /// `listen`.
    pub const LISTEN: u64 = 201;
    /// `accept`.
    pub const ACCEPT: u64 = 202;
    /// `connect`.
    pub const CONNECT: u64 = 203;
    /// `getsockname`.
    pub const GETSOCKNAME: u64 = 204;
    /// `getpeername`.
    pub const GETPEERNAME: u64 = 205;
    /// `sendto`.
    pub const SENDTO: u64 = 206;
    /// `recvfrom`.
    pub const RECVFROM: u64 = 207;
    /// `setsockopt`.
    pub const SETSOCKOPT: u64 = 208;
    /// `getsockopt`.
    pub const GETSOCKOPT: u64 = 209;
    /// `shutdown`.
    pub const SHUTDOWN: u64 = 210;
    /// `sendmsg`.
    pub const SENDMSG: u64 = 211;
    /// `recvmsg`.
    pub const RECVMSG: u64 = 212;
    /// `brk`.
    pub const BRK: u64 = 214;
    /// `munmap`.
    pub const MUNMAP: u64 = 215;
    /// `mremap`.
    pub const MREMAP: u64 = 216;
    /// `clone`.
    pub const CLONE: u64 = 220;
    /// `mmap`.
    pub const MMAP: u64 = 222;
    /// `mprotect`.
    pub const MPROTECT: u64 = 226;
    /// `msync`.
    pub const MSYNC: u64 = 227;
    /// `madvise`.
    pub const MADVISE: u64 = 233;
    /// `accept4`.
    pub const ACCEPT4: u64 = 242;
    /// `execve`.
    pub const EXECVE: u64 = 221;
    /// `wait4`.
    pub const WAIT4: u64 = 260;
    /// `renameat2`.
    pub const RENAMEAT2: u64 = 276;
    /// `getrandom`.
    pub const GETRANDOM: u64 = 278;
    /// `statx`.
    pub const STATX: u64 = 291;
    /// `faccessat2`.
    pub const FACESSAT2: u64 = 439;
    /// `eventfd2`.
    pub const EVENTFD2: u64 = 19;
    /// `epoll_create1`.
    pub const EPOLL_CREATE1: u64 = 20;
    /// `epoll_ctl`.
    pub const EPOLL_CTL: u64 = 21;
    /// `epoll_pwait` (aarch64's `epoll_wait` entry point).
    pub const EPOLL_PWAIT: u64 = 22;
    /// `getcwd`.
    pub const GETCWD: u64 = 17;
    /// `ioctl`.
    pub const IOCTL: u64 = 29;
    /// `statfs`.
    pub const STATFS: u64 = 43;
    /// `fstatfs`.
    pub const FSTATFS: u64 = 44;
    /// `ftruncate`.
    pub const FTRUNCATE: u64 = 46;
    /// `fallocate`.
    pub const FALLOCATE: u64 = 47;
    /// `chdir`.
    pub const CHDIR: u64 = 49;
    /// `fchdir`.
    pub const FCHDIR: u64 = 50;
    /// `set_tid_address`.
    pub const SET_TID_ADDRESS: u64 = 96;
    /// `set_robust_list`.
    pub const SET_ROBUST_LIST: u64 = 99;
    /// `clock_getres`.
    pub const CLOCK_GETRES: u64 = 114;
    /// `sched_getaffinity`.
    pub const SCHED_GETAFFINITY: u64 = 123;
    /// `setgid`.
    pub const SETGID: u64 = 144;
    /// `setuid`.
    pub const SETUID: u64 = 146;
    /// `setresuid`.
    pub const SETRESUID: u64 = 147;
    /// `setresgid`.
    pub const SETRESGID: u64 = 149;
    /// `setpgid`.
    pub const SETPGID: u64 = 154;
    /// `getpgid`.
    pub const GETPGID: u64 = 155;
    /// `setsid`.
    pub const SETSID: u64 = 157;
    /// `uname`.
    pub const UNAME: u64 = 160;
    /// `umask`.
    pub const UMASK: u64 = 166;
    /// `prctl`.
    pub const PRCTL: u64 = 167;
    /// `getppid`.
    pub const GETPPID: u64 = 173;
    /// `getuid`.
    pub const GETUID: u64 = 174;
    /// `geteuid`.
    pub const GETEUID: u64 = 175;
    /// `getgid`.
    pub const GETGID: u64 = 176;
    /// `getegid`.
    pub const GETEGID: u64 = 177;
    /// `socketpair`.
    pub const SOCKETPAIR: u64 = 199;
    /// `prlimit64`.
    pub const PRLIMIT64: u64 = 261;
    /// `eventfd` (legacy spelling; aarch64 routes it to `eventfd2`).
    pub const EVENTFD: u64 = EVENTFD2;
    /// `rseq`.
    pub const RSEQ: u64 = 293;
}

/// `AT_FDCWD`, the `openat` dirfd meaning the current directory.
pub const AT_FDCWD: i32 = -100;

/// `F_DUPFD`: duplicate a descriptor to the lowest free slot at or above the
/// argument.
pub const F_DUPFD: i32 = 0;
/// `F_GETFD`: read per-descriptor flags.
pub const F_GETFD: i32 = 1;
/// `F_SETFD`: set per-descriptor flags.
pub const F_SETFD: i32 = 2;
/// `F_GETFL`: read file status flags.
pub const F_GETFL: i32 = 3;
/// `F_SETFL`: set file status flags.
pub const F_SETFL: i32 = 4;
/// `F_DUPFD_CLOEXEC`: duplicate a descriptor above the argument with close-on-exec.
pub const F_DUPFD_CLOEXEC: i32 = 1030;

/// `AT_SYMLINK_NOFOLLOW`: do not follow a final symlink.
pub const AT_SYMLINK_NOFOLLOW: i32 = 0x100;
/// `AT_REMOVEDIR`: `unlinkat` removes a directory.
pub const AT_REMOVEDIR: i32 = 0x200;
/// `AT_SYMLINK_FOLLOW`: `linkat` follows a symlink source.
pub const AT_SYMLINK_FOLLOW: i32 = 0x400;
/// `AT_NO_AUTOMOUNT`: accepted and ignored for `statx`/`fstatat`.
pub const AT_NO_AUTOMOUNT: i32 = 0x800;
/// `AT_EMPTY_PATH`: an empty path names the dirfd itself.
pub const AT_EMPTY_PATH: i32 = 0x1000;

/// `STATX_BASIC_STATS`, the fields the runtime fills.
pub const STATX_BASIC_STATS: u32 = 0x7ff;

/// `UTIME_NOW`: set the timestamp to the current time.
pub const UTIME_NOW: i64 = (1 << 30) - 1;
/// `UTIME_OMIT`: leave the timestamp unchanged.
pub const UTIME_OMIT: i64 = (1 << 30) - 2;

/// Largest single guest I/O transfer.
pub const MAX_IO_LEN: u64 = 1 << 20;

/// Longest guest path accepted.
pub const MAX_PATH_LEN: usize = 4096;

/// `CLOCK_REALTIME`.
pub const CLOCK_REALTIME: i32 = 0;
/// `CLOCK_MONOTONIC`.
pub const CLOCK_MONOTONIC: i32 = 1;
/// `CLOCK_PROCESS_CPUTIME_ID`.
pub const CLOCK_PROCESS_CPUTIME_ID: i32 = 2;
/// `CLOCK_THREAD_CPUTIME_ID`.
pub const CLOCK_THREAD_CPUTIME_ID: i32 = 3;
/// `CLOCK_MONOTONIC_RAW`.
pub const CLOCK_MONOTONIC_RAW: i32 = 4;
/// `CLOCK_REALTIME_COARSE`.
pub const CLOCK_REALTIME_COARSE: i32 = 5;
/// `CLOCK_MONOTONIC_COARSE`.
pub const CLOCK_MONOTONIC_COARSE: i32 = 6;
/// `CLOCK_BOOTTIME`.
pub const CLOCK_BOOTTIME: i32 = 7;

/// Clock IDs accepted by `clock_gettime` and `clock_getres`.
pub(super) fn clock_supported(clock: i32) -> bool {
    matches!(
        clock,
        CLOCK_REALTIME
            | CLOCK_MONOTONIC
            | CLOCK_PROCESS_CPUTIME_ID
            | CLOCK_THREAD_CPUTIME_ID
            | CLOCK_MONOTONIC_RAW
            | CLOCK_REALTIME_COARSE
            | CLOCK_MONOTONIC_COARSE
            | CLOCK_BOOTTIME
    )
}

/// The per-guest kernel services behind the syscall layer.
pub struct Kernel<H: Host> {
    /// Guest-rooted filesystem.
    pub vfs: Vfs,
    /// Host bridges.
    pub host: H,
    /// In-memory namespace for AF_UNIX sockets.
    unix: crate::unix::UnixNamespace,
    /// Processes created by clone/fork, including unreaped zombies.
    processes: ProcessTable,
    /// Next candidate process identifier; starts above the root pid range.
    next_pid: Pid,
    /// Root processes seen by dispatch (the process passed to run_slice).
    active_externals: BTreeSet<Pid>,
    /// Round-robin cursor for the process table scheduler.
    schedule_cursor: Pid,
    /// Whether the process table gets the next instruction when the root
    /// process also has a runnable thread.
    pub(crate) table_turn: bool,
    /// Number of threads parked in blocking `ppoll`.
    pub(crate) poll_waiters: usize,
    /// Number of threads parked in blocking `read`.
    pub(crate) read_waiters: usize,
    /// Instructions until the next readiness check for parked waiters.
    pub(crate) poll_check_countdown: u32,
    boot: Instant,
    boot_epoch: u64,
}

impl<H: Host> Kernel<H> {
    /// Creates a kernel over `vfs` and `host`.
    pub fn new(vfs: Vfs, host: H) -> Self {
        let boot_epoch = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        Self {
            vfs,
            host,
            unix: crate::unix::UnixNamespace::new(),
            processes: ProcessTable::new(),
            next_pid: 1000,
            active_externals: BTreeSet::new(),
            schedule_cursor: 0,
            table_turn: false,
            poll_waiters: 0,
            read_waiters: 0,
            poll_check_countdown: 0,
            boot: Instant::now(),
            boot_epoch,
        }
    }

    /// Looks up a process created by clone/fork.
    pub fn process(&self, pid: Pid) -> Option<&Process> {
        self.processes.get(pid)
    }

    /// Number of processes created by clone/fork, zombies included.
    pub fn process_count(&self) -> usize {
        self.processes.len()
    }

    /// Total guest memory and free bytes from the eager page cap and live pages.
    pub(super) fn guest_memory_bytes(&self, process: &Process) -> (u64, u64) {
        let total = (MAX_MAPPED_PAGES as u64).saturating_mul(PAGE_SIZE);
        let mut used_pages = process.memory.mapped_pages();
        for (pid, child) in self.processes.iter() {
            if pid != process.pid() {
                used_pages = used_pages.saturating_add(child.memory.mapped_pages());
            }
        }
        let used = (used_pages as u64).saturating_mul(PAGE_SIZE).min(total);
        (total, total - used)
    }

    /// Number of live guest processes, counting the current process once.
    pub(super) fn guest_process_count(&self, process: &Process) -> u32 {
        let count = self.processes.len() + usize::from(!self.processes.contains_key(process.pid()));
        count.min(u32::MAX as usize) as u32
    }

    /// Refreshes the synthetic `/proc` view from guest process state.
    fn sync_proc_state(&self, process: &Process) {
        self.vfs.update_proc(process.proc_snapshot());
        let snapshots: Vec<_> = self
            .processes
            .iter()
            .map(|(_, child)| child.proc_snapshot())
            .collect();
        for snapshot in snapshots {
            self.vfs.update_proc(snapshot);
        }
        self.vfs.set_proc_current(process.pid());
        let (total, free) = self.guest_memory_bytes(process);
        self.vfs.update_proc_system(vfs::ProcSystem {
            mem_total_bytes: total,
            mem_free_bytes: free,
            mem_available_bytes: free,
            uptime_secs: self.boot.elapsed().as_secs(),
            boot_epoch_secs: self.boot_epoch,
            processes: self.guest_process_count(process),
        });
    }

    /// Executes the syscall described by the current thread's registers.
    pub fn dispatch(&mut self, process: &mut Process) -> DispatchOutcome {
        if !process.in_table() {
            self.active_externals.insert(process.pid());
        }
        self.sync_proc_state(process);
        let (number, args) = {
            let cpu = &process.current_thread().cpu;
            (
                cpu.x[8],
                [cpu.x[0], cpu.x[1], cpu.x[2], cpu.x[3], cpu.x[4], cpu.x[5]],
            )
        };

        if number == nr::EXIT_GROUP {
            // Dropping the descriptors releases every advisory lock their open
            // file descriptions hold.
            process.fds.close_all();
            process.request_exit(args[0] as i32);
            if process.note_exit_once() {
                self.process_exited(process.pid());
            }
            return DispatchOutcome::Exit(process.exit_status().unwrap_or(0));
        }

        let result = match number {
            nr::EXIT => {
                let outcome = exit_thread(process, args[0] as i32);
                if matches!(outcome, DispatchOutcome::Exit(_)) && process.note_exit_once() {
                    self.process_exited(process.pid());
                }
                return outcome;
            }
            nr::GETTID => self.sys_gettid(process),
            nr::SCHED_YIELD => self.sys_sched_yield(process),
            nr::CLONE => self.sys_clone(
                process,
                args[0],
                args[1],
                args[2],
                args[3],
                args[4],
            ),
            nr::FUTEX => self.sys_futex(
                process,
                args[0],
                args[1] as i32,
                args[2] as u32,
                args[3],
                args[4],
                args[5] as u32,
            ),
            nr::WAIT4 => self.sys_wait4(
                process,
                args[0] as i32,
                args[1],
                args[2] as i32,
                args[3],
            ),
            nr::EXECVE => match self.sys_execve(process, args[0], args[1], args[2]) {
                Ok(()) => {
                    // The new image's initial registers are already in place;
                    // execve does not return to the old syscall site.
                    process.deliver_pending_signals();
                    return DispatchOutcome::Continue;
                }
                Err(errno) => -(errno as i64),
            },
            nr::NANOSLEEP => self.sys_nanosleep(process, args[0], args[1]),
            nr::CLOCK_NANOSLEEP => self.sys_clock_nanosleep(
                process,
                args[0] as i32,
                args[1] as i32,
                args[2],
                args[3],
            ),
            nr::KILL => self.sys_kill(process, args[0] as i32, args[1] as i32),
            nr::TGKILL => self.sys_tgkill(
                process,
                args[0] as i32,
                args[1] as i32,
                args[2] as i32,
            ),
            nr::SIGALTSTACK => self.sys_sigaltstack(process, args[0], args[1]),
            nr::RT_SIGACTION => {
                self.sys_rt_sigaction(process, args[0] as i32, args[1], args[2], args[3])
            }
            nr::RT_SIGPROCMASK => {
                self.sys_rt_sigprocmask(process, args[0] as i32, args[1], args[2], args[3])
            }
            nr::RT_SIGTIMEDWAIT => {
                self.sys_rt_sigtimedwait(process, args[0], args[1], args[2], args[3])
            }
            nr::RT_SIGRETURN => match self.sys_rt_sigreturn(process) {
                Some(result) => result,
                // The frame restored every register, x0 included: do not
                // clobber it with a return value.
                None => {
                    process.deliver_pending_signals();
                    return DispatchOutcome::Continue;
                }
            },
            nr::MMAP => self.sys_mmap(
                process,
                args[0],
                args[1],
                args[2] as i32,
                args[3] as i32,
                args[4] as i32,
                args[5],
            ),
            nr::MUNMAP => self.sys_munmap(process, args[0], args[1]),
            nr::MREMAP => self.sys_mremap(
                process,
                args[0],
                args[1],
                args[2],
                args[3] as i32,
                args[4],
            ),
            nr::MPROTECT => self.sys_mprotect(process, args[0], args[1], args[2] as i32),
            nr::MSYNC => self.sys_msync(process, args[0], args[1], args[2] as i32),
            nr::MADVISE => self.sys_madvise(process, args[0], args[1], args[2] as i32),
            nr::DUP => self.sys_dup(process, args[0] as i32),
            nr::DUP3 => self.sys_dup3(process, args[0] as i32, args[1] as i32, args[2] as i32),
            nr::PIPE2 => self.sys_pipe2(process, args[0], args[1] as i32),
            nr::GETDENTS64 => self.sys_getdents64(process, args[0] as i32, args[1], args[2]),
            nr::PREAD64 => self.sys_pread64(
                process,
                args[0] as i32,
                args[1],
                args[2],
                args[3] as i64,
            ),
            nr::PWRITE64 => self.sys_pwrite64(
                process,
                args[0] as i32,
                args[1],
                args[2],
                args[3] as i64,
            ),
            nr::LSEEK => self.sys_lseek(process, args[0] as i32, args[1] as i64, args[2] as i32),
            nr::FTRUNCATE => self.sys_ftruncate(process, args[0] as i32, args[1] as i64),
            nr::FSYNC | nr::FDATASYNC => self.sys_sync(process, args[0] as i32),
            nr::FACESSAT | nr::FACESSAT2 => self.sys_faccessat(
                process,
                args[0] as i32,
                args[1],
                args[2] as i32,
                args[3] as i32,
            ),
            nr::PPOLL => self.sys_ppoll(
                process,
                args[0],
                args[1],
                args[2],
                args[3],
                args[4],
            ),
            nr::EVENTFD2 => self.sys_eventfd2(process, args[0], args[1] as i32),
            nr::EPOLL_CREATE1 => self.sys_epoll_create1(process, args[0] as i32),
            nr::EPOLL_CTL => self.sys_epoll_ctl(
                process,
                args[0] as i32,
                args[1] as i32,
                args[2] as i32,
                args[3],
            ),
            nr::EPOLL_PWAIT => self.sys_epoll_pwait(
                process,
                args[0] as i32,
                args[1],
                args[2] as i32,
                args[3] as i32,
                args[4],
                args[5],
            ),
            nr::TIMERFD_CREATE => {
                self.sys_timerfd_create(process, args[0] as i32, args[1] as i32)
            }
            nr::TIMERFD_SETTIME => self.sys_timerfd_settime(
                process,
                args[0] as i32,
                args[1] as i32,
                args[2],
                args[3],
            ),
            nr::TIMERFD_GETTIME => {
                self.sys_timerfd_gettime(process, args[0] as i32, args[1])
            }
            nr::SOCKET => {
                self.sys_socket(process, args[0] as i32, args[1] as i32, args[2] as i32)
            }
            nr::BIND => self.sys_bind(process, args[0] as i32, args[1], args[2] as i32),
            nr::LISTEN => self.sys_listen(process, args[0] as i32, args[1] as i32),
            nr::ACCEPT => self.sys_accept(process, args[0] as i32, args[1], args[2], 0),
            nr::ACCEPT4 => {
                self.sys_accept(process, args[0] as i32, args[1], args[2], args[3] as i32)
            }
            nr::CONNECT => {
                self.sys_connect(process, args[0] as i32, args[1], args[2] as i32)
            }
            nr::GETSOCKNAME => {
                self.sys_getsockname(process, args[0] as i32, args[1], args[2])
            }
            nr::GETPEERNAME => {
                self.sys_getpeername(process, args[0] as i32, args[1], args[2])
            }
            nr::SENDTO => self.sys_sendto(
                process,
                args[0] as i32,
                args[1],
                args[2],
                args[3] as i32,
                args[4],
                args[5] as i32,
            ),
            nr::RECVFROM => self.sys_recvfrom(
                process,
                args[0] as i32,
                args[1],
                args[2],
                args[3] as i32,
                args[4],
                args[5],
            ),
            nr::SETSOCKOPT => self.sys_setsockopt(
                process,
                args[0] as i32,
                args[1] as i32,
                args[2] as i32,
                args[3],
                args[4] as i32,
            ),
            nr::GETSOCKOPT => self.sys_getsockopt(
                process,
                args[0] as i32,
                args[1] as i32,
                args[2] as i32,
                args[3],
                args[4],
            ),
            nr::SHUTDOWN => self.sys_shutdown(process, args[0] as i32, args[1] as i32),
            nr::SENDMSG => {
                self.sys_sendmsg(process, args[0] as i32, args[1], args[2] as i32)
            }
            nr::RECVMSG => {
                self.sys_recvmsg(process, args[0] as i32, args[1], args[2] as i32)
            }
            nr::GETRANDOM => self.sys_getrandom(process, args[0], args[1], args[2] as i32),
            nr::WRITE => self.sys_write(process, args[0] as i32, args[1], args[2]),
            nr::READ => self.sys_read(process, args[0] as i32, args[1], args[2]),
            nr::WRITEV => {
                self.sys_writev(process, args[0] as i32, args[1], args[2] as i64)
            }
            nr::READV => self.sys_readv(process, args[0] as i32, args[1], args[2] as i64),
            nr::CLOSE => sys_close(process, args[0] as i32),
            nr::OPENAT => self.sys_openat(
                process,
                args[0] as i32,
                args[1],
                args[2] as i32,
                args[3] as u32,
            ),
            nr::GETPID => process.pid() as i64,
            nr::BRK => sys_brk(process, args[0]),
            nr::CLOCK_GETTIME => self.sys_clock_gettime(process, args[0] as i32, args[1]),

            nr::MKDIRAT => self.sys_mkdirat(process, args[0] as i32, args[1], args[2] as u32),
            nr::UNLINKAT => {
                self.sys_unlinkat(process, args[0] as i32, args[1], args[2] as i32)
            }
            nr::SYMLINKAT => {
                self.sys_symlinkat(process, args[0], args[1] as i32, args[2])
            }
            nr::LINKAT => self.sys_linkat(
                process,
                args[0] as i32,
                args[1],
                args[2] as i32,
                args[3],
                args[4] as i32,
            ),
            nr::RENAMEAT => self.sys_renameat(
                process,
                args[0] as i32,
                args[1],
                args[2] as i32,
                args[3],
                0,
            ),
            nr::RENAMEAT2 => self.sys_renameat(
                process,
                args[0] as i32,
                args[1],
                args[2] as i32,
                args[3],
                args[4] as i32,
            ),
            nr::FCHMOD => self.sys_fchmod(process, args[0] as i32, args[1] as u32),
            nr::FCHMODAT => {
                self.sys_fchmodat(process, args[0] as i32, args[1], args[2] as u32)
            }
            nr::FCHOWN => {
                self.sys_fchown(process, args[0] as i32, args[1] as u32, args[2] as u32)
            }
            nr::FCHOWNAT => self.sys_fchownat(
                process,
                args[0] as i32,
                args[1],
                args[2] as u32,
                args[3] as u32,
                args[4] as i32,
            ),
            nr::READLINKAT => {
                self.sys_readlinkat(process, args[0] as i32, args[1], args[2], args[3])
            }
            nr::NEWFSTATAT => self.sys_fstatat(
                process,
                args[0] as i32,
                args[1],
                args[2],
                args[3] as i32,
            ),
            nr::FSTAT => self.sys_fstat(process, args[0] as i32, args[1]),
            nr::STATX => self.sys_statx(
                process,
                args[0] as i32,
                args[1],
                args[2] as i32,
                args[3] as u32,
                args[4],
            ),
            nr::UTIMENSAT => {
                self.sys_utimensat(process, args[0] as i32, args[1], args[2], args[3] as i32)
            }

            nr::FCNTL => self.sys_fcntl(process, args[0] as i32, args[1] as i32, args[2]),
            nr::FLOCK => self.sys_flock(process, args[0] as i32, args[1] as i32),

            nr::SETXATTR => self.sys_setxattr(
                process, args[0], args[1], args[2], args[3], args[4] as i32, true,
            ),
            nr::LSETXATTR => self.sys_setxattr(
                process, args[0], args[1], args[2], args[3], args[4] as i32, false,
            ),
            nr::FSETXATTR => self.sys_fsetxattr(
                process,
                args[0] as i32,
                args[1],
                args[2],
                args[3],
                args[4] as i32,
            ),
            nr::GETXATTR => {
                self.sys_getxattr(process, args[0], args[1], args[2], args[3], true)
            }
            nr::LGETXATTR => {
                self.sys_getxattr(process, args[0], args[1], args[2], args[3], false)
            }
            nr::FGETXATTR => self.sys_fgetxattr(
                process,
                args[0] as i32,
                args[1],
                args[2],
                args[3],
            ),
            nr::LISTXATTR => self.sys_listxattr(process, args[0], args[1], args[2], true),
            nr::LLISTXATTR => self.sys_listxattr(process, args[0], args[1], args[2], false),
            nr::FLISTXATTR => {
                self.sys_flistxattr(process, args[0] as i32, args[1], args[2])
            }
            nr::REMOVEXATTR => self.sys_removexattr(process, args[0], args[1], true),
            nr::LREMOVEXATTR => self.sys_removexattr(process, args[0], args[1], false),
            nr::FREMOVEXATTR => {
                self.sys_fremovexattr(process, args[0] as i32, args[1])
            }

            nr::GETUID => self.sys_getuid(),
            nr::GETEUID => self.sys_geteuid(),
            nr::GETGID => self.sys_getgid(),
            nr::GETEGID => self.sys_getegid(),
            nr::GETPPID => self.sys_getppid(process),
            nr::GETPGID => self.sys_getpgid(process, args[0] as i32),
            nr::SETPGID => self.sys_setpgid(process, args[0] as i32, args[1] as i32),
            nr::SETSID => self.sys_setsid(process),
            nr::SETUID => self.sys_setuid(args[0] as u32),
            nr::SETGID => self.sys_setgid(args[0] as u32),
            nr::SETRESUID => self.sys_setresuid(
                process,
                args[0] as u32,
                args[1] as u32,
                args[2] as u32,
            ),
            nr::SETRESGID => self.sys_setresgid(
                process,
                args[0] as u32,
                args[1] as u32,
                args[2] as u32,
            ),
            nr::UMASK => self.sys_umask(process, args[0] as u32),
            nr::UNAME => self.sys_uname(process, args[0]),
            nr::SYSINFO => self.sys_sysinfo(process, args[0]),
            nr::PRCTL => self.sys_prctl(
                process,
                args[0] as i32,
                args[1],
                args[2],
                args[3],
                args[4],
            ),
            nr::SET_TID_ADDRESS => self.sys_set_tid_address(process, args[0]),
            nr::SET_ROBUST_LIST => self.sys_set_robust_list(args[0], args[1]),
            nr::RSEQ => self.sys_rseq(args[0], args[1], args[2], args[3]),
            nr::SCHED_GETAFFINITY => {
                self.sys_sched_getaffinity(process, args[0] as i32, args[1], args[2])
            }
            nr::PRLIMIT64 => self.sys_prlimit64(
                process,
                args[0] as i32,
                args[1],
                args[2],
                args[3],
            ),
            nr::GETCWD => self.sys_getcwd(process, args[0], args[1]),
            nr::CHDIR => self.sys_chdir(process, args[0]),
            nr::FCHDIR => self.sys_fchdir(process, args[0] as i32),
            nr::STATFS => self.sys_statfs(process, args[0], args[1]),
            nr::FSTATFS => self.sys_fstatfs(process, args[0] as i32, args[1]),
            nr::IOCTL => self.sys_ioctl(process, args[0] as i32, args[1], args[2]),
            nr::FALLOCATE => self.sys_fallocate(
                process,
                args[0] as i32,
                args[1] as i32,
                args[2] as i64,
                args[3] as i64,
            ),
            nr::CLOCK_GETRES => self.sys_clock_getres(process, args[0] as i32, args[1]),
            nr::SOCKETPAIR => {
                self.sys_socketpair(process, args[0] as i32, args[1] as i32, args[2] as i32, args[3])
            }

            _ => -(errno::ENOSYS) as i64,
        };

        process.current_thread_mut().cpu.x[0] = result as u64;
        process.deliver_pending_signals();
        DispatchOutcome::Continue
    }

    fn sys_write(&mut self, process: &mut Process, fd: i32, buffer: u64, count: u64) -> i64 {
        if count > MAX_IO_LEN {
            return -(errno::EINVAL) as i64;
        }
        let mut data = vec![0u8; count as usize];
        if process.memory.read(buffer, &mut data).is_err() {
            return -(errno::EFAULT) as i64;
        }
        match self.write_fd_bytes(process, fd, &data) {
            Ok(written) => written as i64,
            Err(err) => -(io_errno(&err)) as i64,
        }
    }

    fn sys_read(&mut self, process: &mut Process, fd: i32, buffer: u64, count: u64) -> i64 {
        if count > MAX_IO_LEN {
            return -(errno::EINVAL) as i64;
        }
        let mut data = vec![0u8; count as usize];
        let read = match self.read_fd_bytes(process, fd, &mut data) {
            Ok(read) => read,
            Err(err) if err.kind() == io::ErrorKind::WouldBlock
                && (process.in_table() || self.has_runnable_table()) =>
            {
                let thread = process.current_thread_mut();
                thread.read_wait = Some(crate::process::ReadWait { fd, buffer, count });
                thread.blocked = true;
                self.read_waiters += 1;
                self.poll_check_countdown = 1;
                return 0;
            }
            Err(err) => return -(io_errno(&err)) as i64,
        };
        if process.memory.write(buffer, &data[..read]).is_err() {
            return -(errno::EFAULT) as i64;
        }
        read as i64
    }

    fn sys_writev(
        &mut self,
        process: &mut Process,
        fd: i32,
        iov: u64,
        iovcnt: i64,
    ) -> i64 {
        let (iovs, total) = match read_iovecs(process, iov, iovcnt) {
            Ok(entries) => entries,
            Err(err) => return -(err as i64),
        };
        let data = match gather_iov(process, &iovs, total) {
            Ok(data) => data,
            Err(err) => return -(err as i64),
        };
        match self.write_fd_bytes(process, fd, &data) {
            Ok(written) => written as i64,
            Err(err) => -(io_errno(&err)) as i64,
        }
    }

    fn sys_readv(
        &mut self,
        process: &mut Process,
        fd: i32,
        iov: u64,
        iovcnt: i64,
    ) -> i64 {
        let (iovs, total) = match read_iovecs(process, iov, iovcnt) {
            Ok(entries) => entries,
            Err(err) => return -(err as i64),
        };
        let mut data = vec![0u8; total];
        let read = match self.read_fd_bytes(process, fd, &mut data) {
            Ok(read) => read,
            Err(err) => return -(io_errno(&err)) as i64,
        };
        let mut offset = 0usize;
        let mut remaining = read;
        for &(base, len) in &iovs {
            if remaining == 0 {
                break;
            }
            let take = remaining.min(len as usize);
            if take > 0 {
                if process
                    .memory
                    .write(base, &data[offset..offset + take])
                    .is_err()
                {
                    return -(errno::EFAULT) as i64;
                }
            }
            offset += take;
            remaining -= take;
        }
        read as i64
    }

    fn write_fd_bytes(
        &mut self,
        process: &mut Process,
        fd: i32,
        data: &[u8],
    ) -> io::Result<usize> {
        match process.fds.get_mut(fd) {
            Some(FileDescriptor::Stdout) => {
                self.host.write_stdout(data).map(|()| data.len())
            }
            Some(FileDescriptor::Stderr) => {
                self.host.write_stderr(data).map(|()| data.len())
            }
            Some(FileDescriptor::File(file)) => {
                let mut guard = lock_file(file);
                if !guard.is_audio_device() {
                    return guard.write_bytes(data);
                }
                if !guard.writable() {
                    return Err(io::Error::from_raw_os_error(errno::EBADF));
                }
                drop(guard);
                if data.len() % PCM_DEVICE_FRAME_BYTES != 0 {
                    return Err(io::Error::from(io::ErrorKind::InvalidInput));
                }
                if data.is_empty() {
                    return Ok(0);
                }
                let samples = data
                    .chunks_exact(2)
                    .map(|chunk| i16::from_le_bytes([chunk[0], chunk[1]]))
                    .collect::<Vec<_>>();
                self.host.play_audio(&samples).map(|()| data.len())
            }
            Some(FileDescriptor::PipeWrite(end)) => end.write(data),
            Some(FileDescriptor::Socket(socket)) => socket.write(data),
            Some(FileDescriptor::Unix(socket)) => socket.write(data, &self.unix),
            Some(FileDescriptor::EventFd(event)) => event.write(data),
            Some(FileDescriptor::TimerFd(_)) | Some(FileDescriptor::Epoll(_)) => {
                Err(io::Error::from(io::ErrorKind::InvalidInput))
            }
            Some(FileDescriptor::Stdin)
            | Some(FileDescriptor::PipeRead(_))
            | None => Err(io::Error::from_raw_os_error(errno::EBADF)),
        }
    }

    fn read_fd_bytes(
        &mut self,
        process: &mut Process,
        fd: i32,
        data: &mut [u8],
    ) -> io::Result<usize> {
        match process.fds.get_mut(fd) {
            Some(FileDescriptor::Stdin) => self.host.read_input(data),
            Some(FileDescriptor::File(file)) => {
                let mut guard = lock_file(file);
                if !guard.is_audio_device() {
                    return guard.read_bytes(data);
                }
                if !guard.readable() {
                    return Err(io::Error::from_raw_os_error(errno::EBADF));
                }
                drop(guard);
                if data.is_empty() {
                    return Ok(0);
                }
                // Only whole stereo S16LE frames (4 bytes) reach the host
                // bridge. The bridge returns `WouldBlock` when no capture is
                // queued, which `sys_read` parks on or reports as `EAGAIN`.
                if data.len() % PCM_DEVICE_FRAME_BYTES != 0 {
                    return Err(io::Error::from(io::ErrorKind::InvalidInput));
                }
                self.host.read_audio(data)
            }
            Some(FileDescriptor::PipeRead(end)) => end.read(data),
            Some(FileDescriptor::Socket(socket)) => socket.read(data),
            Some(FileDescriptor::Unix(socket)) => socket.read(data),
            Some(FileDescriptor::EventFd(event)) => event.read_into(data),
            Some(FileDescriptor::TimerFd(timer)) => timer.read_into(data),
            Some(FileDescriptor::Epoll(_)) => {
                Err(io::Error::from(io::ErrorKind::InvalidInput))
            }
            Some(FileDescriptor::Stdout)
            | Some(FileDescriptor::Stderr)
            | Some(FileDescriptor::PipeWrite(_))
            | None => Err(io::Error::from_raw_os_error(errno::EBADF)),
        }
    }

    fn sys_openat(
        &mut self,
        process: &mut Process,
        dirfd: i32,
        path_addr: u64,
        flags: i32,
        mode: u32,
    ) -> i64 {
        let (base, path) = match resolve_at(process, dirfd, path_addr) {
            Ok(target) => target,
            Err(errno) => return -(errno) as i64,
        };
        if path.to_string_lossy().ends_with("maps") {
            self.vfs
                .update_proc_maps(process.pid(), process.memory.maps_text());
        }
        let created = flags & 0o100 != 0
            && !self
                .vfs
                .resolve(&base, &path)
                .map(|resolved| resolved.host.exists())
                .unwrap_or(false);
        let file = match self.vfs.open(&base, &path, flags) {
            Ok(file) => file,
            Err(err) => return -(err.errno()) as i64,
        };
        if created {
            if let Err(err) = file.set_mode((mode & 0o7777) & !process.umask()) {
                return -(err.errno()) as i64;
            }
        }
        match process.fds.insert(FileDescriptor::File(std::sync::Arc::new(
            std::sync::Mutex::new(file),
        ))) {
            Ok(fd) => fd as i64,
            Err(err) => -(err.errno()) as i64,
        }
    }

    fn sys_clock_gettime(&self, process: &mut Process, clock: i32, timespec: u64) -> i64 {
        if !clock_supported(clock) {
            return -(errno::EINVAL) as i64;
        }
        let (seconds, nanos) = match clock {
            CLOCK_REALTIME | CLOCK_REALTIME_COARSE => {
                match SystemTime::now().duration_since(UNIX_EPOCH) {
                    Ok(duration) => (duration.as_secs() as i64, i64::from(duration.subsec_nanos())),
                    Err(_) => return -(errno::EINVAL) as i64,
                }
            }
            CLOCK_MONOTONIC
            | CLOCK_MONOTONIC_RAW
            | CLOCK_MONOTONIC_COARSE
            | CLOCK_BOOTTIME
            | CLOCK_PROCESS_CPUTIME_ID
            | CLOCK_THREAD_CPUTIME_ID => {
                let duration = self.boot.elapsed();
                (duration.as_secs() as i64, i64::from(duration.subsec_nanos()))
            }
            _ => return -(errno::EINVAL) as i64,
        };
        let mut buffer = [0u8; 16];
        buffer[..8].copy_from_slice(&seconds.to_le_bytes());
        buffer[8..].copy_from_slice(&nanos.to_le_bytes());
        if process.memory.write(timespec, &buffer).is_err() {
            return -(errno::EFAULT) as i64;
        }
        0
    }

    // -- VFS metadata calls ---------------------------------------------------

    fn sys_mkdirat(&mut self, process: &mut Process, dirfd: i32, path_addr: u64, mode: u32) -> i64 {
        let (base, path) = match resolve_at(process, dirfd, path_addr) {
            Ok(target) => target,
            Err(errno) => return -(errno) as i64,
        };
        match self.vfs.mkdirat(&base, &path, mode & !process.umask()) {
            Ok(()) => 0,
            Err(err) => -(err.errno()) as i64,
        }
    }

    fn sys_unlinkat(
        &mut self,
        process: &mut Process,
        dirfd: i32,
        path_addr: u64,
        flags: i32,
    ) -> i64 {
        if flags & !AT_REMOVEDIR != 0 {
            return -(errno::EINVAL) as i64;
        }
        let (base, path) = match resolve_at(process, dirfd, path_addr) {
            Ok(target) => target,
            Err(errno) => return -(errno) as i64,
        };
        let result = if flags & AT_REMOVEDIR != 0 {
            self.vfs.rmdirat(&base, &path)
        } else {
            self.vfs.unlinkat(&base, &path)
        };
        match result {
            Ok(()) => 0,
            Err(err) => -(err.errno()) as i64,
        }
    }

    fn sys_symlinkat(
        &mut self,
        process: &mut Process,
        target_addr: u64,
        newdirfd: i32,
        path_addr: u64,
    ) -> i64 {
        let target = match read_path(process, target_addr) {
            Ok(path) => path,
            Err(errno) => return -(errno) as i64,
        };
        let (base, path) = match resolve_at(process, newdirfd, path_addr) {
            Ok(target) => target,
            Err(errno) => return -(errno) as i64,
        };
        match self.vfs.symlinkat(&target, &base, &path) {
            Ok(()) => 0,
            Err(err) => -(err.errno()) as i64,
        }
    }

    fn sys_linkat(
        &mut self,
        process: &mut Process,
        olddirfd: i32,
        old_addr: u64,
        newdirfd: i32,
        new_addr: u64,
        flags: i32,
    ) -> i64 {
        if flags & !(AT_SYMLINK_FOLLOW | AT_EMPTY_PATH) != 0 {
            return -(errno::EINVAL) as i64;
        }
        let (old_base, old) = match resolve_at(process, olddirfd, old_addr) {
            Ok(target) => target,
            Err(errno) => return -(errno) as i64,
        };
        let (new_base, new) = match resolve_at(process, newdirfd, new_addr) {
            Ok(target) => target,
            Err(errno) => return -(errno) as i64,
        };
        match self.vfs.linkat(
            &old_base,
            &old,
            &new_base,
            &new,
            flags & AT_SYMLINK_FOLLOW != 0,
        ) {
            Ok(()) => 0,
            Err(err) => -(err.errno()) as i64,
        }
    }

    fn sys_renameat(
        &mut self,
        process: &mut Process,
        olddirfd: i32,
        old_addr: u64,
        newdirfd: i32,
        new_addr: u64,
        flags: i32,
    ) -> i64 {
        let rename_flags = match RenameFlags::from_linux(flags) {
            Ok(flags) => flags,
            Err(err) => return -(err.errno()) as i64,
        };
        let (old_base, old) = match resolve_at(process, olddirfd, old_addr) {
            Ok(target) => target,
            Err(errno) => return -(errno) as i64,
        };
        let (new_base, new) = match resolve_at(process, newdirfd, new_addr) {
            Ok(target) => target,
            Err(errno) => return -(errno) as i64,
        };
        match self
            .vfs
            .renameat2(&old_base, &old, &new_base, &new, rename_flags)
        {
            Ok(()) => 0,
            Err(err) => -(err.errno()) as i64,
        }
    }

    fn sys_fchmod(&mut self, process: &mut Process, fd: i32, mode: u32) -> i64 {
        match process.fds.get(fd) {
            Some(FileDescriptor::File(file)) => match lock_file(file).set_mode(mode) {
                Ok(()) => 0,
                Err(err) => -(err.errno()) as i64,
            },
            _ => -(errno::EBADF) as i64,
        }
    }

    fn sys_fchmodat(
        &mut self,
        process: &mut Process,
        dirfd: i32,
        path_addr: u64,
        mode: u32,
    ) -> i64 {
        let (base, path) = match resolve_at(process, dirfd, path_addr) {
            Ok(target) => target,
            Err(errno) => return -(errno) as i64,
        };
        match self.vfs.chmodat(&base, &path, mode) {
            Ok(()) => 0,
            Err(err) => -(err.errno()) as i64,
        }
    }

    fn sys_fchown(&mut self, process: &mut Process, fd: i32, uid: u32, gid: u32) -> i64 {
        let _ = (uid, gid);
        match process.fds.get(fd) {
            Some(FileDescriptor::File(file)) => match lock_file(file).clear_setid() {
                Ok(()) => 0,
                Err(err) => -(err.errno()) as i64,
            },
            _ => -(errno::EBADF) as i64,
        }
    }

    fn sys_fchownat(
        &mut self,
        process: &mut Process,
        dirfd: i32,
        path_addr: u64,
        uid: u32,
        gid: u32,
        flags: i32,
    ) -> i64 {
        if flags & !(AT_SYMLINK_NOFOLLOW | AT_EMPTY_PATH) != 0 {
            return -(errno::EINVAL) as i64;
        }
        let path = match read_path(process, path_addr) {
            Ok(path) => path,
            Err(errno) => return -(errno) as i64,
        };
        if path.as_os_str().is_empty() && flags & AT_EMPTY_PATH != 0 {
            return match process.fds.get(dirfd) {
                Some(FileDescriptor::File(file)) => match lock_file(file).clear_setid() {
                    Ok(()) => 0,
                    Err(err) => -(err.errno()) as i64,
                },
                _ => -(errno::EBADF) as i64,
            };
        }
        let base = match base_for(process, dirfd, &path) {
            Ok(base) => base,
            Err(errno) => return -(errno) as i64,
        };
        match self.vfs.chownat(
            &base,
            &path,
            uid_arg(uid),
            uid_arg(gid),
            flags & AT_SYMLINK_NOFOLLOW != 0,
        ) {
            Ok(()) => 0,
            Err(err) => -(err.errno()) as i64,
        }
    }

    fn sys_readlinkat(
        &mut self,
        process: &mut Process,
        dirfd: i32,
        path_addr: u64,
        buffer: u64,
        size: u64,
    ) -> i64 {
        let (base, path) = match resolve_at(process, dirfd, path_addr) {
            Ok(target) => target,
            Err(errno) => return -(errno) as i64,
        };
        match self.vfs.readlinkat(&base, &path) {
            Ok(target) => {
                let bytes = path_bytes(&target);
                let count = bytes.len().min(size as usize);
                if count > 0 && process.memory.write(buffer, &bytes[..count]).is_err() {
                    return -(errno::EFAULT) as i64;
                }
                count as i64
            }
            Err(err) => -(err.errno()) as i64,
        }
    }

    fn sys_fstatat(
        &mut self,
        process: &mut Process,
        dirfd: i32,
        path_addr: u64,
        stat_addr: u64,
        flags: i32,
    ) -> i64 {
        if flags & !(AT_SYMLINK_NOFOLLOW | AT_EMPTY_PATH | AT_NO_AUTOMOUNT) != 0 {
            return -(errno::EINVAL) as i64;
        }
        let path = match read_path(process, path_addr) {
            Ok(path) => path,
            Err(errno) => return -(errno) as i64,
        };
        let metadata = if path.as_os_str().is_empty() && flags & AT_EMPTY_PATH != 0 {
            fd_metadata(process, dirfd)
        } else {
            let base = match base_for(process, dirfd, &path) {
                Ok(base) => base,
                Err(errno) => return -(errno) as i64,
            };
            self.vfs
                .statat(&base, &path, flags & AT_SYMLINK_NOFOLLOW != 0)
                .map_err(|err| err.errno())
        };
        match metadata {
            Ok(metadata) => write_stat(process, stat_addr, &metadata),
            Err(errno) => -(errno) as i64,
        }
    }

    fn sys_fstat(&mut self, process: &mut Process, fd: i32, stat_addr: u64) -> i64 {
        match fd_metadata(process, fd) {
            Ok(metadata) => write_stat(process, stat_addr, &metadata),
            Err(errno) => -(errno) as i64,
        }
    }

    fn sys_statx(
        &mut self,
        process: &mut Process,
        dirfd: i32,
        path_addr: u64,
        flags: i32,
        mask: u32,
        buffer: u64,
    ) -> i64 {
        if flags & !(AT_SYMLINK_NOFOLLOW | AT_EMPTY_PATH | AT_NO_AUTOMOUNT) != 0 {
            return -(errno::EINVAL) as i64;
        }
        let _ = mask;
        let path = match read_path(process, path_addr) {
            Ok(path) => path,
            Err(errno) => return -(errno) as i64,
        };
        let metadata = if path.as_os_str().is_empty() && flags & AT_EMPTY_PATH != 0 {
            fd_metadata(process, dirfd)
        } else {
            let base = match base_for(process, dirfd, &path) {
                Ok(base) => base,
                Err(errno) => return -(errno) as i64,
            };
            self.vfs
                .statat(&base, &path, flags & AT_SYMLINK_NOFOLLOW != 0)
                .map_err(|err| err.errno())
        };
        match metadata {
            Ok(metadata) => {
                let bytes = statx_bytes(&metadata);
                if process.memory.write(buffer, &bytes).is_err() {
                    -(errno::EFAULT) as i64
                } else {
                    0
                }
            }
            Err(errno) => -(errno) as i64,
        }
    }

    fn sys_utimensat(
        &mut self,
        process: &mut Process,
        dirfd: i32,
        path_addr: u64,
        times_addr: u64,
        flags: i32,
    ) -> i64 {
        if flags & !AT_SYMLINK_NOFOLLOW != 0 {
            return -(errno::EINVAL) as i64;
        }
        let (atime, mtime) = match read_times(process, times_addr) {
            Ok(times) => times,
            Err(errno) => return -(errno) as i64,
        };
        if path_addr == 0 {
            return match process.fds.get(dirfd) {
                Some(FileDescriptor::File(file)) => match lock_file(file).set_times(atime, mtime) {
                    Ok(()) => 0,
                    Err(err) => -(err.errno()) as i64,
                },
                _ => -(errno::EBADF) as i64,
            };
        }
        let (base, path) = match resolve_at(process, dirfd, path_addr) {
            Ok(target) => target,
            Err(errno) => return -(errno) as i64,
        };
        match self
            .vfs
            .utimensat(&base, &path, atime, mtime, flags & AT_SYMLINK_NOFOLLOW != 0)
        {
            Ok(()) => 0,
            Err(err) => -(err.errno()) as i64,
        }
    }

    fn sys_fcntl(&mut self, process: &mut Process, fd: i32, command: i32, arg: u64) -> i64 {
        match command {
            F_DUPFD => match process.fds.dup_to(fd, arg as i32) {
                Ok(new) => new as i64,
                Err(err) => -(err.errno()) as i64,
            },
            F_GETFD => match process.fds.flags(fd) {
                Ok(flags) => flags as i64,
                Err(err) => -(err.errno()) as i64,
            },
            F_SETFD => match process.fds.set_flags(fd, arg as i32) {
                Ok(()) => 0,
                Err(err) => -(err.errno()) as i64,
            },
            F_DUPFD_CLOEXEC => match process.fds.dup_to(fd, arg as i32) {
                Ok(new) => match process.fds.set_flags(new, crate::process::FD_CLOEXEC) {
                    Ok(()) => new as i64,
                    Err(err) => {
                        let _ = process.fds.close(new);
                        -(err.errno()) as i64
                    }
                },
                Err(err) => -(err.errno()) as i64,
            },
            F_GETFL => match process.fds.get(fd) {
                Some(FileDescriptor::File(file)) => lock_file(file).status_flags() as i64,
                Some(FileDescriptor::Stdin) | Some(FileDescriptor::PipeRead(_)) => 0,
                Some(FileDescriptor::Stdout)
                | Some(FileDescriptor::Stderr)
                | Some(FileDescriptor::PipeWrite(_)) => 1,
                Some(FileDescriptor::Socket(_)) | Some(FileDescriptor::Unix(_)) => 2,
                Some(FileDescriptor::EventFd(event)) => {
                    (2 | if event.nonblocking() { crate::event::O_NONBLOCK } else { 0 }) as i64
                }
                Some(FileDescriptor::TimerFd(timer)) => {
                    (2 | if timer.nonblocking() { crate::event::O_NONBLOCK } else { 0 }) as i64
                }
                Some(FileDescriptor::Epoll(_)) => 2,
                None => -(errno::EBADF) as i64,
            },
            F_SETFL => match process.fds.get(fd) {
                Some(FileDescriptor::File(file)) => match lock_file(file).set_status_flags(arg as i32) {
                    Ok(()) => 0,
                    Err(err) => -(io_errno(&err)) as i64,
                },
                Some(_) => 0,
                None => -(errno::EBADF) as i64,
            },
            vfs::F_GETLK | vfs::F_SETLK | vfs::F_SETLKW => {
                self.sys_fcntl_lock(process, fd, command, arg)
            }
            _ => -(errno::EINVAL) as i64,
        }
    }

    fn sys_fcntl_lock(&mut self, process: &mut Process, fd: i32, command: i32, arg: u64) -> i64 {
        let mut buffer = [0u8; 32];
        if process.memory.read(arg, &mut buffer).is_err() {
            return -(errno::EFAULT) as i64;
        }
        let spec = match decode_flock(&buffer) {
            Ok(spec) => spec,
            Err(errno) => return -(errno) as i64,
        };
        let result = match process.fds.get(fd) {
            Some(FileDescriptor::File(file)) => {
                lock_file(file).fcntl_lock(process.pid(), command, spec)
            }
            _ => return -(errno::EBADF) as i64,
        };
        match result {
            Ok(conflict) => {
                if command == vfs::F_GETLK {
                    encode_flock(&mut buffer, conflict);
                    if process.memory.write(arg, &buffer).is_err() {
                        return -(errno::EFAULT) as i64;
                    }
                }
                0
            }
            Err(err) => -(err.errno()) as i64,
        }
    }

    fn sys_flock(&mut self, process: &mut Process, fd: i32, operation: i32) -> i64 {
        match process.fds.get(fd) {
            Some(FileDescriptor::File(file)) => match lock_file(file).flock(operation) {
                Ok(()) => 0,
                Err(err) => -(err.errno()) as i64,
            },
            _ => -(errno::EBADF) as i64,
        }
    }

    fn sys_setxattr(
        &mut self,
        process: &mut Process,
        path_addr: u64,
        name_addr: u64,
        value_addr: u64,
        size: u64,
        flags: i32,
        follow: bool,
    ) -> i64 {
        let flags = match decode_xattr_flags(flags) {
            Ok(flags) => flags,
            Err(errno) => return -(errno) as i64,
        };
        let path = match read_path(process, path_addr) {
            Ok(path) => path,
            Err(errno) => return -(errno) as i64,
        };
        let name = match read_name(process, name_addr) {
            Ok(name) => name,
            Err(errno) => return -(errno) as i64,
        };
        let value = match read_value(process, value_addr, size) {
            Ok(value) => value,
            Err(errno) => return -(errno) as i64,
        };
        let base = Path::new("/");
        let result = if follow {
            self.vfs.setxattr(base, &path, &name, &value, flags)
        } else {
            self.vfs.lsetxattr(base, &path, &name, &value, flags)
        };
        match result {
            Ok(()) => 0,
            Err(err) => -(err.errno()) as i64,
        }
    }

    fn sys_fsetxattr(
        &mut self,
        process: &mut Process,
        fd: i32,
        name_addr: u64,
        value_addr: u64,
        size: u64,
        flags: i32,
    ) -> i64 {
        let flags = match decode_xattr_flags(flags) {
            Ok(flags) => flags,
            Err(errno) => return -(errno) as i64,
        };
        let name = match read_name(process, name_addr) {
            Ok(name) => name,
            Err(errno) => return -(errno) as i64,
        };
        let value = match read_value(process, value_addr, size) {
            Ok(value) => value,
            Err(errno) => return -(errno) as i64,
        };
        match process.fds.get(fd) {
            Some(FileDescriptor::File(file)) => match lock_file(file).setxattr(&name, &value, flags)
            {
                Ok(()) => 0,
                Err(err) => -(err.errno()) as i64,
            },
            _ => -(errno::EBADF) as i64,
        }
    }

    fn sys_getxattr(
        &mut self,
        process: &mut Process,
        path_addr: u64,
        name_addr: u64,
        value_addr: u64,
        size: u64,
        follow: bool,
    ) -> i64 {
        let path = match read_path(process, path_addr) {
            Ok(path) => path,
            Err(errno) => return -(errno) as i64,
        };
        let name = match read_name(process, name_addr) {
            Ok(name) => name,
            Err(errno) => return -(errno) as i64,
        };
        let base = Path::new("/");
        let result = if follow {
            self.vfs.getxattr(base, &path, &name)
        } else {
            self.vfs.lgetxattr(base, &path, &name)
        };
        match result {
            Ok(value) => copy_out_xattr(process, value_addr, size, &value),
            Err(err) => -(err.errno()) as i64,
        }
    }

    fn sys_fgetxattr(
        &mut self,
        process: &mut Process,
        fd: i32,
        name_addr: u64,
        value_addr: u64,
        size: u64,
    ) -> i64 {
        let name = match read_name(process, name_addr) {
            Ok(name) => name,
            Err(errno) => return -(errno) as i64,
        };
        let result = match process.fds.get(fd) {
            Some(FileDescriptor::File(file)) => lock_file(file).getxattr(&name),
            _ => return -(errno::EBADF) as i64,
        };
        match result {
            Ok(value) => copy_out_xattr(process, value_addr, size, &value),
            Err(err) => -(err.errno()) as i64,
        }
    }

    fn sys_listxattr(
        &mut self,
        process: &mut Process,
        path_addr: u64,
        list_addr: u64,
        size: u64,
        follow: bool,
    ) -> i64 {
        let path = match read_path(process, path_addr) {
            Ok(path) => path,
            Err(errno) => return -(errno) as i64,
        };
        let base = Path::new("/");
        let result = if follow {
            self.vfs.listxattr(base, &path)
        } else {
            self.vfs.llistxattr(base, &path)
        };
        match result {
            Ok(names) => copy_out_xattr(process, list_addr, size, &list_bytes(names)),
            Err(err) => -(err.errno()) as i64,
        }
    }

    fn sys_flistxattr(
        &mut self,
        process: &mut Process,
        fd: i32,
        list_addr: u64,
        size: u64,
    ) -> i64 {
        let result = match process.fds.get(fd) {
            Some(FileDescriptor::File(file)) => lock_file(file).listxattr(),
            _ => return -(errno::EBADF) as i64,
        };
        match result {
            Ok(names) => copy_out_xattr(process, list_addr, size, &list_bytes(names)),
            Err(err) => -(err.errno()) as i64,
        }
    }

    fn sys_removexattr(
        &mut self,
        process: &mut Process,
        path_addr: u64,
        name_addr: u64,
        follow: bool,
    ) -> i64 {
        let path = match read_path(process, path_addr) {
            Ok(path) => path,
            Err(errno) => return -(errno) as i64,
        };
        let name = match read_name(process, name_addr) {
            Ok(name) => name,
            Err(errno) => return -(errno) as i64,
        };
        let base = Path::new("/");
        let result = if follow {
            self.vfs.removexattr(base, &path, &name)
        } else {
            self.vfs.lremovexattr(base, &path, &name)
        };
        match result {
            Ok(()) => 0,
            Err(err) => -(err.errno()) as i64,
        }
    }

    fn sys_fremovexattr(&mut self, process: &mut Process, fd: i32, name_addr: u64) -> i64 {
        let name = match read_name(process, name_addr) {
            Ok(name) => name,
            Err(errno) => return -(errno) as i64,
        };
        match process.fds.get(fd) {
            Some(FileDescriptor::File(file)) => match lock_file(file).removexattr(&name) {
                Ok(()) => 0,
                Err(err) => -(err.errno()) as i64,
            },
            _ => -(errno::EBADF) as i64,
        }
    }
}

fn sys_close(process: &mut Process, fd: i32) -> i64 {
    if process.fds.close(fd) {
        0
    } else {
        -(errno::EBADF) as i64
    }
}

/// Ends the calling thread, or the process when it was the last thread.
fn exit_thread(process: &mut Process, code: i32) -> DispatchOutcome {
    if process.exit_current_thread(code) {
        process.fds.close_all();
        DispatchOutcome::Exit(process.exit_status().unwrap_or(0))
    } else {
        DispatchOutcome::Continue
    }
}

fn sys_brk(process: &mut Process, requested: u64) -> i64 {
    let Some(brk) = process.brk_mut() else {
        return 0;
    };
    if requested == 0 {
        return brk.current as i64;
    }
    if requested >= brk.base && requested <= brk.limit {
        brk.current = requested;
    }
    brk.current as i64
}

/// Size of a guest aarch64 `struct iovec`.
const IOVEC_SIZE: u64 = 16;
/// Linux `UIO_MAXIOV`, the largest iovec count accepted.
const MAX_IOV: u64 = 1024;

fn read_iovecs(process: &Process, iov: u64, count: i64) -> Result<(Vec<(u64, u64)>, usize), i32> {
    if !(0..=MAX_IOV as i64).contains(&count) {
        return Err(errno::EINVAL);
    }
    if count == 0 {
        return Ok((Vec::new(), 0));
    }
    let mut entries = Vec::with_capacity(count as usize);
    let mut total: u64 = 0;
    for index in 0..count as u64 {
        let offset = index.checked_mul(IOVEC_SIZE).ok_or(errno::EFAULT)?;
        let at = iov.checked_add(offset).ok_or(errno::EFAULT)?;
        let mut entry = [0u8; IOVEC_SIZE as usize];
        process
            .memory
            .read(at, &mut entry)
            .map_err(|_| errno::EFAULT)?;
        let base = u64::from_le_bytes(entry[0..8].try_into().expect("8 bytes"));
        let len = u64::from_le_bytes(entry[8..16].try_into().expect("8 bytes"));
        total = total.checked_add(len).ok_or(errno::EINVAL)?;
        if total > MAX_IO_LEN {
            return Err(errno::EINVAL);
        }
        entries.push((base, len));
    }
    Ok((entries, total as usize))
}

fn gather_iov(process: &Process, iovs: &[(u64, u64)], total: usize) -> Result<Vec<u8>, i32> {
    let mut data = vec![0u8; total];
    let mut offset = 0usize;
    for &(base, len) in iovs {
        let len = len as usize;
        if len == 0 {
            continue;
        }
        process
            .memory
            .read(base, &mut data[offset..offset + len])
            .map_err(|_| errno::EFAULT)?;
        offset += len;
    }
    Ok(data)
}

fn io_errno(err: &io::Error) -> i32 {
    if let Some(code) = err.raw_os_error() {
        return errno::from_host(code);
    }
    match err.kind() {
        io::ErrorKind::WouldBlock => errno::EAGAIN,
        io::ErrorKind::BrokenPipe => errno::EPIPE,
        io::ErrorKind::PermissionDenied => errno::EACCES,
        io::ErrorKind::NotFound => errno::ENOENT,
        io::ErrorKind::InvalidInput => errno::EINVAL,
        io::ErrorKind::AlreadyExists => errno::EEXIST,
        io::ErrorKind::ConnectionRefused => errno::ECONNREFUSED,
        io::ErrorKind::ConnectionReset => errno::ECONNRESET,
        io::ErrorKind::NotConnected => errno::ENOTCONN,
        io::ErrorKind::TimedOut => errno::ETIMEDOUT,
        io::ErrorKind::Interrupted => errno::EINTR,
        io::ErrorKind::AddrInUse => errno::EADDRINUSE,
        io::ErrorKind::AddrNotAvailable => errno::EADDRNOTAVAIL,
        _ => errno::EIO,
    }
}

/// Converts guest path bytes to a host path value without assuming UTF-8.
pub fn bytes_to_path(bytes: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        PathBuf::from(OsString::from_vec(bytes.to_vec()))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
    }
}

/// Reads a NUL-terminated guest path.
fn read_path(process: &Process, addr: u64) -> Result<PathBuf, i32> {
    let bytes = process
        .memory
        .read_c_string(addr, MAX_PATH_LEN)
        .map_err(|_| errno::EFAULT)?;
    Ok(bytes_to_path(&bytes))
}

/// Guest directory an `*at` call resolves relative paths against.
///
/// An absolute path is anchored at the guest root. `AT_FDCWD` uses the
/// process working directory. Any other descriptor must be an open directory;
/// a regular file is `ENOTDIR`, like Linux.
fn base_for(process: &Process, dirfd: i32, path: &Path) -> Result<PathBuf, i32> {
    if path.is_absolute() {
        return Ok(PathBuf::from("/"));
    }
    if dirfd == AT_FDCWD {
        return Ok(process.cwd().to_path_buf());
    }
    match process.fds.get(dirfd) {
        Some(FileDescriptor::File(file)) => {
            let guard = lock_file(file);
            match guard.is_directory() {
                Ok(true) => Ok(guard.guest_path().to_path_buf()),
                Ok(false) => Err(errno::ENOTDIR),
                Err(_) => Err(errno::EBADF),
            }
        }
        _ => Err(errno::EBADF),
    }
}

fn resolve_at(process: &Process, dirfd: i32, path_addr: u64) -> Result<(PathBuf, PathBuf), i32> {
    let path = read_path(process, path_addr)?;
    let base = base_for(process, dirfd, &path)?;
    Ok((base, path))
}

fn read_name(process: &Process, addr: u64) -> Result<Vec<u8>, i32> {
    let name = process
        .memory
        .read_c_string(addr, MAX_PATH_LEN)
        .map_err(|_| errno::EFAULT)?;
    if name.len() > MAX_XATTR_NAME {
        return Err(errno::ERANGE);
    }
    Ok(name)
}

fn read_value(process: &Process, addr: u64, size: u64) -> Result<Vec<u8>, i32> {
    if size > MAX_XATTR_VALUE as u64 {
        return Err(errno::E2BIG);
    }
    let mut value = vec![0u8; size as usize];
    process
        .memory
        .read(addr, &mut value)
        .map_err(|_| errno::EFAULT)?;
    Ok(value)
}

fn copy_out_xattr(process: &mut Process, addr: u64, size: u64, value: &[u8]) -> i64 {
    if size == 0 {
        return value.len() as i64;
    }
    if size < value.len() as u64 {
        return -(errno::ERANGE) as i64;
    }
    if process.memory.write(addr, value).is_err() {
        return -(errno::EFAULT) as i64;
    }
    value.len() as i64
}

fn list_bytes(names: Vec<Vec<u8>>) -> Vec<u8> {
    let mut out = Vec::new();
    for name in names {
        out.extend_from_slice(&name);
        out.push(0);
    }
    out
}

fn decode_xattr_flags(flags: i32) -> Result<XattrFlags, i32> {
    let known = vfs::XATTR_CREATE | vfs::XATTR_REPLACE;
    if flags & !known != 0 || flags & known == known {
        return Err(errno::EINVAL);
    }
    Ok(XattrFlags {
        create: flags & vfs::XATTR_CREATE != 0,
        replace: flags & vfs::XATTR_REPLACE != 0,
    })
}

fn uid_arg(value: u32) -> Option<u32> {
    if value == u32::MAX {
        None
    } else {
        Some(value)
    }
}

fn fd_metadata(process: &Process, fd: i32) -> Result<GuestMetadata, i32> {
    match process.fds.get(fd) {
        Some(FileDescriptor::File(file)) => lock_file(file).metadata().map_err(|err| err.errno()),
        Some(FileDescriptor::Stdin)
        | Some(FileDescriptor::Stdout)
        | Some(FileDescriptor::Stderr) => Ok(standard_stream_metadata()),
        Some(FileDescriptor::PipeRead(_)) | Some(FileDescriptor::PipeWrite(_)) => {
            Ok(pipe_metadata())
        }
        Some(FileDescriptor::Socket(_)) | Some(FileDescriptor::Unix(_)) => {
            Ok(socket_metadata())
        }
        Some(FileDescriptor::EventFd(_))
        | Some(FileDescriptor::TimerFd(_))
        | Some(FileDescriptor::Epoll(_)) => Ok(anonymous_metadata()),
        None => Err(errno::EBADF),
    }
}

fn pipe_metadata() -> GuestMetadata {
    GuestMetadata {
        mode: 0o010666, // FIFO
        ..standard_stream_metadata()
    }
}

fn anonymous_metadata() -> GuestMetadata {
    GuestMetadata {
        mode: 0o100600, // anonymous inode
        ..standard_stream_metadata()
    }
}

fn socket_metadata() -> GuestMetadata {
    GuestMetadata {
        mode: 0o140777, // socket
        ..standard_stream_metadata()
    }
}

fn standard_stream_metadata() -> GuestMetadata {
    GuestMetadata {
        mode: 0o020666, // character device
        size: 0,
        inode: 0,
        device: 0,
        nlink: 1,
        uid: vfs::GUEST_UID,
        gid: vfs::GUEST_GID,
        atime: GuestTimestamp::default(),
        mtime: GuestTimestamp::default(),
        ctime: GuestTimestamp::default(),
        blocks: 0,
        blksize: 4096,
        rdev: 0,
    }
}

fn read_times(process: &Process, addr: u64) -> Result<(SetTime, SetTime), i32> {
    if addr == 0 {
        return Ok((SetTime::Now, SetTime::Now));
    }
    let mut buffer = [0u8; 32];
    process
        .memory
        .read(addr, &mut buffer)
        .map_err(|_| errno::EFAULT)?;
    Ok((decode_time(&buffer[..16])?, decode_time(&buffer[16..])?))
}

fn decode_time(bytes: &[u8]) -> Result<SetTime, i32> {
    let seconds = i64::from_le_bytes(bytes[..8].try_into().expect("8 bytes"));
    let nanoseconds = i64::from_le_bytes(bytes[8..16].try_into().expect("8 bytes"));
    if nanoseconds == UTIME_NOW {
        Ok(SetTime::Now)
    } else if nanoseconds == UTIME_OMIT {
        Ok(SetTime::Omit)
    } else if (0..1_000_000_000).contains(&nanoseconds) {
        Ok(SetTime::At(GuestTimestamp {
            seconds,
            nanoseconds: nanoseconds as u32,
        }))
    } else {
        Err(errno::EINVAL)
    }
}

fn decode_flock(buffer: &[u8; 32]) -> Result<LockSpec, i32> {
    let kind = i16::from_le_bytes([buffer[0], buffer[1]]);
    let whence = i16::from_le_bytes([buffer[2], buffer[3]]);
    // Only SEEK_SET: the runtime does not track a file offset per descriptor.
    if whence != 0 {
        return Err(errno::EINVAL);
    }
    let start = i64::from_le_bytes(buffer[8..16].try_into().expect("8 bytes"));
    let length = i64::from_le_bytes(buffer[16..24].try_into().expect("8 bytes"));
    let kind = match kind {
        0 => Some(LockKind::Read),
        1 => Some(LockKind::Write),
        2 => None,
        _ => return Err(errno::EINVAL),
    };
    Ok(LockSpec::new(start, length, kind))
}

fn encode_flock(buffer: &mut [u8; 32], conflict: Option<vfs::LockConflict>) {
    buffer.fill(0);
    match conflict {
        Some(conflict) => {
            let kind: i16 = match conflict.kind {
                LockKind::Read => 0,
                LockKind::Write => 1,
            };
            buffer[0..2].copy_from_slice(&kind.to_le_bytes());
            // l_whence stays SEEK_SET (0).
            buffer[8..16].copy_from_slice(&conflict.start.to_le_bytes());
            buffer[16..24].copy_from_slice(&conflict.length.to_le_bytes());
            buffer[24..28].copy_from_slice(&(conflict.pid as i32).to_le_bytes());
        }
        None => {
            // F_UNLCK: no conflicting lock.
            buffer[0..2].copy_from_slice(&2i16.to_le_bytes());
        }
    }
}

fn write_stat(process: &mut Process, addr: u64, metadata: &GuestMetadata) -> i64 {
    if process.memory.write(addr, &stat_bytes(metadata)).is_err() {
        -(errno::EFAULT) as i64
    } else {
        0
    }
}

fn stat_bytes(metadata: &GuestMetadata) -> [u8; 128] {
    let mut buffer = [0u8; 128];
    put_u64(&mut buffer, 0, metadata.device);
    put_u64(&mut buffer, 8, metadata.inode);
    put_u32(&mut buffer, 16, metadata.mode);
    put_u32(
        &mut buffer,
        20,
        metadata.nlink.min(u64::from(u32::MAX)) as u32,
    );
    put_u32(&mut buffer, 24, metadata.uid);
    put_u32(&mut buffer, 28, metadata.gid);
    put_u64(&mut buffer, 32, metadata.rdev);
    put_u64(&mut buffer, 48, metadata.size);
    put_u32(&mut buffer, 56, metadata.blksize);
    put_u64(&mut buffer, 64, metadata.blocks);
    put_i64(&mut buffer, 72, metadata.atime.seconds);
    put_u64(&mut buffer, 80, u64::from(metadata.atime.nanoseconds));
    put_i64(&mut buffer, 88, metadata.mtime.seconds);
    put_u64(&mut buffer, 96, u64::from(metadata.mtime.nanoseconds));
    put_i64(&mut buffer, 104, metadata.ctime.seconds);
    put_u64(&mut buffer, 112, u64::from(metadata.ctime.nanoseconds));
    buffer
}

fn statx_bytes(metadata: &GuestMetadata) -> [u8; 256] {
    let mut buffer = [0u8; 256];
    put_u32(&mut buffer, 0, STATX_BASIC_STATS);
    put_u32(&mut buffer, 4, metadata.blksize);
    put_u32(
        &mut buffer,
        16,
        metadata.nlink.min(u64::from(u32::MAX)) as u32,
    );
    put_u32(&mut buffer, 20, metadata.uid);
    put_u32(&mut buffer, 24, metadata.gid);
    put_u16(&mut buffer, 28, metadata.mode as u16);
    put_u64(&mut buffer, 32, metadata.inode);
    put_u64(&mut buffer, 40, metadata.size);
    put_u64(&mut buffer, 48, metadata.blocks);
    put_timestamp(&mut buffer, 64, metadata.atime);
    put_timestamp(&mut buffer, 96, metadata.ctime);
    put_timestamp(&mut buffer, 112, metadata.mtime);
    buffer
}

fn put_timestamp(buffer: &mut [u8], offset: usize, timestamp: GuestTimestamp) {
    put_i64(buffer, offset, timestamp.seconds);
    put_u32(buffer, offset + 8, timestamp.nanoseconds);
}

fn put_u16(buffer: &mut [u8], offset: usize, value: u16) {
    buffer[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_u32(buffer: &mut [u8], offset: usize, value: u32) {
    buffer[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_u64(buffer: &mut [u8], offset: usize, value: u64) {
    buffer[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

fn put_i64(buffer: &mut [u8], offset: usize, value: i64) {
    put_u64(buffer, offset, value as u64);
}

fn path_bytes(path: &Path) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        path.to_string_lossy().as_bytes().to_vec()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::HeadlessHost;
    use crate::memory::{AddressSpace, Permissions, PAGE_SIZE};
    use crate::process::Process;
    use crate::test_image::TempDir;

    const O_WRONLY: i32 = 1;
    const O_RDWR: i32 = 2;
    const O_CREAT: i32 = 0o100;

    fn setup() -> (TempDir, Kernel<HeadlessHost>, Process) {
        let temp = TempDir::new("syscall");
        let root = temp.path().join("root");
        std::fs::create_dir_all(&root).unwrap();
        let kernel = Kernel::new(Vfs::new(&root).unwrap(), HeadlessHost::new());
        let mut memory = AddressSpace::new();
        memory
            .map(0x1000, PAGE_SIZE, Permissions::READ_WRITE)
            .unwrap();
        let process = Process::new(7, memory, 0x1000, 0x8000);
        (temp, kernel, process)
    }

    fn call(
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

    #[test]
    fn unknown_syscall_returns_enosys() {
        let (_temp, mut kernel, mut process) = setup();
        assert_eq!(
            call(&mut kernel, &mut process, 9999, [0; 6]),
            -(errno::ENOSYS) as i64
        );
    }

    #[test]
    fn exit_sets_the_status() {
        let (_temp, mut kernel, mut process) = setup();
        process.current_thread_mut().cpu.x[8] = nr::EXIT;
        process.current_thread_mut().cpu.x[0] = 9;
        assert_eq!(kernel.dispatch(&mut process), DispatchOutcome::Exit(9));
        assert_eq!(process.exit_status(), Some(9));
    }

    #[test]
    fn open_write_read_close_roundtrip() {
        let (_temp, mut kernel, mut process) = setup();
        process
            .memory
            .write(0x1000, b"/file.txt\0")
            .unwrap();
        process.memory.write(0x1100, b"hi").unwrap();

        let fd = call(
            &mut kernel,
            &mut process,
            nr::OPENAT,
            [AT_FDCWD as u64, 0x1000, (O_WRONLY | O_CREAT) as u64, 0o644, 0, 0],
        );
        assert!(fd >= 3, "unexpected fd {fd}");
        assert_eq!(
            call(&mut kernel, &mut process, nr::WRITE, [fd as u64, 0x1100, 2, 0, 0, 0]),
            2
        );
        assert_eq!(
            call(&mut kernel, &mut process, nr::CLOSE, [fd as u64, 0, 0, 0, 0, 0]),
            0
        );

        process.memory.write(0x1200, b"/file.txt\0").unwrap();
        let fd = call(
            &mut kernel,
            &mut process,
            nr::OPENAT,
            [AT_FDCWD as u64, 0x1200, O_RDWR as u64, 0, 0, 0],
        );
        assert!(fd >= 3);
        assert_eq!(
            call(&mut kernel, &mut process, nr::READ, [fd as u64, 0x1300, 2, 0, 0, 0]),
            2
        );
        let mut buf = [0u8; 2];
        process.memory.read(0x1300, &mut buf).unwrap();
        assert_eq!(&buf, b"hi");
    }

    #[test]
    fn write_to_stdout_reaches_the_host() {
        let (_temp, mut kernel, mut process) = setup();
        process.memory.write(0x1000, b"ok\n").unwrap();
        assert_eq!(
            call(&mut kernel, &mut process, nr::WRITE, [1, 0x1000, 3, 0, 0, 0]),
            3
        );
        assert_eq!(kernel.host.stdout, b"ok\n");
    }

    #[test]
    fn write_to_bad_fd_returns_ebadf() {
        let (_temp, mut kernel, mut process) = setup();
        process.memory.write(0x1000, b"x").unwrap();
        assert_eq!(
            call(&mut kernel, &mut process, nr::WRITE, [9, 0x1000, 1, 0, 0, 0]),
            -(errno::EBADF) as i64
        );
    }

    fn write_iov(process: &mut Process, at: u64, base: u64, len: u64) {
        let mut bytes = [0u8; 16];
        bytes[0..8].copy_from_slice(&base.to_le_bytes());
        bytes[8..16].copy_from_slice(&len.to_le_bytes());
        process.memory.write(at, &bytes).unwrap();
    }

    #[test]
    fn writev_gathers_iovecs_to_the_host() {
        let (_temp, mut kernel, mut process) = setup();
        process.memory.write(0x1000, b"abc").unwrap();
        process.memory.write(0x1100, b"X").unwrap();
        process.memory.write(0x1200, b"def").unwrap();
        write_iov(&mut process, 0x1300, 0x1000, 3);
        write_iov(&mut process, 0x1310, 0x1100, 0);
        write_iov(&mut process, 0x1320, 0x1200, 3);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::WRITEV,
                [1, 0x1300, 3, 0, 0, 0]
            ),
            6
        );
        assert_eq!(kernel.host.stdout, b"abcdef");

        // Zero iovecs writes nothing; a bad descriptor still reports EBADF.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::WRITEV,
                [1, 0, 0, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::WRITEV,
                [9, 0, 0, 0, 0, 0]
            ),
            -(errno::EBADF) as i64
        );
    }

    #[test]
    fn writev_validates_iov_and_buffers() {
        let (_temp, mut kernel, mut process) = setup();
        process.memory.write(0x1000, b"abc").unwrap();
        write_iov(&mut process, 0x1300, 0x1000, 3);

        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::WRITEV,
                [1, 0x1300, (-1i64) as u64, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::WRITEV,
                [1, 0x1300, MAX_IOV + 1, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        write_iov(&mut process, 0x1310, 0x1000, MAX_IO_LEN + 1);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::WRITEV,
                [1, 0x1300, 2, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::WRITEV,
                [1, 0xDEAD_0000, 1, 0, 0, 0]
            ),
            -(errno::EFAULT) as i64
        );
        write_iov(&mut process, 0x1300, 0xDEAD_0000, 1);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::WRITEV,
                [1, 0x1300, 1, 0, 0, 0]
            ),
            -(errno::EFAULT) as i64
        );
        // A zero-length entry does not touch its base pointer.
        write_iov(&mut process, 0x1300, 0xDEAD_0000, 0);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::WRITEV,
                [1, 0x1300, 1, 0, 0, 0]
            ),
            0
        );
    }

    #[test]
    fn readv_scatters_into_iovecs() {
        let (_temp, mut kernel, mut process) = setup();
        process.memory.write(0x1000, b"/file.txt\0").unwrap();
        let fd = call(
            &mut kernel,
            &mut process,
            nr::OPENAT,
            [AT_FDCWD as u64, 0x1000, (O_WRONLY | O_CREAT) as u64, 0o644, 0, 0],
        );
        assert!(fd >= 3);
        process.memory.write(0x1100, b"hello").unwrap();
        assert_eq!(
            call(&mut kernel, &mut process, nr::WRITE, [fd as u64, 0x1100, 5, 0, 0, 0]),
            5
        );
        assert_eq!(
            call(&mut kernel, &mut process, nr::CLOSE, [fd as u64, 0, 0, 0, 0, 0]),
            0
        );
        process.memory.write(0x1200, b"/file.txt\0").unwrap();
        let fd = call(
            &mut kernel,
            &mut process,
            nr::OPENAT,
            [AT_FDCWD as u64, 0x1200, 0u64, 0, 0, 0],
        );
        assert!(fd >= 3);
        write_iov(&mut process, 0x1300, 0x1400, 0);
        write_iov(&mut process, 0x1310, 0x1500, 2);
        write_iov(&mut process, 0x1320, 0x1600, 3);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::READV,
                [fd as u64, 0x1300, 3, 0, 0, 0]
            ),
            5
        );
        let mut first = [0u8; 2];
        let mut second = [0u8; 3];
        process.memory.read(0x1500, &mut first).unwrap();
        process.memory.read(0x1600, &mut second).unwrap();
        assert_eq!(&first, b"he");
        assert_eq!(&second, b"llo");
    }

    #[test]
    fn readv_validates_iov_fd_and_pointers() {
        let (_temp, mut kernel, mut process) = setup();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::READV,
                [9, 0, 0, 0, 0, 0]
            ),
            -(errno::EBADF) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::READV,
                [0, 0, (-1i64) as u64, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::READV,
                [0, 0xDEAD_0000, 1, 0, 0, 0]
            ),
            -(errno::EFAULT) as i64
        );

        // Empty stdin leaves the invalid destination untouched; a file with
        // data reports EFAULT when scattering into it.
        write_iov(&mut process, 0x1300, 0xDEAD_0000, 1);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::READV,
                [0, 0x1300, 1, 0, 0, 0]
            ),
            0
        );
        process.memory.write(0x1000, b"/file.txt\0").unwrap();
        let fd = call(
            &mut kernel,
            &mut process,
            nr::OPENAT,
            [AT_FDCWD as u64, 0x1000, (O_WRONLY | O_CREAT) as u64, 0o644, 0, 0],
        );
        process.memory.write(0x1100, b"z").unwrap();
        assert_eq!(
            call(&mut kernel, &mut process, nr::WRITE, [fd as u64, 0x1100, 1, 0, 0, 0]),
            1
        );
        assert_eq!(
            call(&mut kernel, &mut process, nr::CLOSE, [fd as u64, 0, 0, 0, 0, 0]),
            0
        );
        process.memory.write(0x1200, b"/file.txt\0").unwrap();
        let fd = call(
            &mut kernel,
            &mut process,
            nr::OPENAT,
            [AT_FDCWD as u64, 0x1200, 0u64, 0, 0, 0],
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::READV,
                [fd as u64, 0x1300, 1, 0, 0, 0]
            ),
            -(errno::EFAULT) as i64
        );
    }

    #[test]
    fn getpid_returns_the_process_id() {
        let (_temp, mut kernel, mut process) = setup();
        assert_eq!(call(&mut kernel, &mut process, nr::GETPID, [0; 6]), 7);
    }

    #[test]
    fn brk_bumps_within_the_heap_region() {
        let (_temp, mut kernel, mut process) = setup();
        process.enable_heap(0x10_0000, 0x2000).unwrap();
        assert_eq!(call(&mut kernel, &mut process, nr::BRK, [0; 6]), 0x10_0000);
        assert_eq!(
            call(&mut kernel, &mut process, nr::BRK, [0x10_1000, 0, 0, 0, 0, 0]),
            0x10_1000
        );
        // Outside the region: the break does not move.
        assert_eq!(
            call(&mut kernel, &mut process, nr::BRK, [0x20_0000, 0, 0, 0, 0, 0]),
            0x10_1000
        );
    }

    #[test]
    fn clock_gettime_writes_a_timespec() {
        let (_temp, mut kernel, mut process) = setup();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::CLOCK_GETTIME,
                [CLOCK_MONOTONIC as u64, 0x1000, 0, 0, 0, 0]
            ),
            0
        );
        let nanos = process.memory.read_u64(0x1008).unwrap();
        assert!(nanos < 1_000_000_000);
    }

    #[test]
    fn clock_gettime_accepts_all_guest_clocks() {
        let (_temp, mut kernel, mut process) = setup();
        let clocks = [
            CLOCK_REALTIME,
            CLOCK_MONOTONIC,
            CLOCK_PROCESS_CPUTIME_ID,
            CLOCK_THREAD_CPUTIME_ID,
            CLOCK_MONOTONIC_RAW,
            CLOCK_REALTIME_COARSE,
            CLOCK_MONOTONIC_COARSE,
            CLOCK_BOOTTIME,
        ];
        for clock in clocks {
            process.memory.write(0x1000, &[0xffu8; 16]).unwrap();
            assert_eq!(
                call(
                    &mut kernel,
                    &mut process,
                    nr::CLOCK_GETTIME,
                    [clock as u64, 0x1000, 0, 0, 0, 0]
                ),
                0,
                "clock {clock}"
            );
            let seconds = process.memory.read_u64(0x1000).unwrap() as i64;
            let nanos = process.memory.read_u64(0x1008).unwrap();
            assert!(seconds >= 0, "clock {clock}");
            assert!(nanos < 1_000_000_000, "clock {clock}");
            if matches!(clock, CLOCK_REALTIME | CLOCK_REALTIME_COARSE) {
                assert!(seconds > 1_000_000_000, "clock {clock}");
            } else {
                assert!(seconds < 60, "clock {clock}");
            }
        }
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::CLOCK_GETTIME,
                [99, 0x1000, 0, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::CLOCK_GETTIME,
                [CLOCK_MONOTONIC as u64, 0xDEAD_0000, 0, 0, 0, 0]
            ),
            -(errno::EFAULT) as i64
        );
    }

    #[test]
    fn openat_outside_the_root_is_denied() {
        let (_temp, mut kernel, mut process) = setup();
        process.memory.write(0x1000, b"../../etc/passwd\0").unwrap();
        let result = call(
            &mut kernel,
            &mut process,
            nr::OPENAT,
            [AT_FDCWD as u64, 0x1000, 0, 0, 0, 0],
        );
        assert_eq!(result, -(errno::EACCES) as i64);
    }

    fn write_path(process: &mut Process, addr: u64, path: &str) {
        process.memory.write(addr, path.as_bytes()).unwrap();
        process.memory.write(addr + path.len() as u64, &[0]).unwrap();
    }

    #[test]
    fn mkdir_rename_unlink_roundtrip() {
        let (_temp, mut kernel, mut process) = setup();
        write_path(&mut process, 0x1000, "/dir");
        assert_eq!(
            call(&mut kernel, &mut process, nr::MKDIRAT, [AT_FDCWD as u64, 0x1000, 0o755, 0, 0, 0]),
            0
        );
        write_path(&mut process, 0x1100, "/dir/file");
        let fd = call(
            &mut kernel,
            &mut process,
            nr::OPENAT,
            [AT_FDCWD as u64, 0x1100, (O_WRONLY | O_CREAT) as u64, 0o644, 0, 0],
        );
        assert!(fd >= 3);
        assert_eq!(
            call(&mut kernel, &mut process, nr::CLOSE, [fd as u64, 0, 0, 0, 0, 0]),
            0
        );

        write_path(&mut process, 0x1200, "/dir/moved");
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::RENAMEAT,
                [AT_FDCWD as u64, 0x1100, AT_FDCWD as u64, 0x1200, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(&mut kernel, &mut process, nr::UNLINKAT, [AT_FDCWD as u64, 0x1200, 0, 0, 0, 0]),
            0
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::UNLINKAT,
                [AT_FDCWD as u64, 0x1000, AT_REMOVEDIR as u64, 0, 0, 0]
            ),
            0
        );
        // Both entries are gone.
        assert_eq!(
            call(&mut kernel, &mut process, nr::UNLINKAT, [AT_FDCWD as u64, 0x1200, 0, 0, 0, 0]),
            -(errno::ENOENT) as i64
        );
    }

    #[test]
    fn renameat2_exchange_swaps_files() {
        let (temp, mut kernel, mut process) = setup();
        let root = temp.path().join("root");
        std::fs::write(root.join("a"), b"a").unwrap();
        std::fs::write(root.join("b"), b"b").unwrap();
        write_path(&mut process, 0x1000, "/a");
        write_path(&mut process, 0x1100, "/b");
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::RENAMEAT2,
                [AT_FDCWD as u64, 0x1000, AT_FDCWD as u64, 0x1100, 2, 0]
            ),
            0
        );
        assert_eq!(std::fs::read(root.join("a")).unwrap(), b"b");
        assert_eq!(std::fs::read(root.join("b")).unwrap(), b"a");
    }

    #[test]
    fn statx_and_fstat_report_mode_and_size() {
        let (temp, mut kernel, mut process) = setup();
        let root = temp.path().join("root");
        std::fs::write(root.join("data"), b"hello").unwrap();
        write_path(&mut process, 0x1000, "/data");
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::STATX,
                [AT_FDCWD as u64, 0x1000, 0, STATX_BASIC_STATS as u64, 0x1400, 0]
            ),
            0
        );
        let mut bytes = [0u8; 256];
        process.memory.read(0x1400, &mut bytes).unwrap();
        let mask = u32::from_le_bytes(bytes[0..4].try_into().unwrap());
        assert_eq!(mask, STATX_BASIC_STATS);
        let mode = u16::from_le_bytes(bytes[28..30].try_into().unwrap());
        assert_eq!(u32::from(mode) & 0o170000, 0o100000);
        let size = u64::from_le_bytes(bytes[40..48].try_into().unwrap());
        assert_eq!(size, 5);

        let fd = call(
            &mut kernel,
            &mut process,
            nr::OPENAT,
            [AT_FDCWD as u64, 0x1000, 0, 0, 0, 0],
        );
        assert!(fd >= 3);
        assert_eq!(
            call(&mut kernel, &mut process, nr::FSTAT, [fd as u64, 0x1500, 0, 0, 0, 0]),
            0
        );
        let mut stat = [0u8; 128];
        process.memory.read(0x1500, &mut stat).unwrap();
        assert_eq!(u64::from_le_bytes(stat[48..56].try_into().unwrap()), 5);
        let mode = u32::from_le_bytes(stat[16..20].try_into().unwrap());
        assert_eq!(mode & 0o170000, 0o100000);
    }

    #[test]
    fn xattr_syscalls_roundtrip() {
        let (temp, mut kernel, mut process) = setup();
        let root = temp.path().join("root");
        std::fs::write(root.join("data"), b"hello").unwrap();
        write_path(&mut process, 0x1000, "/data");
        write_path(&mut process, 0x1100, "user.test");
        process.memory.write(0x1200, b"value").unwrap();

        assert_eq!(
            call(&mut kernel, &mut process, nr::SETXATTR, [0x1000, 0x1100, 0x1200, 5, 0, 0]),
            0
        );
        assert_eq!(
            call(&mut kernel, &mut process, nr::GETXATTR, [0x1000, 0x1100, 0x1300, 16, 0, 0]),
            5
        );
        let mut value = [0u8; 5];
        process.memory.read(0x1300, &mut value).unwrap();
        assert_eq!(&value, b"value");
        // Size probe, then a buffer that is too small.
        assert_eq!(
            call(&mut kernel, &mut process, nr::GETXATTR, [0x1000, 0x1100, 0x1300, 0, 0, 0]),
            5
        );
        assert_eq!(
            call(&mut kernel, &mut process, nr::GETXATTR, [0x1000, 0x1100, 0x1300, 4, 0, 0]),
            -(errno::ERANGE) as i64
        );
        // The list is NUL-separated.
        assert_eq!(
            call(&mut kernel, &mut process, nr::LISTXATTR, [0x1000, 0x1400, 64, 0, 0, 0]),
            10
        );
        let mut list = [0u8; 10];
        process.memory.read(0x1400, &mut list).unwrap();
        assert_eq!(&list, b"user.test\0");
        assert_eq!(
            call(&mut kernel, &mut process, nr::REMOVEXATTR, [0x1000, 0x1100, 0, 0, 0, 0]),
            0
        );
        assert_eq!(
            call(&mut kernel, &mut process, nr::GETXATTR, [0x1000, 0x1100, 0x1300, 16, 0, 0]),
            -(errno::ENODATA) as i64
        );
    }

    #[test]
    fn flock_is_released_on_close() {
        let (temp, mut kernel, mut process) = setup();
        let root = temp.path().join("root");
        std::fs::write(root.join("data"), b"hello").unwrap();
        write_path(&mut process, 0x1000, "/data");
        let first = call(
            &mut kernel,
            &mut process,
            nr::OPENAT,
            [AT_FDCWD as u64, 0x1000, 0, 0, 0, 0],
        );
        let second = call(
            &mut kernel,
            &mut process,
            nr::OPENAT,
            [AT_FDCWD as u64, 0x1000, 0, 0, 0, 0],
        );
        assert!(first >= 3 && second > first);
        assert_eq!(
            call(&mut kernel, &mut process, nr::FLOCK, [first as u64, vfs::LOCK_EX as u64, 0, 0, 0, 0]),
            0
        );
        assert_eq!(
            call(&mut kernel, &mut process, nr::FLOCK, [second as u64, vfs::LOCK_EX as u64, 0, 0, 0, 0]),
            -(errno::EAGAIN) as i64
        );
        assert_eq!(
            call(&mut kernel, &mut process, nr::CLOSE, [first as u64, 0, 0, 0, 0, 0]),
            0
        );
        assert_eq!(
            call(&mut kernel, &mut process, nr::FLOCK, [second as u64, vfs::LOCK_EX as u64, 0, 0, 0, 0]),
            0
        );
    }

    #[test]
    fn fcntl_locks_roundtrip_through_struct_flock() {
        let (temp, mut kernel, mut process) = setup();
        let root = temp.path().join("root");
        std::fs::write(root.join("data"), b"hello").unwrap();
        write_path(&mut process, 0x1000, "/data");
        let first = call(
            &mut kernel,
            &mut process,
            nr::OPENAT,
            [AT_FDCWD as u64, 0x1000, 0, 0, 0, 0],
        );
        let second = call(
            &mut kernel,
            &mut process,
            nr::OPENAT,
            [AT_FDCWD as u64, 0x1000, 0, 0, 0, 0],
        );

        // F_WRLCK, SEEK_SET, start 0, length 10.
        let mut flock = [0u8; 32];
        flock[0..2].copy_from_slice(&1i16.to_le_bytes());
        flock[16..24].copy_from_slice(&10i64.to_le_bytes());
        process.memory.write(0x1400, &flock).unwrap();
        assert_eq!(
            call(&mut kernel, &mut process, nr::FCNTL, [first as u64, vfs::F_SETLK as u64, 0x1400, 0, 0, 0]),
            0
        );
        flock[0..2].copy_from_slice(&0i16.to_le_bytes()); // F_RDLCK
        process.memory.write(0x1400, &flock).unwrap();
        assert_eq!(
            call(&mut kernel, &mut process, nr::FCNTL, [second as u64, vfs::F_SETLK as u64, 0x1400, 0, 0, 0]),
            -(errno::EAGAIN) as i64
        );
        // F_GETLK reports the holder and leaves the request untouched on disk.
        assert_eq!(
            call(&mut kernel, &mut process, nr::FCNTL, [second as u64, vfs::F_GETLK as u64, 0x1400, 0, 0, 0]),
            0
        );
        let mut reported = [0u8; 32];
        process.memory.read(0x1400, &mut reported).unwrap();
        assert_eq!(i16::from_le_bytes([reported[0], reported[1]]), 1); // F_WRLCK
        assert_eq!(i64::from_le_bytes(reported[8..16].try_into().unwrap()), 0);
        assert_eq!(i64::from_le_bytes(reported[16..24].try_into().unwrap()), 10);
        assert_eq!(i32::from_le_bytes(reported[24..28].try_into().unwrap()), 7);
    }

    #[test]
    fn symlink_and_readlink_roundtrip() {
        let (temp, mut kernel, mut process) = setup();
        let root = temp.path().join("root");
        std::fs::write(root.join("hello.txt"), b"hello").unwrap();
        write_path(&mut process, 0x1000, "hello.txt");
        write_path(&mut process, 0x1100, "/link");
        assert_eq!(
            call(&mut kernel, &mut process, nr::SYMLINKAT, [0x1000, AT_FDCWD as u64, 0x1100, 0, 0, 0]),
            0
        );
        assert_eq!(
            call(&mut kernel, &mut process, nr::READLINKAT, [AT_FDCWD as u64, 0x1100, 0x1200, 64, 0, 0]),
            9
        );
        let mut target = [0u8; 9];
        process.memory.read(0x1200, &mut target).unwrap();
        assert_eq!(&target, b"hello.txt");
    }

    #[test]
    fn proc_syscalls_expose_guest_process_state() {
        let (temp, mut kernel, mut process) = setup();
        let root = temp.path().join("root");
        std::fs::write(root.join("hello.txt"), b"hello").unwrap();
        process.set_exe_path("/bin/tiny");
        process.set_argv(vec![b"/bin/tiny".to_vec(), b"--version".to_vec()]);

        write_path(&mut process, 0x1000, "/proc/self/exe");
        assert_eq!(
            call(&mut kernel, &mut process, nr::READLINKAT, [AT_FDCWD as u64, 0x1000, 0x1400, 64, 0, 0]),
            9
        );
        let mut target = [0u8; 9];
        process.memory.read(0x1400, &mut target).unwrap();
        assert_eq!(&target, b"/bin/tiny");

        write_path(&mut process, 0x1000, "hello.txt");
        let file_fd = call(
            &mut kernel,
            &mut process,
            nr::OPENAT,
            [AT_FDCWD as u64, 0x1000, 0, 0, 0, 0],
        );
        assert!(file_fd >= 3);

        let fd_link = format!("/proc/self/fd/{file_fd}");
        write_path(&mut process, 0x1100, &fd_link);
        let expected = b"/hello.txt";
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::READLINKAT,
                [AT_FDCWD as u64, 0x1100, 0x1400, 64, 0, 0]
            ),
            expected.len() as i64
        );
        let mut target = vec![0u8; expected.len()];
        process.memory.read(0x1400, &mut target).unwrap();
        assert_eq!(target, expected);

        write_path(&mut process, 0x1100, "/proc/self/cmdline");
        let cmdline_fd = call(
            &mut kernel,
            &mut process,
            nr::OPENAT,
            [AT_FDCWD as u64, 0x1100, 0, 0, 0, 0],
        );
        assert!(cmdline_fd >= 3);
        assert_eq!(
            call(&mut kernel, &mut process, nr::READ, [cmdline_fd as u64, 0x1600, 64, 0, 0, 0]),
            (b"/bin/tiny\0--version\0".len()) as i64
        );
        let mut cmdline = vec![0u8; b"/bin/tiny\0--version\0".len()];
        process.memory.read(0x1600, &mut cmdline).unwrap();
        assert_eq!(cmdline, b"/bin/tiny\0--version\0");

        write_path(&mut process, 0x1100, "/proc/99999/exe");
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::READLINKAT,
                [AT_FDCWD as u64, 0x1100, 0x1400, 64, 0, 0]
            ),
            -(errno::ENOENT) as i64
        );
    }

    #[test]
    fn audio_device_writes_reach_host_playback() {
        let (_temp, mut kernel, mut process) = setup();
        write_path(&mut process, 0x1000, "/dev/anix-audio");
        let fd = call(
            &mut kernel,
            &mut process,
            nr::OPENAT,
            [AT_FDCWD as u64, 0x1000, O_WRONLY as u64, 0, 0, 0],
        );
        assert!(fd >= 3, "unexpected fd {fd}");

        let samples = [0i16, 16384, -16384, -32768];
        let bytes: Vec<u8> = samples.iter().flat_map(|sample| sample.to_le_bytes()).collect();
        process.memory.write(0x1100, &bytes).unwrap();
        assert_eq!(
            call(&mut kernel, &mut process, nr::WRITE, [fd as u64, 0x1100, bytes.len() as u64, 0, 0, 0]),
            bytes.len() as i64
        );
        assert_eq!(kernel.host.audio, samples);

        // An empty write succeeds without touching the host.
        assert_eq!(
            call(&mut kernel, &mut process, nr::WRITE, [fd as u64, 0x1100, 0, 0, 0, 0]),
            0
        );
        // Partial frames are rejected before reaching the host.
        process.memory.write(0x1100, &[1, 2, 3]).unwrap();
        assert_eq!(
            call(&mut kernel, &mut process, nr::WRITE, [fd as u64, 0x1100, 3, 0, 0, 0]),
            -(errno::EINVAL) as i64
        );
        assert_eq!(kernel.host.audio, samples);
        // A write-only descriptor cannot read.
        assert_eq!(
            call(&mut kernel, &mut process, nr::READ, [fd as u64, 0x1200, 8, 0, 0, 0]),
            -(errno::EBADF) as i64
        );
    }

    #[test]
    fn audio_device_reads_consume_host_capture() {
        let (_temp, mut kernel, mut process) = setup();
        write_path(&mut process, 0x1000, "/dev/anix-audio");
        let fd = call(
            &mut kernel,
            &mut process,
            nr::OPENAT,
            [AT_FDCWD as u64, 0x1000, O_RDWR as u64, 0, 0, 0],
        );
        assert!(fd >= 3, "unexpected fd {fd}");

        // No captured audio reports the non-blocking wait as EAGAIN when the
        // process cannot be parked.
        assert_eq!(
            call(&mut kernel, &mut process, nr::READ, [fd as u64, 0x1100, 8, 0, 0, 0]),
            -(errno::EAGAIN) as i64
        );

        kernel.host.push_capture(&[1, 2, 3, 4, 5, 6, 7, 8]);
        // A read length that is not frame aligned is rejected without
        // consuming queued bytes.
        assert_eq!(
            call(&mut kernel, &mut process, nr::READ, [fd as u64, 0x1100, 6, 0, 0, 0]),
            -(errno::EINVAL) as i64
        );
        assert_eq!(kernel.host.capture.len(), 8);

        assert_eq!(
            call(&mut kernel, &mut process, nr::READ, [fd as u64, 0x1100, 4, 0, 0, 0]),
            4
        );
        let mut first = [0u8; 4];
        process.memory.read(0x1100, &mut first).unwrap();
        assert_eq!(first, [1, 2, 3, 4]);

        // A larger read drains the remaining whole frame and short-counts.
        assert_eq!(
            call(&mut kernel, &mut process, nr::READ, [fd as u64, 0x1200, 8, 0, 0, 0]),
            4
        );
        let mut second = [0u8; 4];
        process.memory.read(0x1200, &mut second).unwrap();
        assert_eq!(second, [5, 6, 7, 8]);

        // Zero-length reads succeed without touching the host; an empty queue
        // is a non-blocking wait again.
        assert_eq!(
            call(&mut kernel, &mut process, nr::READ, [fd as u64, 0x1200, 0, 0, 0, 0]),
            0
        );
        assert_eq!(
            call(&mut kernel, &mut process, nr::READ, [fd as u64, 0x1200, 8, 0, 0, 0]),
            -(errno::EAGAIN) as i64
        );
    }

    #[test]
    fn audio_device_respects_read_only_access() {
        let (_temp, mut kernel, mut process) = setup();
        write_path(&mut process, 0x1000, "/dev/anix-audio");
        let fd = call(
            &mut kernel,
            &mut process,
            nr::OPENAT,
            [AT_FDCWD as u64, 0x1000, 0, 0, 0, 0],
        );
        assert!(fd >= 3, "unexpected fd {fd}");
        process.memory.write(0x1100, &[0u8; 4]).unwrap();
        assert_eq!(
            call(&mut kernel, &mut process, nr::WRITE, [fd as u64, 0x1100, 4, 0, 0, 0]),
            -(errno::EBADF) as i64
        );
        kernel.host.push_capture(&[9, 8, 7, 6]);
        assert_eq!(
            call(&mut kernel, &mut process, nr::READ, [fd as u64, 0x1100, 4, 0, 0, 0]),
            4
        );
        let mut got = [0u8; 4];
        process.memory.read(0x1100, &mut got).unwrap();
        assert_eq!(got, [9, 8, 7, 6]);
    }

    #[test]
    fn chmod_chown_utimensat_update_metadata() {
        let (temp, mut kernel, mut process) = setup();
        let root = temp.path().join("root");
        std::fs::write(root.join("data"), b"hello").unwrap();
        write_path(&mut process, 0x1000, "/data");

        assert_eq!(
            call(&mut kernel, &mut process, nr::FCHMODAT, [AT_FDCWD as u64, 0x1000, 0o6755, 0, 0, 0]),
            0
        );
        let stat = kernel.vfs.stat(Path::new("/data")).unwrap();
        assert_eq!(stat.mode & 0o7777, 0o755);

        assert_eq!(
            call(&mut kernel, &mut process, nr::FCHOWNAT, [AT_FDCWD as u64, 0x1000, 0, 0, 0, 0]),
            0
        );

        // atime = 10s, mtime = 20s.
        let mut times = [0u8; 32];
        times[0..8].copy_from_slice(&10i64.to_le_bytes());
        times[16..24].copy_from_slice(&20i64.to_le_bytes());
        process.memory.write(0x1200, &times).unwrap();
        assert_eq!(
            call(&mut kernel, &mut process, nr::UTIMENSAT, [AT_FDCWD as u64, 0x1000, 0x1200, 0, 0, 0]),
            0
        );
        let stat = kernel.vfs.stat(Path::new("/data")).unwrap();
        assert_eq!(stat.atime.seconds, 10);
        assert_eq!(stat.mtime.seconds, 20);
        assert_eq!(stat.uid, vfs::GUEST_UID);
        assert_eq!(stat.gid, vfs::GUEST_GID);
    }
}
