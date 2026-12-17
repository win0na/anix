//! Linux system call translation.
//!
//! [`Kernel`] dispatches on the guest's `x8` with arguments in `x0` through
//! `x5` and writes the result back to `x0` (a negative errno on failure). The
//! implemented subset is the vertical slice: `write`, `read`, `exit`,
//! `exit_group`, `getpid`, `brk`, `clock_gettime`, `close` and `openat`.
//! Unknown numbers return `ENOSYS`; nothing here panics on guest input.

use std::io;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::host::Host;
use crate::process::{FileDescriptor, Process};
use crate::vfs::Vfs;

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
    /// I/O error.
    pub const EIO: i32 = 5;
    /// Bad file descriptor.
    pub const EBADF: i32 = 9;
    /// Permission denied.
    pub const EACCES: i32 = 13;
    /// Bad address.
    pub const EFAULT: i32 = 14;
    /// File exists.
    pub const EEXIST: i32 = 17;
    /// Not a directory.
    pub const ENOTDIR: i32 = 20;
    /// Is a directory.
    pub const EISDIR: i32 = 21;
    /// Invalid argument.
    pub const EINVAL: i32 = 22;
    /// Read-only filesystem.
    pub const EROFS: i32 = 30;
    /// Function not implemented.
    pub const ENOSYS: i32 = 38;
    /// Too many levels of symbolic links.
    pub const ELOOP: i32 = 40;
}

/// aarch64 Linux system call numbers implemented by the runtime.
pub mod nr {
    /// `openat`.
    pub const OPENAT: u64 = 56;
    /// `close`.
    pub const CLOSE: u64 = 57;
    /// `read`.
    pub const READ: u64 = 63;
    /// `write`.
    pub const WRITE: u64 = 64;
    /// `exit`.
    pub const EXIT: u64 = 93;
    /// `exit_group`.
    pub const EXIT_GROUP: u64 = 94;
    /// `clock_gettime`.
    pub const CLOCK_GETTIME: u64 = 113;
    /// `getpid`.
    pub const GETPID: u64 = 172;
    /// `brk`.
    pub const BRK: u64 = 214;
}

/// `AT_FDCWD`, the `openat` dirfd meaning the current directory.
pub const AT_FDCWD: i32 = -100;

/// Largest single guest I/O transfer.
pub const MAX_IO_LEN: u64 = 1 << 20;

/// Longest guest path accepted.
pub const MAX_PATH_LEN: usize = 4096;

/// `CLOCK_REALTIME`.
pub const CLOCK_REALTIME: i32 = 0;
/// `CLOCK_MONOTONIC`.
pub const CLOCK_MONOTONIC: i32 = 1;

/// The per-guest kernel services behind the syscall layer.
pub struct Kernel<H: Host> {
    /// Guest-rooted filesystem.
    pub vfs: Vfs,
    /// Host bridges.
    pub host: H,
    boot: Instant,
}

impl<H: Host> Kernel<H> {
    /// Creates a kernel over `vfs` and `host`.
    pub fn new(vfs: Vfs, host: H) -> Self {
        Self {
            vfs,
            host,
            boot: Instant::now(),
        }
    }

    /// Executes the syscall described by the current thread's registers.
    pub fn dispatch(&mut self, process: &mut Process) -> DispatchOutcome {
        let (number, args) = {
            let cpu = &process.current_thread().cpu;
            (
                cpu.x[8],
                [cpu.x[0], cpu.x[1], cpu.x[2], cpu.x[3], cpu.x[4], cpu.x[5]],
            )
        };

        if number == nr::EXIT || number == nr::EXIT_GROUP {
            process.request_exit(args[0] as i32);
            return DispatchOutcome::Exit(process.exit_status().unwrap_or(0));
        }

        let result = match number {
            nr::WRITE => self.sys_write(process, args[0] as i32, args[1], args[2]),
            nr::READ => self.sys_read(process, args[0] as i32, args[1], args[2]),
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
            _ => -(errno::ENOSYS) as i64,
        };

        process.current_thread_mut().cpu.x[0] = result as u64;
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
        let result = match process.fds.get_mut(fd) {
            Some(FileDescriptor::Stdout) => self.host.write_stdout(&data).map(|()| count as i64),
            Some(FileDescriptor::Stderr) => self.host.write_stderr(&data).map(|()| count as i64),
            Some(FileDescriptor::File(file)) => file.write_bytes(&data).map(|n| n as i64),
            Some(FileDescriptor::Stdin) | None => {
                Err(io::Error::from_raw_os_error(errno::EBADF))
            }
        };
        match result {
            Ok(written) => written,
            Err(err) => -(io_errno(&err)) as i64,
        }
    }

    fn sys_read(&mut self, process: &mut Process, fd: i32, buffer: u64, count: u64) -> i64 {
        if count > MAX_IO_LEN {
            return -(errno::EINVAL) as i64;
        }
        let mut data = vec![0u8; count as usize];
        let result = match process.fds.get_mut(fd) {
            Some(FileDescriptor::Stdin) => self.host.read_input(&mut data),
            Some(FileDescriptor::File(file)) => file.read_bytes(&mut data),
            Some(FileDescriptor::Stdout) | Some(FileDescriptor::Stderr) | None => {
                Err(io::Error::from_raw_os_error(errno::EBADF))
            }
        };
        let read = match result {
            Ok(read) => read,
            Err(err) => return -(io_errno(&err)) as i64,
        };
        if process.memory.write(buffer, &data[..read]).is_err() {
            return -(errno::EFAULT) as i64;
        }
        read as i64
    }

    fn sys_openat(
        &mut self,
        process: &mut Process,
        dirfd: i32,
        path_addr: u64,
        flags: i32,
        _mode: u32,
    ) -> i64 {
        let path_bytes = match process.memory.read_c_string(path_addr, MAX_PATH_LEN) {
            Ok(bytes) => bytes,
            Err(_) => return -(errno::EFAULT) as i64,
        };
        let path = bytes_to_path(&path_bytes);
        let base = if path.is_absolute() || dirfd == AT_FDCWD {
            PathBuf::from("/")
        } else {
            match process.fds.get(dirfd) {
                Some(FileDescriptor::File(file)) => file
                    .guest_path()
                    .parent()
                    .unwrap_or(Path::new("/"))
                    .to_path_buf(),
                _ => return -(errno::EBADF) as i64,
            }
        };
        match self.vfs.open(&base, &path, flags) {
            Ok(file) => process.fds.insert(FileDescriptor::File(file)) as i64,
            Err(err) => -(err.errno()) as i64,
        }
    }

    fn sys_clock_gettime(&self, process: &mut Process, clock: i32, timespec: u64) -> i64 {
        let (seconds, nanos) = match clock {
            CLOCK_REALTIME => match SystemTime::now().duration_since(UNIX_EPOCH) {
                Ok(duration) => (duration.as_secs() as i64, duration.subsec_nanos() as i64),
                Err(_) => return -(errno::EINVAL) as i64,
            },
            CLOCK_MONOTONIC => {
                let duration = self.boot.elapsed();
                (duration.as_secs() as i64, duration.subsec_nanos() as i64)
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
}

fn sys_close(process: &mut Process, fd: i32) -> i64 {
    if process.fds.close(fd) {
        0
    } else {
        -(errno::EBADF) as i64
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

fn io_errno(err: &io::Error) -> i32 {
    err.raw_os_error().unwrap_or(errno::EIO)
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
}
