//! File, descriptor, pipe, directory and entropy syscalls.
//!
//! Covered: `pipe2`, `dup`, `dup3`, the `fcntl` descriptor commands,
//! `getdents64`, `pread64`, `pwrite64`, `lseek`, `fsync`/`fdatasync`,
//! `faccessat`/`faccessat2` and `getrandom`.
//!
//! Pipes are in-memory buffers. Because the runtime never blocks a host
//! thread, `O_NONBLOCK` is accepted but unnecessary: an empty or full pipe
//! always reports `EAGAIN`, and poll first is the expected pattern.
//! `fsync`/`fdatasync` are documented no-ops: VFS writes already reach the
//! host file synchronously and there is no page cache to flush.

use std::io;

use crate::host::Host;
use crate::memory::Permissions;
use crate::pipe::{PipeEnd, PIPE_CAPACITY};
use crate::process::{FileDescriptor, Process, FD_CLOEXEC};
use crate::vfs::GuestMetadata;

use super::{
    base_for, errno, fd_metadata, io_errno, lock_file, read_path, Kernel, AT_EMPTY_PATH,
    AT_SYMLINK_NOFOLLOW, MAX_IO_LEN,
};

const O_NONBLOCK: i32 = 0o4000;
const O_CLOEXEC: i32 = 0o2_000_000;

const R_OK: i32 = 4;
const W_OK: i32 = 2;
const X_OK: i32 = 1;

const AT_EACCESS: i32 = 0x200;

const GRND_NONBLOCK: i32 = 1;
const GRND_RANDOM: i32 = 2;
const GRND_INSECURE: i32 = 4;

impl<H: Host> Kernel<H> {
    /// `pipe2(fds, flags)`.
    ///
    /// `O_CLOEXEC` is stored on both descriptors; `O_NONBLOCK` is accepted
    /// because pipe operations never block anyway.
    pub(super) fn sys_pipe2(&mut self, process: &mut Process, fds: u64, flags: i32) -> i64 {
        if flags & !(O_CLOEXEC | O_NONBLOCK) != 0 {
            return -(errno::EINVAL) as i64;
        }
        if process
            .memory
            .check_access(fds, 8, Permissions::WRITE)
            .is_err()
        {
            return -(errno::EFAULT) as i64;
        }
        let (read, write) = PipeEnd::new(PIPE_CAPACITY);
        let read_fd = match process.fds.insert(FileDescriptor::PipeRead(read)) {
            Ok(fd) => fd,
            Err(err) => return -(err.errno()) as i64,
        };
        let write_fd = match process.fds.insert(FileDescriptor::PipeWrite(write)) {
            Ok(fd) => fd,
            Err(err) => {
                process.fds.close(read_fd);
                return -(err.errno()) as i64;
            }
        };
        if flags & O_CLOEXEC != 0 {
            let _ = process.fds.set_flags(read_fd, FD_CLOEXEC);
            let _ = process.fds.set_flags(write_fd, FD_CLOEXEC);
        }
        let mut bytes = [0u8; 8];
        bytes[0..4].copy_from_slice(&read_fd.to_le_bytes());
        bytes[4..8].copy_from_slice(&write_fd.to_le_bytes());
        if process.memory.write(fds, &bytes).is_err() {
            process.fds.close(read_fd);
            process.fds.close(write_fd);
            return -(errno::EFAULT) as i64;
        }
        0
    }

    /// `dup(fd)`.
    pub(super) fn sys_dup(&mut self, process: &mut Process, fd: i32) -> i64 {
        match process.fds.dup_to(fd, 0) {
            Ok(new) => new as i64,
            Err(err) => -(err.errno()) as i64,
        }
    }

    /// `dup3(oldfd, newfd, flags)`.
    pub(super) fn sys_dup3(
        &mut self,
        process: &mut Process,
        oldfd: i32,
        newfd: i32,
        flags: i32,
    ) -> i64 {
        if flags & !O_CLOEXEC != 0 {
            return -(errno::EINVAL) as i64;
        }
        if oldfd == newfd {
            return -(errno::EINVAL) as i64;
        }
        if let Err(err) = process.fds.dup3(oldfd, newfd) {
            return -(err.errno()) as i64;
        }
        if flags & O_CLOEXEC != 0 {
            let _ = process.fds.set_flags(newfd, FD_CLOEXEC);
        }
        newfd as i64
    }

    /// `getdents64(fd, dirp, count)`.
    pub(super) fn sys_getdents64(
        &mut self,
        process: &mut Process,
        fd: i32,
        dirp: u64,
        count: u64,
    ) -> i64 {
        if count == 0 || count > MAX_IO_LEN {
            return -(errno::EINVAL) as i64;
        }
        // Validate the output buffer before consuming the directory cursor.
        if process
            .memory
            .check_access(dirp, count, Permissions::WRITE)
            .is_err()
        {
            return -(errno::EFAULT) as i64;
        }
        let result = match process.fds.get_mut(fd) {
            Some(FileDescriptor::File(file)) => lock_file(file).read_directory(count as usize),
            Some(_) => return -(errno::ENOTDIR) as i64,
            None => return -(errno::EBADF) as i64,
        };
        match result {
            Ok(bytes) => {
                if process.memory.write(dirp, &bytes).is_err() {
                    return -(errno::EFAULT) as i64;
                }
                bytes.len() as i64
            }
            Err(err) => -(err.errno()) as i64,
        }
    }

    /// `pread64(fd, buf, count, offset)`.
    pub(super) fn sys_pread64(
        &mut self,
        process: &mut Process,
        fd: i32,
        buffer: u64,
        count: u64,
        offset: i64,
    ) -> i64 {
        if offset < 0 {
            return -(errno::EINVAL) as i64;
        }
        if count > MAX_IO_LEN {
            return -(errno::EINVAL) as i64;
        }
        let mut data = vec![0u8; count as usize];
        let result = match process.fds.get_mut(fd) {
            Some(FileDescriptor::File(file)) => lock_file(file).read_at(offset as u64, &mut data),
            _ => return -(errno::EBADF) as i64,
        };
        match result {
            Ok(read) => {
                if process.memory.write(buffer, &data[..read]).is_err() {
                    return -(errno::EFAULT) as i64;
                }
                read as i64
            }
            Err(err) => -(io_errno(&err)) as i64,
        }
    }

    /// `pwrite64(fd, buf, count, offset)`.
    pub(super) fn sys_pwrite64(
        &mut self,
        process: &mut Process,
        fd: i32,
        buffer: u64,
        count: u64,
        offset: i64,
    ) -> i64 {
        if offset < 0 {
            return -(errno::EINVAL) as i64;
        }
        if count > MAX_IO_LEN {
            return -(errno::EINVAL) as i64;
        }
        let mut data = vec![0u8; count as usize];
        if process.memory.read(buffer, &mut data).is_err() {
            return -(errno::EFAULT) as i64;
        }
        match process.fds.get_mut(fd) {
            Some(FileDescriptor::File(file)) => {
                match lock_file(file).write_at(offset as u64, &data) {
                    Ok(written) => written as i64,
                    Err(err) => -(io_errno(&err)) as i64,
                }
            }
            _ => -(errno::EBADF) as i64,
        }
    }

    /// `lseek(fd, offset, whence)`.
    pub(super) fn sys_lseek(
        &mut self,
        process: &mut Process,
        fd: i32,
        offset: i64,
        whence: i32,
    ) -> i64 {
        match process.fds.get_mut(fd) {
            Some(FileDescriptor::File(file)) => match lock_file(file).seek(offset, whence) {
                Ok(position) => position as i64,
                Err(err) => -(io_errno(&err)) as i64,
            },
            Some(_) => -(errno::ESPIPE) as i64,
            None => -(errno::EBADF) as i64,
        }
    }

    /// `ftruncate(fd, length)`.
    pub(super) fn sys_ftruncate(&mut self, process: &mut Process, fd: i32, length: i64) -> i64 {
        if length < 0 {
            return -(errno::EINVAL) as i64;
        }
        match process.fds.get(fd) {
            None => -(errno::EBADF) as i64,
            Some(FileDescriptor::File(file)) => {
                let mut guard = lock_file(file);
                if !guard.writable() {
                    return -(errno::EINVAL) as i64;
                }
                match guard.truncate(length as u64) {
                    Ok(()) => 0,
                    Err(err) => -(err.errno()) as i64,
                }
            }
            Some(_) => -(errno::EINVAL) as i64,
        }
    }

    /// `fsync(fd)` and `fdatasync(fd)`: documented no-ops for files.
    ///
    /// Returns 0 for a regular file, `EINVAL` for a pipe or socket (as Linux
    /// does) and `EBADF` for a closed descriptor.
    pub(super) fn sys_sync(&mut self, process: &mut Process, fd: i32) -> i64 {
        match process.fds.get(fd) {
            Some(FileDescriptor::File(_)) => 0,
            Some(_) => -(errno::EINVAL) as i64,
            None => -(errno::EBADF) as i64,
        }
    }

    /// `faccessat(dirfd, path, mode, flags)` and `faccessat2`.
    ///
    /// The guest runs as one identity, so `AT_EACCESS` changes nothing and is
    /// accepted and ignored like the other flags.
    pub(super) fn sys_faccessat(
        &mut self,
        process: &mut Process,
        dirfd: i32,
        path_addr: u64,
        mode: i32,
        flags: i32,
    ) -> i64 {
        if flags & !(AT_SYMLINK_NOFOLLOW | AT_EACCESS | AT_EMPTY_PATH) != 0 {
            return -(errno::EINVAL) as i64;
        }
        if mode & !(R_OK | W_OK | X_OK) != 0 {
            return -(errno::EINVAL) as i64;
        }
        let path = match read_path(process, path_addr) {
            Ok(path) => path,
            Err(errno) => return -(errno) as i64,
        };
        if path.as_os_str().is_empty() && flags & AT_EMPTY_PATH == 0 {
            return -(errno::ENOENT) as i64;
        }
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
            Ok(metadata) if may_access(&metadata, mode) => 0,
            Ok(_) => -(errno::EACCES) as i64,
            Err(errno) => -(errno) as i64,
        }
    }

    /// `getrandom(buf, buflen, flags)`.
    ///
    /// Fills from the host entropy source (`/dev/urandom`) and caps one call
    /// at [`MAX_IO_LEN`] bytes, which is legal: the call may return fewer
    /// bytes than requested. `GRND_NONBLOCK`, `GRND_RANDOM` and
    /// `GRND_INSECURE` are accepted and ignored because the source never
    /// blocks.
    pub(super) fn sys_getrandom(
        &mut self,
        process: &mut Process,
        buffer: u64,
        len: u64,
        flags: i32,
    ) -> i64 {
        if flags & !(GRND_NONBLOCK | GRND_RANDOM | GRND_INSECURE) != 0 {
            return -(errno::EINVAL) as i64;
        }
        let len = len.min(MAX_IO_LEN);
        if len == 0 {
            return 0;
        }
        let mut data = vec![0u8; len as usize];
        if let Err(err) = fill_entropy(&mut data) {
            return -(io_errno(&err)) as i64;
        }
        if process.memory.write(buffer, &data).is_err() {
            return -(errno::EFAULT) as i64;
        }
        len as i64
    }
}

/// Checks `access` mode bits against the guest's metadata.
///
/// `GuestMetadata` reports the single guest identity as the owner, so the
/// owner bits are the ones that apply; root-style overrides do not exist.
fn may_access(metadata: &GuestMetadata, mode: i32) -> bool {
    if mode & R_OK != 0 && metadata.mode & 0o400 == 0 {
        return false;
    }
    if mode & W_OK != 0 && metadata.mode & 0o200 == 0 {
        return false;
    }
    if mode & X_OK != 0 && metadata.mode & 0o100 == 0 {
        return false;
    }
    true
}

fn fill_entropy(buf: &mut [u8]) -> io::Result<()> {
    use std::io::Read;
    // /dev/urandom exists on Linux, macOS and iOS.
    std::fs::File::open("/dev/urandom")?.read_exact(buf)
}

#[cfg(test)]
mod tests {
    use super::super::nr;
    use super::super::test_support::{call, setup, write_path};
    use super::*;
    use crate::syscall::AT_FDCWD;

    const O_RDONLY: i32 = 0;
    const O_DIRECTORY: i32 = 0o200000;

    fn open(
        kernel: &mut Kernel<crate::host::HeadlessHost>,
        process: &mut Process,
        path: &str,
        flags: i32,
    ) -> i64 {
        write_path(process, 0x1000, path);
        call(
            kernel,
            process,
            nr::OPENAT,
            [AT_FDCWD as u64, 0x1000, flags as u64, 0o644, 0, 0],
        )
    }

    #[test]
    fn pipe_roundtrip_and_end_states() {
        let (_temp, mut kernel, mut process) = setup("pipe");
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

        process.memory.write(0x1200, b"ping").unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::WRITE,
                [write_fd as u64, 0x1200, 4, 0, 0, 0]
            ),
            4
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::READ,
                [read_fd as u64, 0x1300, 4, 0, 0, 0]
            ),
            4
        );
        let mut buf = [0u8; 4];
        process.memory.read(0x1300, &mut buf).unwrap();
        assert_eq!(&buf, b"ping");

        // An empty pipe would block, which the runtime cannot do: EAGAIN.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::READ,
                [read_fd as u64, 0x1300, 4, 0, 0, 0]
            ),
            -(errno::EAGAIN) as i64
        );

        // Closing the read end makes writes fail with EPIPE.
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
                nr::WRITE,
                [write_fd as u64, 0x1200, 4, 0, 0, 0]
            ),
            -(errno::EPIPE) as i64
        );
        // Closing every write end makes reads return EOF.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::CLOSE,
                [write_fd as u64, 0, 0, 0, 0, 0]
            ),
            0
        );
    }

    #[test]
    fn dup_shares_the_pipe_description() {
        let (_temp, mut kernel, mut process) = setup("pipe-dup");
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
        let duplicate = call(
            &mut kernel,
            &mut process,
            nr::DUP,
            [write_fd as u64, 0, 0, 0, 0, 0],
        );
        assert!(duplicate > write_fd as i64);
        // Closing the original write descriptor keeps the pipe writable.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::CLOSE,
                [write_fd as u64, 0, 0, 0, 0, 0]
            ),
            0
        );
        process.memory.write(0x1200, b"x").unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::WRITE,
                [duplicate as u64, 0x1200, 1, 0, 0, 0]
            ),
            1
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::READ,
                [read_fd as u64, 0x1300, 1, 0, 0, 0]
            ),
            1
        );
    }

    #[test]
    fn dup3_replaces_a_descriptor() {
        let (_temp, mut kernel, mut process) = setup("dup3");
        let target = call(&mut kernel, &mut process, nr::DUP, [1, 0, 0, 0, 0, 0]) as i32;
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::DUP3,
                [1, target as u64, 0, 0, 0, 0]
            ),
            target as i64
        );
        // Same descriptor is EINVAL, as are unknown flags.
        assert_eq!(
            call(&mut kernel, &mut process, nr::DUP3, [1, 1, 0, 0, 0, 0]),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::DUP3,
                [1, target as u64, 1, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::DUP3,
                [99, target as u64, 0, 0, 0, 0]
            ),
            -(errno::EBADF) as i64
        );
        // The descriptor table is bounded.
        let last = loop {
            let result = call(&mut kernel, &mut process, nr::DUP, [1, 0, 0, 0, 0, 0]);
            if result < 0 {
                break result;
            }
        };
        assert_eq!(last, -(errno::EMFILE) as i64);
    }

    #[test]
    fn fcntl_descriptor_commands() {
        let (_temp, mut kernel, mut process) = setup("fcntl-fd");
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FCNTL,
                [1, super::super::F_GETFD as u64, 0, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FCNTL,
                [1, super::super::F_SETFD as u64, FD_CLOEXEC as u64, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FCNTL,
                [1, super::super::F_GETFD as u64, 0, 0, 0, 0]
            ),
            FD_CLOEXEC as i64
        );
        let duplicate = call(
            &mut kernel,
            &mut process,
            nr::FCNTL,
            [1, super::super::F_DUPFD as u64, 10, 0, 0, 0],
        );
        assert_eq!(duplicate, 10);
        // Duplicates start with no close-on-exec flag.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FCNTL,
                [10, super::super::F_GETFD as u64, 0, 0, 0, 0]
            ),
            0
        );
        // Unsupported command.
        assert_eq!(
            call(&mut kernel, &mut process, nr::FCNTL, [1, 9, 0, 0, 0, 0]),
            -(errno::EINVAL) as i64
        );
    }

    #[test]
    fn getdents_lists_and_rewinds() {
        let (temp, mut kernel, mut process) = setup("getdents");
        let root = temp.path().join("root");
        std::fs::create_dir(root.join("dir")).unwrap();
        std::fs::write(root.join("alpha"), b"a").unwrap();
        std::fs::write(root.join("beta"), b"b").unwrap();

        let fd = open(&mut kernel, &mut process, "/", O_RDONLY | O_DIRECTORY);
        assert!(fd >= 3);
        let count = call(
            &mut kernel,
            &mut process,
            nr::GETDENTS64,
            [fd as u64, 0x1200, 4096, 0, 0, 0],
        );
        assert!(count > 0);
        let mut listing = vec![0u8; count as usize];
        process.memory.read(0x1200, &mut listing).unwrap();
        let names = dirent_names(&listing);
        assert!(names.contains(&b"alpha".to_vec()));
        assert!(names.contains(&b"beta".to_vec()));
        assert!(names.contains(&b"dir".to_vec()));

        // The cursor is at the end: the next read is EOF...
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::GETDENTS64,
                [fd as u64, 0x1200, 4096, 0, 0, 0]
            ),
            0
        );
        // ...until lseek rewinds it.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::LSEEK,
                [fd as u64, 0, 0, 0, 0, 0]
            ),
            0
        );
        assert!(
            call(
                &mut kernel,
                &mut process,
                nr::GETDENTS64,
                [fd as u64, 0x1200, 4096, 0, 0, 0]
            ) > 0
        );
        // A short buffer returns whole records only.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::LSEEK,
                [fd as u64, 0, 0, 0, 0, 0]
            ),
            0
        );
        let short = call(
            &mut kernel,
            &mut process,
            nr::GETDENTS64,
            [fd as u64, 0x1200, 20, 0, 0, 0],
        );
        assert!(short == 0 || short >= 24);
        // A non-directory is ENOTDIR.
        std::fs::write(root.join("file"), b"x").unwrap();
        let file_fd = open(&mut kernel, &mut process, "/file", O_RDONLY);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::GETDENTS64,
                [file_fd as u64, 0x1200, 4096, 0, 0, 0]
            ),
            -(errno::ENOTDIR) as i64
        );
        // Bad output pointer.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::GETDENTS64,
                [fd as u64, 0xDEAD_0000, 4096, 0, 0, 0]
            ),
            -(errno::EFAULT) as i64
        );
    }

    fn dirent_names(bytes: &[u8]) -> Vec<Vec<u8>> {
        let mut names = Vec::new();
        let mut offset = 0;
        while offset + 19 <= bytes.len() {
            let reclen = u16::from_le_bytes([bytes[offset + 16], bytes[offset + 17]]) as usize;
            if reclen == 0 {
                break;
            }
            let name = &bytes[offset + 19..offset + reclen];
            let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
            names.push(name[..end].to_vec());
            offset += reclen;
        }
        names
    }

    #[test]
    fn pread_and_pwrite_do_not_move_the_offset() {
        let (temp, mut kernel, mut process) = setup("pread");
        std::fs::write(temp.path().join("root").join("data"), b"0123456789").unwrap();
        let fd = open(&mut kernel, &mut process, "/data", O_RDONLY);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PREAD64,
                [fd as u64, 0x1200, 4, 4, 0, 0]
            ),
            4
        );
        let mut buf = [0u8; 4];
        process.memory.read(0x1200, &mut buf).unwrap();
        assert_eq!(&buf, b"4567");
        // The file offset is still zero.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::LSEEK,
                [fd as u64, 0, 1, 0, 0, 0]
            ),
            0
        );

        // pwrite through a read-only descriptor is refused by the host.
        assert!(
            call(
                &mut kernel,
                &mut process,
                nr::PWRITE64,
                [fd as u64, 0x1200, 1, 0, 0, 0]
            ) < 0
        );

        // A negative offset is EINVAL; a bad buffer is EFAULT.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PREAD64,
                [fd as u64, 0x1200, 4, (-1i64) as u64, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PREAD64,
                [fd as u64, 0xDEAD_0000, 4, 0, 0, 0]
            ),
            -(errno::EFAULT) as i64
        );
    }

    #[test]
    fn lseek_and_sync_are_typed_per_descriptor() {
        let (temp, mut kernel, mut process) = setup("lseek");
        std::fs::write(temp.path().join("root").join("data"), b"0123").unwrap();
        let fd = open(&mut kernel, &mut process, "/data", O_RDONLY);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::LSEEK,
                [fd as u64, 2, 0, 0, 0, 0]
            ),
            2
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::LSEEK,
                [fd as u64, 0, 1, 0, 0, 0]
            ),
            2
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::LSEEK,
                [fd as u64, 0, 2, 0, 0, 0]
            ),
            4
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::LSEEK,
                [fd as u64, 0, 9, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FSYNC,
                [fd as u64, 0, 0, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FDATASYNC,
                [fd as u64, 0, 0, 0, 0, 0]
            ),
            0
        );

        // Pipes are not seekable and cannot be synced.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PIPE2,
                [0x1100, 0, 0, 0, 0, 0]
            ),
            0
        );
        let pipe_fd = process.memory.read_u32(0x1100).unwrap() as i32;
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::LSEEK,
                [pipe_fd as u64, 0, 0, 0, 0, 0]
            ),
            -(errno::ESPIPE) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FSYNC,
                [pipe_fd as u64, 0, 0, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            call(&mut kernel, &mut process, nr::LSEEK, [99, 0, 0, 0, 0, 0]),
            -(errno::EBADF) as i64
        );
    }

    #[test]
    fn ftruncate_resizes_files_and_reports_typed_errors() {
        let (temp, mut kernel, mut process) = setup("ftruncate");
        let path = temp.path().join("root").join("db");
        std::fs::write(&path, b"0123456789").unwrap();
        let fd = open(&mut kernel, &mut process, "/db", 2);
        assert!(fd >= 3);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::LSEEK,
                [fd as u64, 4, 0, 0, 0, 0]
            ),
            4
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FTRUNCATE,
                [fd as u64, 6, 0, 0, 0, 0]
            ),
            0
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"012345");
        // ftruncate does not move the file offset.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::LSEEK,
                [fd as u64, 0, 1, 0, 0, 0]
            ),
            4
        );

        // Extending fills with zero bytes.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FTRUNCATE,
                [fd as u64, 8, 0, 0, 0, 0]
            ),
            0
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"012345\0\0");

        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FTRUNCATE,
                [fd as u64, (-1i64) as u64, 0, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );

        // A descriptor not open for writing, a pipe, and a closed fd.
        let ro = open(&mut kernel, &mut process, "/db", O_RDONLY);
        assert!(ro >= 3);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FTRUNCATE,
                [ro as u64, 1, 0, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PIPE2,
                [0x1200, 0, 0, 0, 0, 0]
            ),
            0
        );
        let pipe_fd = process.memory.read_u32(0x1200).unwrap() as i32;
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FTRUNCATE,
                [pipe_fd as u64, 1, 0, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FTRUNCATE,
                [999, 1, 0, 0, 0, 0]
            ),
            -(errno::EBADF) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::CLOSE,
                [fd as u64, 0, 0, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FTRUNCATE,
                [fd as u64, 1, 0, 0, 0, 0]
            ),
            -(errno::EBADF) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::CLOSE,
                [ro as u64, 0, 0, 0, 0, 0]
            ),
            0
        );
    }

    #[test]
    fn access_checks_modes() {
        let (temp, mut kernel, mut process) = setup("access");
        let path = temp.path().join("root").join("secret");
        std::fs::write(&path, b"x").unwrap();
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            perms.set_mode(0o400);
        }
        #[cfg(not(unix))]
        {
            perms.set_readonly(true);
        }
        std::fs::set_permissions(&path, perms).unwrap();

        write_path(&mut process, 0x1000, "/secret");
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FACESSAT,
                [AT_FDCWD as u64, 0x1000, 0, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FACESSAT,
                [AT_FDCWD as u64, 0x1000, 4, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FACESSAT,
                [AT_FDCWD as u64, 0x1000, 2, 0, 0, 0]
            ),
            -(errno::EACCES) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FACESSAT,
                [AT_FDCWD as u64, 0x1000, 1, 0, 0, 0]
            ),
            -(errno::EACCES) as i64
        );
        // Missing path and invalid mode.
        write_path(&mut process, 0x1000, "/missing");
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FACESSAT,
                [AT_FDCWD as u64, 0x1000, 0, 0, 0, 0]
            ),
            -(errno::ENOENT) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::FACESSAT,
                [AT_FDCWD as u64, 0x1000, 8, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
    }

    #[test]
    fn getrandom_fills_and_validates() {
        let (_temp, mut kernel, mut process) = setup("getrandom");
        let read = call(
            &mut kernel,
            &mut process,
            nr::GETRANDOM,
            [0x1200, 32, 0, 0, 0, 0],
        );
        assert_eq!(read, 32);
        let mut bytes = [0u8; 32];
        process.memory.read(0x1200, &mut bytes).unwrap();
        assert_ne!(bytes, [0u8; 32]);
        // Flags in the known set are accepted.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::GETRANDOM,
                [0x1200, 8, 1 | 2, 0, 0, 0]
            ),
            8
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::GETRANDOM,
                [0x1200, 0, 0, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::GETRANDOM,
                [0x1200, 8, 8, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::GETRANDOM,
                [0xDEAD_0000, 8, 0, 0, 0, 0]
            ),
            -(errno::EFAULT) as i64
        );
    }
}
