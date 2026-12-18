//! Process identity, startup knobs, metadata and terminal syscalls.
//!
//! The guest runs as a single identity ([`vfs::GUEST_UID`] and
//! [`vfs::GUEST_GID`]) with one process and one process group. The runtime
//! keeps the per-process state these calls expose: the working directory,
//! umask, process group, session, command name, dumpable flag, parent-death
//! signal, no-new-privileges flag and resource limits.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::host::Host;
use crate::memory::Permissions;
use crate::process::{FileDescriptor, Process, RLIMIT_COUNT};
use crate::vfs;

use super::{
    base_for, clock_supported, errno, io_errno, lock_file, path_bytes, put_i64, put_u16, put_u32,
    put_u64, read_path, Kernel, AT_FDCWD,
};

/// `PR_SET_PDEATHSIG`.
const PR_SET_PDEATHSIG: i32 = 1;
/// `PR_GET_PDEATHSIG`.
const PR_GET_PDEATHSIG: i32 = 2;
/// `PR_GET_DUMPABLE`.
const PR_GET_DUMPABLE: i32 = 3;
/// `PR_SET_DUMPABLE`.
const PR_SET_DUMPABLE: i32 = 4;
/// `PR_SET_NAME`.
const PR_SET_NAME: i32 = 15;
/// `PR_GET_NAME`.
const PR_GET_NAME: i32 = 16;
/// `PR_SET_NO_NEW_PRIVS`.
const PR_SET_NO_NEW_PRIVS: i32 = 38;
/// `PR_GET_NO_NEW_PRIVS`.
const PR_GET_NO_NEW_PRIVS: i32 = 39;
/// `PR_SET_SECCOMP`.
const PR_SET_SECCOMP: i32 = 22;
/// `SECCOMP_MODE_STRICT`.
const SECCOMP_MODE_STRICT: u64 = 1;
/// `SECCOMP_MODE_FILTER`.
const SECCOMP_MODE_FILTER: u64 = 2;

/// `TCGETS`.
const TCGETS: u64 = 0x5401;
/// `TCSETS`.
const TCSETS: u64 = 0x5402;
/// `TCSETSW`.
const TCSETSW: u64 = 0x5403;
/// `TCSETSF`.
const TCSETSF: u64 = 0x5404;
/// `TIOCGWINSZ`.
const TIOCGWINSZ: u64 = 0x5413;
/// `TIOCSWINSZ`.
const TIOCSWINSZ: u64 = 0x5414;
/// `TIOCGPTN`: read a pty master's slave number (`_IOR('T', 0x30, unsigned)`).
const TIOCGPTN: u64 = 0x8004_5430;
/// `TIOCSPTLCK`: lock or unlock a pty master's slave (`_IOW('T', 0x31, int)`).
const TIOCSPTLCK: u64 = 0x4004_5431;

/// Size of a guest `struct termios` on asm-generic 64-bit.
const TERMIOS_SIZE: usize = 36;
/// Size of a guest `struct winsize`.
const WINSIZE_SIZE: usize = 8;
/// Size of a guest `struct statfs`.
const STATFS_SIZE: usize = 120;
/// Size of a guest `struct rlimit64`.
const RLIMIT_SIZE: usize = 16;
/// Size of a guest `struct new_utsname`.
const UTSNAME_SIZE: usize = 390;
/// Size of a guest asm-generic 64-bit `struct sysinfo`.
const SYSINFO_SIZE: usize = 112;
/// Bytes in one `struct new_utsname` field.
const UTS_FIELD: usize = 65;

/// TMPFS magic reported by `statfs`/`fstatfs`.
const TMPFS_MAGIC: u64 = 0x0102_1994;

/// Sequence for unique abstract names created by `socketpair`.
static SOCKETPAIR_SEQ: AtomicU64 = AtomicU64::new(1);

/// Returns the next socketpair sequence value.
pub(super) fn next_socketpair_id() -> u64 {
    SOCKETPAIR_SEQ.fetch_add(1, Ordering::Relaxed)
}

impl<H: Host> Kernel<H> {
    /// `getuid`.
    pub(super) fn sys_getuid(&self) -> i64 {
        vfs::GUEST_UID as i64
    }

    /// `geteuid`.
    pub(super) fn sys_geteuid(&self) -> i64 {
        vfs::GUEST_UID as i64
    }

    /// `getgid`.
    pub(super) fn sys_getgid(&self) -> i64 {
        vfs::GUEST_GID as i64
    }

    /// `getegid`.
    pub(super) fn sys_getegid(&self) -> i64 {
        vfs::GUEST_GID as i64
    }

    /// `getppid`.
    pub(super) fn sys_getppid(&self, process: &Process) -> i64 {
        process.ppid() as i64
    }

    /// `getpgid`.
    pub(super) fn sys_getpgid(&self, process: &Process, pid: i32) -> i64 {
        if pid < 0 || (pid != 0 && pid as u32 != process.pid()) {
            return -(errno::ESRCH) as i64;
        }
        process.pgid() as i64
    }

    /// `setpgid`.
    pub(super) fn sys_setpgid(&mut self, process: &mut Process, pid: i32, pgid: i32) -> i64 {
        if pid < 0 || pgid < 0 {
            return -(errno::EINVAL) as i64;
        }
        let target = if pid == 0 { process.pid() } else { pid as u32 };
        if target != process.pid() {
            return -(errno::ESRCH) as i64;
        }
        let new_pgid = if pgid == 0 { target } else { pgid as u32 };
        if new_pgid != target {
            return -(errno::EPERM) as i64;
        }
        process.set_pgid(new_pgid);
        0
    }

    /// `setsid`.
    pub(super) fn sys_setsid(&mut self, process: &mut Process) -> i64 {
        let pid = process.pid();
        process.set_pgid(pid);
        process.set_sid(pid);
        pid as i64
    }

    /// `setuid`.
    pub(super) fn sys_setuid(&self, uid: u32) -> i64 {
        if uid == u32::MAX {
            return -(errno::EINVAL) as i64;
        }
        if uid == vfs::GUEST_UID {
            0
        } else {
            -(errno::EPERM) as i64
        }
    }

    /// `setgid`.
    pub(super) fn sys_setgid(&self, gid: u32) -> i64 {
        if gid == u32::MAX {
            return -(errno::EINVAL) as i64;
        }
        if gid == vfs::GUEST_GID {
            0
        } else {
            -(errno::EPERM) as i64
        }
    }

    /// `setresuid`.
    pub(super) fn sys_setresuid(
        &self,
        _process: &mut Process,
        ruid: u32,
        euid: u32,
        suid: u32,
    ) -> i64 {
        for uid in [ruid, euid, suid] {
            if uid != u32::MAX && uid != vfs::GUEST_UID {
                return -(errno::EPERM) as i64;
            }
        }
        0
    }

    /// `setresgid`.
    pub(super) fn sys_setresgid(
        &self,
        _process: &mut Process,
        rgid: u32,
        egid: u32,
        sgid: u32,
    ) -> i64 {
        for gid in [rgid, egid, sgid] {
            if gid != u32::MAX && gid != vfs::GUEST_GID {
                return -(errno::EPERM) as i64;
            }
        }
        0
    }

    /// `umask`.
    pub(super) fn sys_umask(&mut self, process: &mut Process, mask: u32) -> i64 {
        process.set_umask(mask) as i64
    }

    /// `uname`.
    pub(super) fn sys_uname(&mut self, process: &mut Process, addr: u64) -> i64 {
        let mut buffer = [0u8; UTSNAME_SIZE];
        for (index, value) in [
            "Linux",
            "anix",
            "6.6.0",
            "#1 SMP anix",
            "aarch64",
            "",
        ]
        .iter()
        .enumerate()
        {
            let bytes = value.as_bytes();
            let copy = bytes.len().min(UTS_FIELD - 1);
            let start = index * UTS_FIELD;
            buffer[start..start + copy].copy_from_slice(&bytes[..copy]);
        }
        if process.memory.write(addr, &buffer).is_err() {
            return -(errno::EFAULT) as i64;
        }
        0
    }

    /// `sysinfo`: guest uptime, memory and process counts.
    ///
    /// Values come from runtime state rather than the host: total and free
    /// memory are the guest address-space cap and its unmapped remainder,
    /// uptime starts at kernel boot, and `procs` counts guest processes.
    pub(super) fn sys_sysinfo(&self, process: &mut Process, info: u64) -> i64 {
        let (total, free) = self.guest_memory_bytes(process);
        let mut buffer = [0u8; SYSINFO_SIZE];
        let uptime = self.boot.elapsed().as_secs().min(i64::MAX as u64) as i64;
        put_i64(&mut buffer, 0, uptime);
        put_u64(&mut buffer, 32, total);
        put_u64(&mut buffer, 40, free);
        let procs = self.guest_process_count(process).min(u16::MAX as u32) as u16;
        put_u16(&mut buffer, 80, procs);
        put_u32(&mut buffer, 104, 1);
        if process.memory.write(info, &buffer).is_err() {
            return -(errno::EFAULT) as i64;
        }
        0
    }

    /// `prctl`.
    pub(super) fn sys_prctl(
        &mut self,
        process: &mut Process,
        option: i32,
        arg2: u64,
        arg3: u64,
        arg4: u64,
        arg5: u64,
    ) -> i64 {
        match option {
            PR_SET_PDEATHSIG => {
                if arg2 > 64 {
                    return -(errno::EINVAL) as i64;
                }
                process.set_pdeathsig(arg2 as i32);
                0
            }
            PR_GET_PDEATHSIG => {
                let value = process.pdeathsig();
                if process.memory.write(arg2, &value.to_le_bytes()).is_err() {
                    return -(errno::EFAULT) as i64;
                }
                0
            }
            PR_SET_DUMPABLE => {
                if arg2 > 2 {
                    return -(errno::EINVAL) as i64;
                }
                process.set_dumpable(arg2 as u32);
                0
            }
            PR_GET_DUMPABLE => process.dumpable() as i64,
            PR_SET_NAME => {
                let mut name = [0u8; 16];
                let mut len = 0;
                while len < 15 {
                    let mut byte = [0u8; 1];
                    if process.memory.read(arg2 + len as u64, &mut byte).is_err() {
                        return -(errno::EFAULT) as i64;
                    }
                    if byte[0] == 0 {
                        break;
                    }
                    name[len] = byte[0];
                    len += 1;
                }
                process.set_comm(name);
                0
            }
            PR_GET_NAME => {
                let comm = *process.comm();
                if process.memory.write(arg2, &comm).is_err() {
                    return -(errno::EFAULT) as i64;
                }
                0
            }
            PR_SET_NO_NEW_PRIVS => {
                if arg2 != 1 || arg3 != 0 || arg4 != 0 || arg5 != 0 {
                    return -(errno::EINVAL) as i64;
                }
                process.set_no_new_privs();
                0
            }
            PR_GET_NO_NEW_PRIVS => process.no_new_privs() as i64,
            // The runtime already enforces a fixed syscall surface and never
            // executes guest code natively, so installing a guest seccomp
            // filter is accepted as a no-op rather than weakening isolation.
            PR_SET_SECCOMP => {
                if arg2 != SECCOMP_MODE_STRICT && arg2 != SECCOMP_MODE_FILTER {
                    return -(errno::EINVAL) as i64;
                }
                if arg2 == SECCOMP_MODE_FILTER && arg3 == 0 {
                    return -(errno::EFAULT) as i64;
                }
                0
            }
            _ => -(errno::EINVAL) as i64,
        }
    }

    /// `set_tid_address`.
    pub(super) fn sys_set_tid_address(&mut self, process: &mut Process, addr: u64) -> i64 {
        let tid = process.current_tid();
        process.current_thread_mut().clear_child_tid = (addr != 0).then_some(addr);
        tid as i64
    }

    /// `set_robust_list`.
    pub(super) fn sys_set_robust_list(&self, _head: u64, len: u64) -> i64 {
        if len == 24 {
            0
        } else {
            -(errno::EINVAL) as i64
        }
    }

    /// `rseq`.
    ///
    /// The runtime does not register restartable sequences; the call returns
    /// `ENOSYS`, which makes libc fall back to plain atomics.
    pub(super) fn sys_rseq(
        &self,
        _rseq: u64,
        _len: u64,
        _flags: u64,
        _sig: u64,
    ) -> i64 {
        -(errno::ENOSYS) as i64
    }

    /// `sched_getaffinity`.
    pub(super) fn sys_sched_getaffinity(
        &mut self,
        process: &mut Process,
        pid: i32,
        cpusetsize: u64,
        mask: u64,
    ) -> i64 {
        if pid < 0 || (pid != 0 && pid as u32 != process.pid()) {
            return -(errno::ESRCH) as i64;
        }
        if cpusetsize < 8 || cpusetsize % 8 != 0 {
            return -(errno::EINVAL) as i64;
        }
        if process
            .memory
            .check_access(mask, 8, Permissions::WRITE)
            .is_err()
        {
            return -(errno::EFAULT) as i64;
        }
        let affinity = 1u64;
        if process.memory.write(mask, &affinity.to_le_bytes()).is_err() {
            return -(errno::EFAULT) as i64;
        }
        8
    }

    /// `prlimit64`.
    pub(super) fn sys_prlimit64(
        &self,
        process: &mut Process,
        pid: i32,
        resource: u64,
        new_limit: u64,
        old_limit: u64,
    ) -> i64 {
        if pid < 0 || (pid != 0 && pid as u32 != process.pid()) {
            return -(errno::ESRCH) as i64;
        }
        if resource >= RLIMIT_COUNT as u64 {
            return -(errno::EINVAL) as i64;
        }
        let resource = resource as usize;
        let Some((current_cur, current_max)) = process.rlimit(resource) else {
            return -(errno::EINVAL) as i64;
        };
        if old_limit != 0
            && process
                .memory
                .check_access(old_limit, RLIMIT_SIZE as u64, Permissions::WRITE)
                .is_err()
        {
            return -(errno::EFAULT) as i64;
        }
        if new_limit != 0 {
            let mut buffer = [0u8; RLIMIT_SIZE];
            if process.memory.read(new_limit, &mut buffer).is_err() {
                return -(errno::EFAULT) as i64;
            }
            let cur = u64::from_le_bytes(buffer[..8].try_into().unwrap());
            let max = u64::from_le_bytes(buffer[8..].try_into().unwrap());
            if cur > max {
                return -(errno::EINVAL) as i64;
            }
            if !process.set_rlimit(resource, (cur, max)) {
                return -(errno::EINVAL) as i64;
            }
        }
        if old_limit != 0 {
            let mut buffer = [0u8; RLIMIT_SIZE];
            put_u64(&mut buffer, 0, current_cur);
            put_u64(&mut buffer, 8, current_max);
            if process.memory.write(old_limit, &buffer).is_err() {
                return -(errno::EFAULT) as i64;
            }
        }
        0
    }

    /// `getcwd`.
    pub(super) fn sys_getcwd(&mut self, process: &mut Process, buf: u64, size: u64) -> i64 {
        let mut bytes = path_bytes(process.cwd());
        bytes.push(0);
        if size < bytes.len() as u64 {
            return -(errno::ERANGE) as i64;
        }
        if process.memory.write(buf, &bytes).is_err() {
            return -(errno::EFAULT) as i64;
        }
        bytes.len() as i64
    }

    /// `chdir`.
    pub(super) fn sys_chdir(&mut self, process: &mut Process, path_addr: u64) -> i64 {
        let path = match read_path(process, path_addr) {
            Ok(path) => path,
            Err(errno) => return -(errno) as i64,
        };
        let base = process.cwd().to_path_buf();
        let resolved = match self.vfs.resolve(&base, &path) {
            Ok(resolved) => resolved,
            Err(err) => return -(err.errno()) as i64,
        };
        let metadata = match self.vfs.statat(&base, &path, false) {
            Ok(metadata) => metadata,
            Err(err) => return -(err.errno()) as i64,
        };
        if metadata.mode & 0o170000 != 0o040000 {
            return -(errno::ENOTDIR) as i64;
        }
        process.set_cwd(resolved.guest);
        0
    }

    /// `fchdir`.
    pub(super) fn sys_fchdir(&mut self, process: &mut Process, fd: i32) -> i64 {
        let cwd = match process.fds.get(fd) {
            Some(FileDescriptor::File(file)) => {
                let guard = lock_file(file);
                match guard.is_directory() {
                    Ok(true) => guard.guest_path().to_path_buf(),
                    Ok(false) => return -(errno::ENOTDIR) as i64,
                    Err(err) => return -(io_errno(&err)) as i64,
                }
            }
            Some(_) => return -(errno::ENOTDIR) as i64,
            None => return -(errno::EBADF) as i64,
        };
        process.set_cwd(cwd);
        0
    }

    /// `statfs`.
    pub(super) fn sys_statfs(&self, process: &mut Process, path_addr: u64, buf: u64) -> i64 {
        let path = match read_path(process, path_addr) {
            Ok(path) => path,
            Err(errno) => return -(errno) as i64,
        };
        let base = match base_for(process, AT_FDCWD, &path) {
            Ok(base) => base,
            Err(errno) => return -(errno) as i64,
        };
        if let Err(err) = self.vfs.statat(&base, &path, false) {
            return -(err.errno()) as i64;
        }
        let buffer = statfs_bytes();
        if process.memory.write(buf, &buffer).is_err() {
            return -(errno::EFAULT) as i64;
        }
        0
    }

    /// `fstatfs`.
    pub(super) fn sys_fstatfs(&self, process: &mut Process, fd: i32, buf: u64) -> i64 {
        if process.fds.get(fd).is_none() {
            return -(errno::EBADF) as i64;
        }
        let buffer = statfs_bytes();
        if process.memory.write(buf, &buffer).is_err() {
            return -(errno::EFAULT) as i64;
        }
        0
    }

    /// `ioctl`.
    pub(super) fn sys_ioctl(
        &mut self,
        process: &mut Process,
        fd: i32,
        request: u64,
        arg: u64,
    ) -> i64 {
        let descriptor = match process.fds.get(fd) {
            None => return -(errno::EBADF) as i64,
            Some(descriptor) => descriptor.clone(),
        };
        match descriptor {
            FileDescriptor::File(file) => {
                let mut guard = lock_file(&file);
                match request {
                    TCGETS => {
                        let Some(buffer) = guard.device_termios() else {
                            return -(errno::ENOTTY) as i64;
                        };
                        if process.memory.write(arg, &buffer).is_err() {
                            return -(errno::EFAULT) as i64;
                        }
                        0
                    }
                    TCSETS | TCSETSW | TCSETSF => {
                        let mut buffer = [0u8; TERMIOS_SIZE];
                        if process.memory.read(arg, &mut buffer).is_err() {
                            return -(errno::EFAULT) as i64;
                        }
                        if guard.set_device_termios(&buffer) {
                            0
                        } else {
                            -(errno::ENOTTY) as i64
                        }
                    }
                    TIOCGWINSZ => {
                        let Some(buffer) = guard.device_winsize() else {
                            return -(errno::ENOTTY) as i64;
                        };
                        if process.memory.write(arg, &buffer).is_err() {
                            return -(errno::EFAULT) as i64;
                        }
                        0
                    }
                    TIOCSWINSZ => {
                        let mut buffer = [0u8; WINSIZE_SIZE];
                        if process.memory.read(arg, &mut buffer).is_err() {
                            return -(errno::EFAULT) as i64;
                        }
                        if guard.set_device_winsize(&buffer) {
                            0
                        } else {
                            -(errno::ENOTTY) as i64
                        }
                    }
                    TIOCGPTN => {
                        let Some(number) = guard.device_pty_number() else {
                            return -(errno::ENOTTY) as i64;
                        };
                        if process.memory.write(arg, &number.to_le_bytes()).is_err() {
                            return -(errno::EFAULT) as i64;
                        }
                        0
                    }
                    TIOCSPTLCK => {
                        let mut bytes = [0u8; 4];
                        if process.memory.read(arg, &mut bytes).is_err() {
                            return -(errno::EFAULT) as i64;
                        }
                        let locked = i32::from_le_bytes(bytes) != 0;
                        if guard.set_device_pty_lock(locked) {
                            0
                        } else {
                            -(errno::ENOTTY) as i64
                        }
                    }
                    _ => -(errno::ENOTTY) as i64,
                }
            }
            FileDescriptor::Stdin
            | FileDescriptor::Stdout
            | FileDescriptor::Stderr => match request {
                TCGETS => {
                    let buffer = termios_bytes();
                    if process.memory.write(arg, &buffer).is_err() {
                        return -(errno::EFAULT) as i64;
                    }
                    0
                }
                TCSETS | TCSETSW | TCSETSF => {
                    let mut buffer = [0u8; TERMIOS_SIZE];
                    if process.memory.read(arg, &mut buffer).is_err() {
                        return -(errno::EFAULT) as i64;
                    }
                    0
                }
                TIOCGWINSZ => {
                    let mut buffer = [0u8; WINSIZE_SIZE];
                    put_u16(&mut buffer, 0, 24);
                    put_u16(&mut buffer, 2, 80);
                    put_u16(&mut buffer, 4, 0);
                    put_u16(&mut buffer, 6, 0);
                    if process.memory.write(arg, &buffer).is_err() {
                        return -(errno::EFAULT) as i64;
                    }
                    0
                }
                TIOCSWINSZ => {
                    let mut buffer = [0u8; WINSIZE_SIZE];
                    if process.memory.read(arg, &mut buffer).is_err() {
                        return -(errno::EFAULT) as i64;
                    }
                    0
                }
                _ => -(errno::ENOTTY) as i64,
            },
            _ => -(errno::ENOTTY) as i64,
        }
    }

    /// `fallocate`.
    pub(super) fn sys_fallocate(
        &self,
        process: &mut Process,
        fd: i32,
        mode: i32,
        offset: i64,
        len: i64,
    ) -> i64 {
        if mode != 0 {
            return -(errno::ENOTSUP) as i64;
        }
        if offset < 0 || len <= 0 {
            return -(errno::EINVAL) as i64;
        }
        let end = match offset.checked_add(len) {
            Some(end) if end >= 0 => end as u64,
            _ => return -(errno::EFBIG) as i64,
        };
        match process.fds.get(fd) {
            None => -(errno::EBADF) as i64,
            Some(FileDescriptor::File(file)) => {
                let mut guard = lock_file(file);
                if !guard.writable() {
                    return -(errno::EBADF) as i64;
                }
                let offset = offset as u64;
                let len = end - offset;
                match guard.allocate(offset, len) {
                    Ok(()) => 0,
                    Err(err) => -(err.errno()) as i64,
                }
            }
            Some(_) => -(errno::ENODEV) as i64,
        }
    }

    /// `clock_getres`.
    pub(super) fn sys_clock_getres(&mut self, process: &mut Process, clock: i32, res: u64) -> i64 {
        if !clock_supported(clock) {
            return -(errno::EINVAL) as i64;
        }
        if res == 0 {
            return 0;
        }
        let mut buffer = [0u8; 16];
        put_i64(&mut buffer, 0, 0);
        put_i64(&mut buffer, 8, 1);
        if process.memory.write(res, &buffer).is_err() {
            return -(errno::EFAULT) as i64;
        }
        0
    }
}

/// Returns the guest `struct termios` for a standard terminal.
fn termios_bytes() -> [u8; TERMIOS_SIZE] {
    let mut buffer = [0u8; TERMIOS_SIZE];
    put_u32(&mut buffer, 0, 0x500); // ICRNL | IXON
    put_u32(&mut buffer, 4, 0x5); // OPOST | ONLCR
    put_u32(&mut buffer, 8, 0x8bf); // B38400 | CS8 | CREAD | CLOCAL
    put_u32(&mut buffer, 12, 0x8a3b); // ISIG | ICANON | ECHO | ECHOE | ECHOK | ECHOCTL | ECHOKE | IEXTEN
    buffer[17..24].copy_from_slice(&[3, 28, 127, 21, 4, 0, 1]); // VINTR, VQUIT, VERASE, VKILL, VEOF, VTIME, VMIN
    buffer
}

/// Returns the guest `struct statfs` for the guest filesystem.
fn statfs_bytes() -> [u8; STATFS_SIZE] {
    let mut buffer = [0u8; STATFS_SIZE];
    put_u64(&mut buffer, 0, TMPFS_MAGIC);
    put_u64(&mut buffer, 8, 4096); // f_bsize
    put_u64(&mut buffer, 16, 262_144); // f_blocks
    put_u64(&mut buffer, 24, 131_072); // f_bfree
    put_u64(&mut buffer, 32, 131_072); // f_bavail
    put_u64(&mut buffer, 40, 65_536); // f_files
    put_u64(&mut buffer, 48, 32_768); // f_ffree
    put_u64(&mut buffer, 56, 0); // f_fsid
    put_u64(&mut buffer, 64, 255); // f_namelen
    put_u64(&mut buffer, 72, 4096); // f_frsize
    put_u64(&mut buffer, 80, 0); // f_flags
    buffer
}

#[cfg(test)]
mod tests {
    use super::super::nr;
    use super::super::test_support::{call, setup, write_path};
    use super::super::{
        CLOCK_BOOTTIME, CLOCK_MONOTONIC, CLOCK_MONOTONIC_COARSE, CLOCK_MONOTONIC_RAW,
        CLOCK_PROCESS_CPUTIME_ID, CLOCK_REALTIME, CLOCK_REALTIME_COARSE, CLOCK_THREAD_CPUTIME_ID,
    };
    use super::*;
    use std::io::Read;
    use std::path::Path;

    use crate::host::HeadlessHost;
    use crate::memory::{AddressSpace, MAX_MAPPED_PAGES, PAGE_SIZE};
    use crate::process::{RunOutcome, FD_CLOEXEC};
    use crate::test_image::TempDir;
    use crate::vfs::{Vfs, GUEST_GID, GUEST_UID};

    fn read_u16(process: &Process, addr: u64) -> u16 {
        let mut bytes = [0u8; 2];
        process.memory.read(addr, &mut bytes).unwrap();
        u16::from_le_bytes(bytes)
    }

    fn read_u32(process: &Process, addr: u64) -> u32 {
        let mut bytes = [0u8; 4];
        process.memory.read(addr, &mut bytes).unwrap();
        u32::from_le_bytes(bytes)
    }

    fn read_i32(process: &Process, addr: u64) -> i32 {
        read_u32(process, addr) as i32
    }

    fn read_u64(process: &Process, addr: u64) -> u64 {
        let mut bytes = [0u8; 8];
        process.memory.read(addr, &mut bytes).unwrap();
        u64::from_le_bytes(bytes)
    }

    fn uts_field(buffer: &[u8], index: usize) -> &[u8] {
        &buffer[index * UTS_FIELD..(index + 1) * UTS_FIELD]
    }

    #[test]
    fn identity_and_session_calls_report_the_single_guest() {
        let (_temp, mut kernel, mut process) = setup("system-identity");
        assert_eq!(call(&mut kernel, &mut process, nr::GETUID, [0; 6]), GUEST_UID as i64);
        assert_eq!(call(&mut kernel, &mut process, nr::GETEUID, [0; 6]), GUEST_UID as i64);
        assert_eq!(call(&mut kernel, &mut process, nr::GETGID, [0; 6]), GUEST_GID as i64);
        assert_eq!(call(&mut kernel, &mut process, nr::GETEGID, [0; 6]), GUEST_GID as i64);
        assert_eq!(call(&mut kernel, &mut process, nr::GETPPID, [0; 6]), 0);

        assert_eq!(
            call(&mut kernel, &mut process, nr::SETUID, [GUEST_UID as u64, 0, 0, 0, 0, 0]),
            0
        );
        assert_eq!(
            call(&mut kernel, &mut process, nr::SETUID, [0, 0, 0, 0, 0, 0]),
            -(errno::EPERM) as i64
        );
        assert_eq!(
            call(&mut kernel, &mut process, nr::SETUID, [u32::MAX as u64, 0, 0, 0, 0, 0]),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            call(&mut kernel, &mut process, nr::SETGID, [GUEST_GID as u64, 0, 0, 0, 0, 0]),
            0
        );
        assert_eq!(
            call(&mut kernel, &mut process, nr::SETGID, [0, 0, 0, 0, 0, 0]),
            -(errno::EPERM) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SETRESUID,
                [u32::MAX as u64, GUEST_UID as u64, u32::MAX as u64, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SETRESUID,
                [0, GUEST_UID as u64, GUEST_UID as u64, 0, 0, 0]
            ),
            -(errno::EPERM) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SETRESGID,
                [u32::MAX as u64, u32::MAX as u64, u32::MAX as u64, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SETRESGID,
                [GUEST_GID as u64, 0, u32::MAX as u64, 0, 0, 0]
            ),
            -(errno::EPERM) as i64
        );

        let pid = process.pid();
        assert_eq!(
            call(&mut kernel, &mut process, nr::GETPGID, [0, 0, 0, 0, 0, 0]),
            pid as i64
        );
        assert_eq!(
            call(&mut kernel, &mut process, nr::GETPGID, [pid as u64, 0, 0, 0, 0, 0]),
            pid as i64
        );
        assert_eq!(
            call(&mut kernel, &mut process, nr::GETPGID, [pid as u64 + 1, 0, 0, 0, 0, 0]),
            -(errno::ESRCH) as i64
        );
        assert_eq!(
            call(&mut kernel, &mut process, nr::GETPGID, [(-1i64) as u64, 0, 0, 0, 0, 0]),
            -(errno::ESRCH) as i64
        );
        assert_eq!(
            call(&mut kernel, &mut process, nr::SETPGID, [0, 0, 0, 0, 0, 0]),
            0
        );
        assert_eq!(process.pgid(), pid);
        assert_eq!(
            call(&mut kernel, &mut process, nr::SETPGID, [pid as u64, 0, 0, 0, 0, 0]),
            0
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SETPGID,
                [pid as u64 + 1, 0, 0, 0, 0, 0]
            ),
            -(errno::ESRCH) as i64
        );
        assert_eq!(
            call(&mut kernel, &mut process, nr::SETPGID, [0, pid as u64 + 1, 0, 0, 0, 0]),
            -(errno::EPERM) as i64
        );
        assert_eq!(
            call(&mut kernel, &mut process, nr::SETPGID, [(-1i64) as u64, 0, 0, 0, 0, 0]),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            call(&mut kernel, &mut process, nr::SETPGID, [0, (-1i64) as u64, 0, 0, 0, 0]),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            call(&mut kernel, &mut process, nr::SETSID, [0; 6]),
            pid as i64
        );
        assert_eq!(process.pgid(), pid);
        assert_eq!(process.sid(), pid);
    }

    #[test]
    fn umask_is_returned_and_applies_to_new_inodes() {
        let (temp, mut kernel, mut process) = setup("system-umask");
        assert_eq!(
            call(&mut kernel, &mut process, nr::UMASK, [0o022, 0, 0, 0, 0, 0]),
            0o022
        );
        assert_eq!(process.umask(), 0o022);
        assert_eq!(
            call(&mut kernel, &mut process, nr::UMASK, [0o077, 0, 0, 0, 0, 0]),
            0o022
        );
        assert_eq!(process.umask(), 0o077);

        write_path(&mut process, 0x1000, "/masked");
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::MKDIRAT,
                [AT_FDCWD as i64 as u64, 0x1000, 0o777, 0, 0, 0]
            ),
            0
        );
        let dir_mode = std::fs::metadata(temp.path().join("root/masked"))
            .unwrap()
            .permissions();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(dir_mode.mode() & 0o777, 0o700);
        }

        write_path(&mut process, 0x1100, "/masked/file");
        let fd = call(
            &mut kernel,
            &mut process,
            nr::OPENAT,
            [AT_FDCWD as i64 as u64, 0x1100, 0o100 | 2, 0o666, 0, 0],
        );
        assert!(fd >= 3);
        assert_eq!(
            call(&mut kernel, &mut process, nr::FSTAT, [fd as u64, 0x1200, 0, 0, 0, 0]),
            0
        );
        assert_eq!(read_u32(&process, 0x1210) & 0o777, 0o600);
        assert_eq!(call(&mut kernel, &mut process, nr::CLOSE, [fd as u64, 0, 0, 0, 0, 0]), 0);
    }

    #[test]
    fn uname_fills_the_aarch64_utsname_and_rejects_bad_pointers() {
        let (_temp, mut kernel, mut process) = setup("system-uname");
        assert_eq!(
            call(&mut kernel, &mut process, nr::UNAME, [0x1000, 0, 0, 0, 0, 0]),
            0
        );
        let mut buffer = [0u8; UTSNAME_SIZE];
        process.memory.read(0x1000, &mut buffer).unwrap();
        let sysname = uts_field(&buffer, 0);
        assert_eq!(&sysname[..6], b"Linux\0");
        assert!(sysname[6..].iter().all(|&byte| byte == 0));
        assert_eq!(&uts_field(&buffer, 1)[..5], b"anix\0");
        assert_eq!(&uts_field(&buffer, 2)[..6], b"6.6.0\0");
        assert_eq!(&uts_field(&buffer, 3)[..12], b"#1 SMP anix\0");
        assert_eq!(&uts_field(&buffer, 4)[..8], b"aarch64\0");
        assert!(uts_field(&buffer, 5).iter().all(|&byte| byte == 0));
        assert_eq!(
            call(&mut kernel, &mut process, nr::UNAME, [0xDEAD_0000, 0, 0, 0, 0, 0]),
            -(errno::EFAULT) as i64
        );
    }

    #[test]
    fn prctl_roundtrips_names_dumpable_pdeathsig_and_no_new_privs() {
        let (_temp, mut kernel, mut process) = setup("system-prctl");
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PRCTL,
                [PR_GET_DUMPABLE as u64, 0, 0, 0, 0, 0]
            ),
            1
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PRCTL,
                [PR_SET_DUMPABLE as u64, 0, 0, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PRCTL,
                [PR_GET_DUMPABLE as u64, 0, 0, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PRCTL,
                [PR_SET_DUMPABLE as u64, 2, 0, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PRCTL,
                [PR_GET_DUMPABLE as u64, 0, 0, 0, 0, 0]
            ),
            2
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PRCTL,
                [PR_SET_DUMPABLE as u64, 3, 0, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );

        write_path(&mut process, 0x1000, "my-busybox-name-12345");
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PRCTL,
                [PR_SET_NAME as u64, 0x1000, 0, 0, 0, 0]
            ),
            0
        );
        assert_eq!(&process.comm()[..15], b"my-busybox-name");
        assert_eq!(process.comm()[15], 0);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PRCTL,
                [PR_GET_NAME as u64, 0x1100, 0, 0, 0, 0]
            ),
            0
        );
        let mut name = [0u8; 16];
        process.memory.read(0x1100, &mut name).unwrap();
        assert_eq!(&name[..15], b"my-busybox-name");
        assert_eq!(name[15], 0);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PRCTL,
                [PR_SET_NAME as u64, 0xDEAD_0000, 0, 0, 0, 0]
            ),
            -(errno::EFAULT) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PRCTL,
                [PR_GET_NAME as u64, 0xDEAD_0000, 0, 0, 0, 0]
            ),
            -(errno::EFAULT) as i64
        );

        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PRCTL,
                [PR_SET_PDEATHSIG as u64, 9, 0, 0, 0, 0]
            ),
            0
        );
        assert_eq!(process.pdeathsig(), 9);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PRCTL,
                [PR_GET_PDEATHSIG as u64, 0x1100, 0, 0, 0, 0]
            ),
            0
        );
        assert_eq!(read_i32(&process, 0x1100), 9);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PRCTL,
                [PR_SET_PDEATHSIG as u64, 65, 0, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PRCTL,
                [PR_GET_PDEATHSIG as u64, 0xDEAD_0000, 0, 0, 0, 0]
            ),
            -(errno::EFAULT) as i64
        );

        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PRCTL,
                [PR_GET_NO_NEW_PRIVS as u64, 0, 0, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PRCTL,
                [PR_SET_NO_NEW_PRIVS as u64, 1, 0, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PRCTL,
                [PR_GET_NO_NEW_PRIVS as u64, 0, 0, 0, 0, 0]
            ),
            1
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PRCTL,
                [PR_SET_NO_NEW_PRIVS as u64, 0, 0, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        // A guest seccomp filter is accepted as a runtime-enforced no-op.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PRCTL,
                [PR_SET_SECCOMP as u64, SECCOMP_MODE_FILTER, 0x1400, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PRCTL,
                [PR_SET_SECCOMP as u64, 3, 0x1400, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PRCTL,
                [PR_SET_SECCOMP as u64, SECCOMP_MODE_FILTER, 0, 0, 0, 0]
            ),
            -(errno::EFAULT) as i64
        );
        assert_eq!(
            call(&mut kernel, &mut process, nr::PRCTL, [999, 0, 0, 0, 0, 0]),
            -(errno::EINVAL) as i64
        );
    }

    #[test]
    fn startup_knobs_cover_tid_robust_list_rseq_and_affinity() {
        let (_temp, mut kernel, mut process) = setup("system-startup");
        let tid = process.current_tid();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SET_TID_ADDRESS,
                [0x1234, 0, 0, 0, 0, 0]
            ),
            tid as i64
        );
        assert_eq!(process.current_thread().clear_child_tid, Some(0x1234));
        assert_eq!(
            call(&mut kernel, &mut process, nr::SET_TID_ADDRESS, [0, 0, 0, 0, 0, 0]),
            tid as i64
        );
        assert_eq!(process.current_thread().clear_child_tid, None);

        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SET_ROBUST_LIST,
                [0x1000, 24, 0, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SET_ROBUST_LIST,
                [0x1000, 16, 0, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::RSEQ,
                [0x1000, 32, 0, 0, 0, 0]
            ),
            -(errno::ENOSYS) as i64
        );

        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SCHED_GETAFFINITY,
                [0, 8, 0x1000, 0, 0, 0]
            ),
            8
        );
        assert_eq!(read_u64(&process, 0x1000), 1);
        let pid = process.pid();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SCHED_GETAFFINITY,
                [pid as u64, 16, 0x1000, 0, 0, 0]
            ),
            8
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SCHED_GETAFFINITY,
                [0, 4, 0x1000, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SCHED_GETAFFINITY,
                [0, 12, 0x1000, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SCHED_GETAFFINITY,
                [999, 8, 0x1000, 0, 0, 0]
            ),
            -(errno::ESRCH) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::SCHED_GETAFFINITY,
                [0, 8, 0xDEAD_0000, 0, 0, 0]
            ),
            -(errno::EFAULT) as i64
        );
    }

    #[test]
    fn prlimit64_reads_updates_and_validates_limits() {
        let (_temp, mut kernel, mut process) = setup("system-prlimit");
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PRLIMIT64,
                [0, 7, 0, 0x1000, 0, 0]
            ),
            0
        );
        assert_eq!(read_u64(&process, 0x1000), 1024);
        assert_eq!(read_u64(&process, 0x1008), 1_048_576);

        process.memory.write_u64(0x1100, 512).unwrap();
        process.memory.write_u64(0x1108, 2048).unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PRLIMIT64,
                [0, 7, 0x1100, 0x1200, 0, 0]
            ),
            0
        );
        assert_eq!(read_u64(&process, 0x1200), 1024);
        assert_eq!(read_u64(&process, 0x1208), 1_048_576);
        assert_eq!(process.rlimit(7), Some((512, 2048)));

        process.memory.write_u64(0x1100, 9).unwrap();
        process.memory.write_u64(0x1108, 5).unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PRLIMIT64,
                [0, 7, 0x1100, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PRLIMIT64,
                [0, 16, 0, 0x1000, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PRLIMIT64,
                [0, 7, 0xDEAD_0000, 0, 0, 0]
            ),
            -(errno::EFAULT) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PRLIMIT64,
                [0, 7, 0, 0xDEAD_0000, 0, 0]
            ),
            -(errno::EFAULT) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PRLIMIT64,
                [999, 7, 0, 0x1000, 0, 0]
            ),
            -(errno::ESRCH) as i64
        );
        assert_eq!(process.rlimit(7), Some((512, 2048)));
    }

    #[test]
    fn getcwd_chdir_and_fchdir_track_the_guest_working_directory() {
        let (temp, mut kernel, mut process) = setup("system-chdir");
        let root = temp.path().join("root");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("file"), b"x").unwrap();
        std::fs::write(root.join("sub/inside.txt"), b"inside").unwrap();

        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::GETCWD,
                [0x1000, 1, 0, 0, 0, 0]
            ),
            -(errno::ERANGE) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::GETCWD,
                [0x1000, 64, 0, 0, 0, 0]
            ),
            2
        );
        let mut cwd = [0u8; 2];
        process.memory.read(0x1000, &mut cwd).unwrap();
        assert_eq!(&cwd, b"/\0");
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::GETCWD,
                [0xDEAD_0000, 64, 0, 0, 0, 0]
            ),
            -(errno::EFAULT) as i64
        );

        write_path(&mut process, 0x1100, "/sub");
        assert_eq!(
            call(&mut kernel, &mut process, nr::CHDIR, [0x1100, 0, 0, 0, 0, 0]),
            0
        );
        assert_eq!(process.cwd(), Path::new("/sub"));
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::GETCWD,
                [0x1200, 64, 0, 0, 0, 0]
            ),
            5
        );
        let mut cwd = [0u8; 5];
        process.memory.read(0x1200, &mut cwd).unwrap();
        assert_eq!(&cwd, b"/sub\0");

        // Relative *at calls resolve against the working directory.
        write_path(&mut process, 0x1300, "inside.txt");
        let fd = call(
            &mut kernel,
            &mut process,
            nr::OPENAT,
            [AT_FDCWD as i64 as u64, 0x1300, 0, 0, 0, 0]
        );
        assert!(fd >= 3);
        assert_eq!(call(&mut kernel, &mut process, nr::CLOSE, [fd as u64, 0, 0, 0, 0, 0]), 0);

        write_path(&mut process, 0x1100, "..");
        assert_eq!(
            call(&mut kernel, &mut process, nr::CHDIR, [0x1100, 0, 0, 0, 0, 0]),
            0
        );
        assert_eq!(process.cwd(), Path::new("/"));
        write_path(&mut process, 0x1100, "/file");
        assert_eq!(
            call(&mut kernel, &mut process, nr::CHDIR, [0x1100, 0, 0, 0, 0, 0]),
            -(errno::ENOTDIR) as i64
        );
        write_path(&mut process, 0x1100, "/missing");
        assert_eq!(
            call(&mut kernel, &mut process, nr::CHDIR, [0x1100, 0, 0, 0, 0, 0]),
            -(errno::ENOENT) as i64
        );
        assert_eq!(
            call(&mut kernel, &mut process, nr::CHDIR, [0xDEAD_0000, 0, 0, 0, 0, 0]),
            -(errno::EFAULT) as i64
        );

        write_path(&mut process, 0x1100, "/sub");
        let dir_fd = call(
            &mut kernel,
            &mut process,
            nr::OPENAT,
            [AT_FDCWD as i64 as u64, 0x1100, 0o200000, 0, 0, 0],
        );
        assert!(dir_fd >= 3);
        write_path(&mut process, 0x1100, "/");
        assert_eq!(
            call(&mut kernel, &mut process, nr::CHDIR, [0x1100, 0, 0, 0, 0, 0]),
            0
        );
        assert_eq!(
            call(&mut kernel, &mut process, nr::FCHDIR, [dir_fd as u64, 0, 0, 0, 0, 0]),
            0
        );
        assert_eq!(process.cwd(), Path::new("/sub"));
        assert_eq!(
            call(&mut kernel, &mut process, nr::FCHDIR, [999, 0, 0, 0, 0, 0]),
            -(errno::EBADF) as i64
        );
        assert_eq!(
            call(&mut kernel, &mut process, nr::FCHDIR, [0, 0, 0, 0, 0, 0]),
            -(errno::ENOTDIR) as i64
        );
        write_path(&mut process, 0x1100, "/file");
        let file_fd = call(
            &mut kernel,
            &mut process,
            nr::OPENAT,
            [AT_FDCWD as i64 as u64, 0x1100, 0, 0, 0, 0],
        );
        assert!(file_fd >= 3);
        assert_eq!(
            call(&mut kernel, &mut process, nr::FCHDIR, [file_fd as u64, 0, 0, 0, 0, 0]),
            -(errno::ENOTDIR) as i64
        );
        assert_eq!(call(&mut kernel, &mut process, nr::CLOSE, [file_fd as u64, 0, 0, 0, 0, 0]), 0);
        assert_eq!(call(&mut kernel, &mut process, nr::CLOSE, [dir_fd as u64, 0, 0, 0, 0, 0]), 0);
    }

    #[test]
    fn statfs_and_fstatfs_fill_sane_fields_and_validate_descriptors() {
        let (_temp, mut kernel, mut process) = setup("system-statfs");
        write_path(&mut process, 0x1000, "/");
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::STATFS,
                [0x1000, 0x1200, 0, 0, 0, 0]
            ),
            0
        );
        assert_eq!(read_u64(&process, 0x1200), TMPFS_MAGIC);
        assert_eq!(read_u64(&process, 0x1208), 4096);
        assert_eq!(read_u64(&process, 0x1210), 262_144);
        assert_eq!(read_u64(&process, 0x1240), 255);
        assert_eq!(read_u64(&process, 0x1248), 4096);

        write_path(&mut process, 0x1100, "/missing");
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::STATFS,
                [0x1100, 0x1200, 0, 0, 0, 0]
            ),
            -(errno::ENOENT) as i64
        );
        write_path(&mut process, 0x1100, "/");
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::STATFS,
                [0xDEAD_0000, 0x1200, 0, 0, 0, 0]
            ),
            -(errno::EFAULT) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::STATFS,
                [0x1100, 0xDEAD_0000, 0, 0, 0, 0]
            ),
            -(errno::EFAULT) as i64
        );

        process.memory.write(0x1300, &[0u8; STATFS_SIZE]).unwrap();
        assert_eq!(
            call(&mut kernel, &mut process, nr::FSTATFS, [1, 0x1300, 0, 0, 0, 0]),
            0
        );
        assert_eq!(read_u64(&process, 0x1300), TMPFS_MAGIC);
        assert_eq!(
            call(&mut kernel, &mut process, nr::FSTATFS, [999, 0x1300, 0, 0, 0, 0]),
            -(errno::EBADF) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FSTATFS,
                [1, 0xDEAD_0000, 0, 0, 0, 0]
            ),
            -(errno::EFAULT) as i64
        );
    }

    #[test]
    fn fcntl_reports_and_updates_status_flags_and_dups_cloexec() {
        let (_temp, mut kernel, mut process) = setup("system-fcntl");
        write_path(&mut process, 0x1000, "/fcntl-file");
        let flags = 2 | 0o2000 | 0o4000; // O_RDWR | O_APPEND | O_NONBLOCK
        let fd = call(
            &mut kernel,
            &mut process,
            nr::OPENAT,
            [AT_FDCWD as i64 as u64, 0x1000, (0o100 | flags) as u64, 0, 0, 0],
        );
        assert!(fd >= 3);
        assert_eq!(
            call(&mut kernel, &mut process, nr::FCNTL, [fd as u64, 3, 0, 0, 0, 0]),
            flags as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FCNTL,
                [fd as u64, 4, (1 | 0o2000) as u64, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(&mut kernel, &mut process, nr::FCNTL, [fd as u64, 3, 0, 0, 0, 0]),
            (2 | 0o2000) as i64
        );
        assert_eq!(
            call(&mut kernel, &mut process, nr::FCNTL, [999, 3, 0, 0, 0, 0]),
            -(errno::EBADF) as i64
        );
        assert_eq!(
            call(&mut kernel, &mut process, nr::FCNTL, [999, 4, 0, 0, 0, 0]),
            -(errno::EBADF) as i64
        );
        assert_eq!(
            call(&mut kernel, &mut process, nr::FCNTL, [0, 3, 0, 0, 0, 0]),
            0
        );
        assert_eq!(
            call(&mut kernel, &mut process, nr::FCNTL, [1, 3, 0, 0, 0, 0]),
            1
        );
        let dup = call(
            &mut kernel,
            &mut process,
            nr::FCNTL,
            [fd as u64, 1030, 5, 0, 0, 0],
        );
        assert!(dup >= 5);
        assert_eq!(
            call(&mut kernel, &mut process, nr::FCNTL, [dup as u64, 1, 0, 0, 0, 0]),
            FD_CLOEXEC as i64
        );
        assert_eq!(
            call(&mut kernel, &mut process, nr::FCNTL, [dup as u64, 3, 0, 0, 0, 0]),
            (2 | 0o2000) as i64
        );
        assert_eq!(
            call(&mut kernel, &mut process, nr::FCNTL, [999, 1030, 5, 0, 0, 0]),
            -(errno::EBADF) as i64
        );
        assert_eq!(call(&mut kernel, &mut process, nr::CLOSE, [dup as u64, 0, 0, 0, 0, 0]), 0);
        assert_eq!(call(&mut kernel, &mut process, nr::CLOSE, [fd as u64, 0, 0, 0, 0, 0]), 0);
    }

    #[test]
    fn ioctl_serves_a_basic_terminal_and_rejects_other_descriptors() {
        let (_temp, mut kernel, mut process) = setup("system-ioctl");
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::IOCTL,
                [0, TCGETS, 0x1000, 0, 0, 0]
            ),
            0
        );
        assert_eq!(read_u32(&process, 0x1000), 0x500);
        assert_eq!(read_u32(&process, 0x1004), 0x5);
        assert_eq!(read_u32(&process, 0x1008), 0x8bf);
        assert_eq!(read_u32(&process, 0x100c), 0x8a3b);
        let mut cc = [0u8; 7];
        process.memory.read(0x1011, &mut cc).unwrap();
        assert_eq!(cc, [3, 28, 127, 21, 4, 0, 1]);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::IOCTL,
                [0, TCGETS, 0xDEAD_0000, 0, 0, 0]
            ),
            -(errno::EFAULT) as i64
        );
        for request in [TCSETS, TCSETSW, TCSETSF] {
            assert_eq!(
                call(
                    &mut kernel,
                    &mut process,
                    nr::IOCTL,
                    [1, request, 0x1000, 0, 0, 0]
                ),
                0
            );
            assert_eq!(
                call(
                    &mut kernel,
                    &mut process,
                    nr::IOCTL,
                    [1, request, 0xDEAD_0000, 0, 0, 0]
                ),
                -(errno::EFAULT) as i64
            );
        }
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::IOCTL,
                [0, TIOCGWINSZ, 0x1100, 0, 0, 0]
            ),
            0
        );
        assert_eq!(read_u16(&process, 0x1100), 24);
        assert_eq!(read_u16(&process, 0x1102), 80);
        assert_eq!(read_u16(&process, 0x1104), 0);
        assert_eq!(read_u16(&process, 0x1106), 0);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::IOCTL,
                [2, TIOCSWINSZ, 0x1100, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::IOCTL,
                [0, TIOCGWINSZ, 0xDEAD_0000, 0, 0, 0]
            ),
            -(errno::EFAULT) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::IOCTL,
                [0, 0x9999, 0x1000, 0, 0, 0]
            ),
            -(errno::ENOTTY) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::IOCTL,
                [999, TCGETS, 0x1000, 0, 0, 0]
            ),
            -(errno::EBADF) as i64
        );
        write_path(&mut process, 0x1000, "/tty-file");
        let fd = call(
            &mut kernel,
            &mut process,
            nr::OPENAT,
            [AT_FDCWD as i64 as u64, 0x1000, 0o100 | 2, 0, 0, 0],
        );
        assert!(fd >= 3);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::IOCTL,
                [fd as u64, TCGETS, 0x1200, 0, 0, 0]
            ),
            -(errno::ENOTTY) as i64
        );
        assert_eq!(call(&mut kernel, &mut process, nr::CLOSE, [fd as u64, 0, 0, 0, 0, 0]), 0);
    }

    #[test]
    fn fallocate_extends_files_and_reports_realistic_errors() {
        let (temp, mut kernel, mut process) = setup("system-fallocate");
        let root = temp.path().join("root");
        std::fs::write(root.join("ro"), b"data").unwrap();
        write_path(&mut process, 0x1000, "/falloc");
        let fd = call(
            &mut kernel,
            &mut process,
            nr::OPENAT,
            [AT_FDCWD as i64 as u64, 0x1000, 0o100 | 2, 0o644, 0, 0],
        );
        assert!(fd >= 3);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FALLOCATE,
                [fd as u64, 0, 10, 20, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(&mut kernel, &mut process, nr::LSEEK, [fd as u64, 0, 2, 0, 0, 0]),
            30
        );
        assert_eq!(std::fs::metadata(root.join("falloc")).unwrap().len(), 30);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FALLOCATE,
                [fd as u64, 0, 5, 5, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(&mut kernel, &mut process, nr::LSEEK, [fd as u64, 0, 2, 0, 0, 0]),
            30
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FALLOCATE,
                [fd as u64, 1, 0, 1, 0, 0]
            ),
            -(errno::ENOTSUP) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FALLOCATE,
                [fd as u64, 0, (-1i64) as u64, 5, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FALLOCATE,
                [fd as u64, 0, 0, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FALLOCATE,
                [fd as u64, 0, i64::MAX as u64, 1, 0, 0]
            ),
            -(errno::EFBIG) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FALLOCATE,
                [999, 0, 0, 1, 0, 0]
            ),
            -(errno::EBADF) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FALLOCATE,
                [0, 0, 0, 1, 0, 0]
            ),
            -(errno::ENODEV) as i64
        );
        write_path(&mut process, 0x1100, "/ro");
        let ro = call(
            &mut kernel,
            &mut process,
            nr::OPENAT,
            [AT_FDCWD as i64 as u64, 0x1100, 0, 0, 0, 0],
        );
        assert!(ro >= 3);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FALLOCATE,
                [ro as u64, 0, 0, 1, 0, 0]
            ),
            -(errno::EBADF) as i64
        );
        assert_eq!(call(&mut kernel, &mut process, nr::CLOSE, [ro as u64, 0, 0, 0, 0, 0]), 0);
        assert_eq!(call(&mut kernel, &mut process, nr::CLOSE, [fd as u64, 0, 0, 0, 0, 0]), 0);
    }

    #[test]
    fn sysinfo_reports_guest_runtime_state() {
        let (_temp, mut kernel, mut process) = setup("system-sysinfo");
        process.memory.write(0x1200, &[0xffu8; SYSINFO_SIZE]).unwrap();
        assert_eq!(
            call(&mut kernel, &mut process, nr::SYSINFO, [0x1200, 0, 0, 0, 0, 0]),
            0
        );
        let total = (MAX_MAPPED_PAGES as u64) * PAGE_SIZE;
        let free = total - 4 * PAGE_SIZE;
        let uptime = read_u64(&process, 0x1200) as i64;
        assert!((0..60).contains(&uptime));
        for offset in [8, 16, 24, 48, 56, 64, 72, 88, 96] {
            assert_eq!(read_u64(&process, 0x1200 + offset), 0, "offset {offset}");
        }
        assert_eq!(read_u64(&process, 0x1200 + 32), total);
        assert_eq!(read_u64(&process, 0x1200 + 40), free);
        assert_eq!(read_u16(&process, 0x1200 + 80), 1);
        assert_eq!(read_u32(&process, 0x1200 + 104), 1);

        // Dispatch refreshed the synthetic global proc files from the same
        // guest state, without leaking host values.
        let mut meminfo = String::new();
        kernel
            .vfs
            .open(Path::new("/"), Path::new("/proc/meminfo"), 0)
            .unwrap()
            .read_to_string(&mut meminfo)
            .unwrap();
        assert!(meminfo
            .lines()
            .any(|line| line.starts_with("MemTotal:") && line.ends_with("131072 kB")));
        assert!(meminfo
            .lines()
            .any(|line| line.starts_with("MemFree:") && line.ends_with("131056 kB")));
        let mut stat = String::new();
        kernel
            .vfs
            .open(Path::new("/"), Path::new("/proc/stat"), 0)
            .unwrap()
            .read_to_string(&mut stat)
            .unwrap();
        assert!(stat.contains("processes 1\n"));
        assert!(stat.contains("btime "));
        let mut mounts = String::new();
        kernel
            .vfs
            .open(Path::new("/"), Path::new("/proc/mounts"), 0)
            .unwrap()
            .read_to_string(&mut mounts)
            .unwrap();
        assert_eq!(mounts, "rootfs / rootfs rw 0 0\nproc /proc proc ro 0 0\n");

        assert_eq!(
            call(&mut kernel, &mut process, nr::SYSINFO, [0xDEAD_0000, 0, 0, 0, 0, 0]),
            -(errno::EFAULT) as i64
        );
    }

    #[test]
    fn clock_getres_reports_nanosecond_resolution() {
        let (_temp, mut kernel, mut process) = setup("system-clockres");
        for clock in [
            CLOCK_REALTIME,
            CLOCK_MONOTONIC,
            CLOCK_PROCESS_CPUTIME_ID,
            CLOCK_THREAD_CPUTIME_ID,
            CLOCK_MONOTONIC_RAW,
            CLOCK_REALTIME_COARSE,
            CLOCK_MONOTONIC_COARSE,
            CLOCK_BOOTTIME,
        ] {
            assert_eq!(
                call(&mut kernel, &mut process, nr::CLOCK_GETRES, [clock as u64, 0, 0, 0, 0, 0]),
                0,
                "clock {clock}"
            );
        }
        for clock in [CLOCK_REALTIME as u64, CLOCK_MONOTONIC as u64] {
            process.memory.write(0x1000, &[0xffu8; 16]).unwrap();
            assert_eq!(
                call(&mut kernel, &mut process, nr::CLOCK_GETRES, [clock, 0x1000, 0, 0, 0, 0]),
                0
            );
            assert_eq!(read_u64(&process, 0x1000), 0);
            assert_eq!(read_u64(&process, 0x1008), 1);
        }
        assert_eq!(
            call(&mut kernel, &mut process, nr::CLOCK_GETRES, [0, 0, 0, 0, 0, 0]),
            0
        );
        assert_eq!(
            call(&mut kernel, &mut process, nr::CLOCK_GETRES, [99, 0x1000, 0, 0, 0, 0]),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::CLOCK_GETRES,
                [0, 0xDEAD_0000, 0, 0, 0, 0]
            ),
            -(errno::EFAULT) as i64
        );
    }

    fn movz(reg: u32, imm: u16) -> u32 {
        0xD280_0000 | ((imm as u32) << 5) | reg
    }

    const SVC: u32 = 0xD400_0001;

    fn run_raw(root: &TempDir, code: &[u32], data: &[u8]) -> (Process, Kernel<HeadlessHost>) {
        let mut memory = AddressSpace::new();
        memory
            .map(0x1000, PAGE_SIZE, Permissions::READ_WRITE_EXECUTE)
            .unwrap();
        memory.map(0x3000, PAGE_SIZE, Permissions::READ_WRITE).unwrap();
        for (index, &instruction) in code.iter().enumerate() {
            memory
                .write_u32(0x1000 + index as u64 * 4, instruction)
                .unwrap();
        }
        memory.write(0x3000, data).unwrap();
        let process = Process::new(1, memory, 0x1000, 0x8000);
        let root_path = root.path().join("root");
        std::fs::create_dir_all(&root_path).unwrap();
        let kernel = Kernel::new(Vfs::new(&root_path).unwrap(), HeadlessHost::new());
        (process, kernel)
    }

    #[test]
    fn run_slice_executes_uname_and_getcwd_after_chdir() {
        let temp = TempDir::new("system-runslice");
        std::fs::create_dir_all(temp.path().join("root/sub")).unwrap();

        // uname(0x3000); exit(0)
        let uname_code = [movz(0, 0x3000), movz(8, nr::UNAME as u16), SVC, movz(8, 93), SVC];
        let (mut process, mut kernel) = run_raw(&temp, &uname_code, &[]);
        assert_eq!(process.run_slice(20, &mut kernel), RunOutcome::Exited(0));
        let mut buffer = [0u8; UTSNAME_SIZE];
        process.memory.read(0x3000, &mut buffer).unwrap();
        assert_eq!(&uts_field(&buffer, 0)[..6], b"Linux\0");
        assert_eq!(&uts_field(&buffer, 4)[..8], b"aarch64\0");

        // chdir(0x3000); getcwd(0x3100, 64); exit(0)
        let cwd_code = [
            movz(0, 0x3000),
            movz(8, nr::CHDIR as u16),
            SVC,
            movz(0, 0x3100),
            movz(1, 64),
            movz(8, nr::GETCWD as u16),
            SVC,
            movz(0, 0),
            movz(8, 93),
            SVC,
        ];
        let (mut process, mut kernel) = run_raw(&temp, &cwd_code, b"/sub\0");
        assert_eq!(process.run_slice(30, &mut kernel), RunOutcome::Exited(0));
        let mut cwd = [0u8; 5];
        process.memory.read(0x3100, &mut cwd).unwrap();
        assert_eq!(&cwd, b"/sub\0");
        assert_eq!(process.cwd(), Path::new("/sub"));
    }

    #[test]
    fn pty_device_ioctls_and_master_slave_io() {
        let (_temp, mut kernel, mut process) = setup("system-pty");
        write_path(&mut process, 0x1000, "/dev/ptmx");
        let master = call(
            &mut kernel,
            &mut process,
            nr::OPENAT,
            [AT_FDCWD as i64 as u64, 0x1000, 2, 0, 0, 0],
        );
        assert!(master >= 3, "open /dev/ptmx: {master}");
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::IOCTL,
                [master as u64, TIOCGPTN, 0x1100, 0, 0, 0]
            ),
            0
        );
        let number = read_u32(&process, 0x1100);
        process.memory.write(0x1110, &0i32.to_le_bytes()).unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::IOCTL,
                [master as u64, TIOCSPTLCK, 0x1110, 0, 0, 0]
            ),
            0
        );
        write_path(&mut process, 0x1200, &format!("/dev/pts/{number}"));
        let slave = call(
            &mut kernel,
            &mut process,
            nr::OPENAT,
            [AT_FDCWD as i64 as u64, 0x1200, 2, 0, 0, 0],
        );
        assert!(slave >= 3, "open pty slave: {slave}");
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::IOCTL,
                [slave as u64, TCGETS, 0x1300, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::IOCTL,
                [master as u64, TIOCGWINSZ, 0x1380, 0, 0, 0]
            ),
            0
        );
        process.memory.write(0x1400, b"hi\n").unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::WRITE,
                [slave as u64, 0x1400, 3, 0, 0, 0]
            ),
            3
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::READ,
                [master as u64, 0x1500, 8, 0, 0, 0]
            ),
            3
        );
        let mut got = [0u8; 3];
        process.memory.read(0x1500, &mut got).unwrap();
        assert_eq!(&got, b"hi\n");
        // Empty pty reads report EAGAIN instead of blocking.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::READ,
                [master as u64, 0x1500, 8, 0, 0, 0]
            ),
            -(errno::EAGAIN) as i64
        );
    }

}
