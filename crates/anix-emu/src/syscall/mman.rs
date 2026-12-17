//! Memory-mapping syscalls: `mmap`, `munmap`, `mprotect`, `msync`, `madvise`.
//!
//! Anonymous private mappings and read-only file-backed private mappings are
//! supported. `MAP_SHARED`, writable file mappings and `mremap` are not: the
//! VFS does not provide shared page cache semantics, so those requests fail
//! with a typed errno instead of pretending.
//!
//! Every mapping is page aligned, bounded by
//! [`crate::memory::MAX_MAPPED_PAGES`], and never writable and executable at
//! the same time: the runtime's W^X policy (see [`crate::jit`]) rejects
//! `PROT_WRITE | PROT_EXEC` for both `mmap` and `mprotect` with `EACCES`.
//!
//! `msync` is a documented no-op: guest writes already go straight to the
//! host file through the VFS, and there is no shared mapping to flush.
//! `madvise` supports the advisory hints as no-ops and `MADV_DONTNEED` by
//! discarding (zeroing) anonymous pages.

use crate::host::Host;
use crate::memory::{MemoryError, Permissions, MAX_MAPPED_PAGES, PAGE_SIZE};
use crate::process::{FileDescriptor, Process};

use super::{errno, io_errno, lock_file, Kernel};

/// `PROT_NONE`.
pub const PROT_NONE: i32 = 0;
/// `PROT_READ`.
pub const PROT_READ: i32 = 1;
/// `PROT_WRITE`.
pub const PROT_WRITE: i32 = 2;
/// `PROT_EXEC`.
pub const PROT_EXEC: i32 = 4;

/// `MAP_SHARED`.
pub const MAP_SHARED: i32 = 0x01;
/// `MAP_PRIVATE`.
pub const MAP_PRIVATE: i32 = 0x02;
/// `MAP_FIXED`.
pub const MAP_FIXED: i32 = 0x10;
/// `MAP_ANONYMOUS`.
pub const MAP_ANONYMOUS: i32 = 0x20;
/// `MAP_NORESERVE`.
pub const MAP_NORESERVE: i32 = 0x4000;
/// `MAP_POPULATE`.
pub const MAP_POPULATE: i32 = 0x8000;
/// `MAP_STACK`.
pub const MAP_STACK: i32 = 0x20000;
/// `MAP_FIXED_NOREPLACE`.
pub const MAP_FIXED_NOREPLACE: i32 = 0x100000;

/// `MADV_NORMAL`.
pub const MADV_NORMAL: i32 = 0;
/// `MADV_RANDOM`.
pub const MADV_RANDOM: i32 = 1;
/// `MADV_SEQUENTIAL`.
pub const MADV_SEQUENTIAL: i32 = 2;
/// `MADV_WILLNEED`.
pub const MADV_WILLNEED: i32 = 3;
/// `MADV_DONTNEED`.
pub const MADV_DONTNEED: i32 = 4;
/// `MADV_FREE`.
pub const MADV_FREE: i32 = 8;
/// `MADV_DONTFORK`.
pub const MADV_DONTFORK: i32 = 10;
/// `MADV_HUGEPAGE`.
pub const MADV_HUGEPAGE: i32 = 14;
/// `MADV_NOHUGEPAGE`.
pub const MADV_NOHUGEPAGE: i32 = 15;
/// `MADV_COLD`.
pub const MADV_COLD: i32 = 20;

/// `MS_ASYNC`.
pub const MS_ASYNC: i32 = 1;
/// `MS_INVALIDATE`.
pub const MS_INVALIDATE: i32 = 2;
/// `MS_SYNC`.
pub const MS_SYNC: i32 = 4;

impl<H: Host> Kernel<H> {
    /// `mmap(addr, len, prot, flags, fd, offset)`.
    pub(super) fn sys_mmap(
        &mut self,
        process: &mut Process,
        addr: u64,
        len: u64,
        prot: i32,
        flags: i32,
        fd: i32,
        offset: u64,
    ) -> i64 {
        match map_region(self, process, addr, len, prot, flags, fd, offset) {
            Ok(mapped) => mapped as i64,
            Err(errno) => -(errno) as i64,
        }
    }

    /// `munmap(addr, len)`: unmapping already-unmapped pages succeeds.
    pub(super) fn sys_munmap(&mut self, process: &mut Process, addr: u64, len: u64) -> i64 {
        if addr % PAGE_SIZE != 0 || len == 0 {
            return -(errno::EINVAL) as i64;
        }
        let Some(len) = round_up(len) else {
            return -(errno::EINVAL) as i64;
        };
        match process.memory.unmap_loose(addr, len) {
            Ok(()) => 0,
            Err(_) => -(errno::EINVAL) as i64,
        }
    }

    /// `mprotect(addr, len, prot)`.
    pub(super) fn sys_mprotect(
        &mut self,
        process: &mut Process,
        addr: u64,
        len: u64,
        prot: i32,
    ) -> i64 {
        if addr % PAGE_SIZE != 0 {
            return -(errno::EINVAL) as i64;
        }
        let permissions = match permissions(prot) {
            Ok(permissions) => permissions,
            Err(errno) => return -(errno) as i64,
        };
        if len == 0 {
            return 0;
        }
        let Some(len) = round_up(len) else {
            return -(errno::ENOMEM) as i64;
        };
        match process.memory.protect(addr, len, permissions) {
            Ok(()) => 0,
            Err(MemoryError::Unmapped { .. } | MemoryError::OutOfRange { .. }) => {
                -(errno::ENOMEM) as i64
            }
            Err(_) => -(errno::EINVAL) as i64,
        }
    }

    /// `msync(addr, len, flags)`: validates the range, then does nothing.
    ///
    /// The runtime has no shared file mappings and guest writes reach the host
    /// file synchronously through the VFS, so there is nothing to flush.
    pub(super) fn sys_msync(
        &mut self,
        process: &mut Process,
        addr: u64,
        len: u64,
        flags: i32,
    ) -> i64 {
        if addr % PAGE_SIZE != 0 {
            return -(errno::EINVAL) as i64;
        }
        let known = MS_ASYNC | MS_INVALIDATE | MS_SYNC;
        if flags & !known != 0 || flags & MS_ASYNC != 0 && flags & MS_SYNC != 0 {
            return -(errno::EINVAL) as i64;
        }
        if len == 0 {
            return 0;
        }
        let Some(len) = round_up(len) else {
            return -(errno::ENOMEM) as i64;
        };
        match process.memory.check_access(addr, len, Permissions::NONE) {
            Ok(()) => 0,
            Err(_) => -(errno::ENOMEM) as i64,
        }
    }

    /// `madvise(addr, len, advice)`.
    ///
    /// Advisory hints are accepted and ignored; `MADV_DONTNEED` drops the
    /// contents of mapped anonymous pages. Anything else is `EINVAL`.
    pub(super) fn sys_madvise(
        &mut self,
        process: &mut Process,
        addr: u64,
        len: u64,
        advice: i32,
    ) -> i64 {
        if addr % PAGE_SIZE != 0 || len == 0 {
            return -(errno::EINVAL) as i64;
        }
        let Some(len) = round_up(len) else {
            return -(errno::EINVAL) as i64;
        };
        match advice {
            MADV_DONTNEED => match process.memory.discard(addr, len) {
                Ok(()) => 0,
                Err(MemoryError::OutOfRange { .. }) => -(errno::ENOMEM) as i64,
                Err(_) => -(errno::ENOMEM) as i64,
            },
            MADV_NORMAL | MADV_RANDOM | MADV_SEQUENTIAL | MADV_WILLNEED | MADV_FREE
            | MADV_DONTFORK | MADV_HUGEPAGE | MADV_NOHUGEPAGE | MADV_COLD => {
                match process.memory.check_access(addr, len, Permissions::NONE) {
                    Ok(()) => 0,
                    Err(_) => -(errno::ENOMEM) as i64,
                }
            }
            _ => -(errno::EINVAL) as i64,
        }
    }
}

fn map_region<H: Host>(
    _kernel: &mut Kernel<H>,
    process: &mut Process,
    addr: u64,
    len: u64,
    prot: i32,
    flags: i32,
    fd: i32,
    offset: u64,
) -> Result<u64, i32> {
    let permissions = permissions(prot)?;
    if len == 0 {
        return Err(errno::EINVAL);
    }
    let len = round_up(len).ok_or(errno::EINVAL)?;

    let known = MAP_SHARED
        | MAP_PRIVATE
        | MAP_FIXED
        | MAP_ANONYMOUS
        | MAP_NORESERVE
        | MAP_POPULATE
        | MAP_STACK
        | MAP_FIXED_NOREPLACE;
    if flags & !known != 0 {
        return Err(errno::EINVAL);
    }
    if flags & MAP_SHARED != 0 {
        // Shared mappings need page-cache semantics the VFS does not have.
        return Err(errno::ENOTSUP);
    }
    let fixed = flags & MAP_FIXED != 0;
    let no_replace = flags & MAP_FIXED_NOREPLACE != 0;
    if fixed && no_replace {
        return Err(errno::EINVAL);
    }
    if (fixed || no_replace) && addr % PAGE_SIZE != 0 {
        return Err(errno::EINVAL);
    }
    // Never let a guest map the null page and turn a null-pointer bug into a
    // silent read.
    if (fixed || no_replace) && addr < PAGE_SIZE {
        return Err(errno::EPERM);
    }
    // Bound fixed ranges before constructing them, so a wrapping end is a
    // typed error instead of a panic.
    if (fixed || no_replace)
        && addr
            .checked_add(len)
            .is_none_or(|end| end > crate::memory::MAX_GUEST_ADDR)
    {
        return Err(errno::ENOMEM);
    }

    let file = if flags & MAP_ANONYMOUS != 0 {
        None
    } else {
        if offset % PAGE_SIZE != 0 {
            return Err(errno::EINVAL);
        }
        if permissions.write {
            // File-backed mappings are read-only in this runtime.
            return Err(errno::EACCES);
        }
        match process.fds.get(fd) {
            Some(FileDescriptor::File(file)) => Some(file.clone()),
            _ => return Err(errno::EBADF),
        }
    };

    // Check the page budget before choosing an address or allocating.
    let pages = len / PAGE_SIZE;
    let available = MAX_MAPPED_PAGES.saturating_sub(process.memory.mapped_pages()) as u64;
    if pages > available {
        return Err(errno::ENOMEM);
    }

    let target = if fixed || no_replace {
        if no_replace
            && (addr..addr + len)
                .step_by(PAGE_SIZE as usize)
                .any(|page| process.memory.is_mapped(page))
        {
            return Err(errno::EEXIST);
        }
        addr
    } else {
        process
            .memory
            .find_free_range(addr, len)
            .map_err(|err| memory_errno(&err))?
    };

    if fixed {
        process
            .memory
            .unmap_loose(target, len)
            .map_err(|err| memory_errno(&err))?;
    }

    match file {
        None => process
            .memory
            .map(target, len, permissions)
            .map_err(|err| memory_errno(&err))?,
        Some(file) => {
            let mut data = vec![0u8; len as usize];
            {
                let mut guard = lock_file(&file);
                if guard.is_directory().unwrap_or(false) {
                    return Err(errno::EISDIR);
                }
                if permissions.execute {
                    let mode = guard.metadata().map_err(|err| err.errno())?.mode;
                    if mode & 0o100 == 0 {
                        return Err(errno::EACCES);
                    }
                }
                let mut done = 0;
                while done < data.len() {
                    let Some(position) = offset.checked_add(done as u64) else {
                        return Err(errno::EINVAL);
                    };
                    match guard.read_at(position, &mut data[done..]) {
                        Ok(0) => break,
                        Ok(count) => done += count,
                        Err(err) => return Err(io_errno(&err)),
                    }
                }
            }
            // The copy needs write access even though the guest does not get
            // it; the final protect installs the requested permissions.
            let temporary = permissions.union(Permissions::WRITE);
            process
                .memory
                .map(target, len, temporary)
                .map_err(|err| memory_errno(&err))?;
            process
                .memory
                .write(target, &data)
                .map_err(|err| memory_errno(&err))?;
            process
                .memory
                .protect(target, len, permissions)
                .map_err(|err| memory_errno(&err))?;
        }
    }
    Ok(target)
}

fn permissions(prot: i32) -> Result<Permissions, i32> {
    if prot & !(PROT_READ | PROT_WRITE | PROT_EXEC) != 0 {
        return Err(errno::EINVAL);
    }
    if prot & PROT_WRITE != 0 && prot & PROT_EXEC != 0 {
        // W^X: the host bridge never permits writable executable memory.
        return Err(errno::EACCES);
    }
    Ok(Permissions {
        read: prot & PROT_READ != 0,
        write: prot & PROT_WRITE != 0,
        execute: prot & PROT_EXEC != 0,
    })
}

fn round_up(len: u64) -> Option<u64> {
    len.checked_add(PAGE_SIZE - 1)
        .map(|value| value & !(PAGE_SIZE - 1))
}

fn memory_errno(err: &MemoryError) -> i32 {
    match err {
        MemoryError::AlreadyMapped { .. } => errno::EEXIST,
        MemoryError::PermissionDenied { .. } => errno::EACCES,
        MemoryError::Misaligned { .. } | MemoryError::InvalidRange { .. } => errno::EINVAL,
        MemoryError::OutOfRange { .. }
        | MemoryError::Unmapped { .. }
        | MemoryError::AddressSpaceFull { .. } => errno::ENOMEM,
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{call, setup, write_path};
    use super::*;
    use crate::memory::MAX_GUEST_ADDR;

    const O_RDONLY: i32 = 0;
    const AT_FDCWD: i32 = -100;

    fn mmap(
        kernel: &mut Kernel<crate::host::HeadlessHost>,
        process: &mut Process,
        addr: u64,
        len: u64,
        prot: i32,
        flags: i32,
        fd: i32,
        offset: u64,
    ) -> i64 {
        call(
            kernel,
            process,
            super::super::nr::MMAP,
            [addr, len, prot as u64, flags as u64, fd as u64, offset],
        )
    }

    #[test]
    fn anonymous_mapping_roundtrips() {
        let (_temp, mut kernel, mut process) = setup("mmap");
        assert_eq!(permissions(PROT_NONE), Ok(Permissions::NONE));
        let anonymous = MAP_PRIVATE | MAP_ANONYMOUS;
        let addr = mmap(
            &mut kernel,
            &mut process,
            0,
            PAGE_SIZE,
            PROT_READ | PROT_WRITE,
            anonymous,
            -1,
            0,
        );
        assert!(addr > 0, "mmap failed: {addr}");
        let addr = addr as u64;
        assert_eq!(addr % PAGE_SIZE, 0);
        process.memory.write(addr, b"hello").unwrap();
        let mut buf = [0u8; 5];
        process.memory.read(addr, &mut buf).unwrap();
        assert_eq!(&buf, b"hello");

        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                super::super::nr::MUNMAP,
                [addr, PAGE_SIZE, 0, 0, 0, 0]
            ),
            0
        );
        assert!(!process.memory.is_mapped(addr));
        // Unmapping the same range again succeeds, like Linux.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                super::super::nr::MUNMAP,
                [addr, PAGE_SIZE, 0, 0, 0, 0]
            ),
            0
        );
    }

    #[test]
    fn invalid_mapping_arguments_are_typed() {
        let (_temp, mut kernel, mut process) = setup("mmap-invalid");
        let anonymous = MAP_PRIVATE | MAP_ANONYMOUS;
        // Zero length.
        assert_eq!(
            mmap(&mut kernel, &mut process, 0, 0, PROT_READ, anonymous, -1, 0),
            -(errno::EINVAL) as i64
        );
        // W+X is denied by the host bridge policy.
        assert_eq!(
            mmap(
                &mut kernel,
                &mut process,
                0,
                PAGE_SIZE,
                PROT_READ | PROT_WRITE | PROT_EXEC,
                anonymous,
                -1,
                0
            ),
            -(errno::EACCES) as i64
        );
        // Unknown protection and flag bits.
        assert_eq!(
            mmap(
                &mut kernel,
                &mut process,
                0,
                PAGE_SIZE,
                0x8,
                anonymous,
                -1,
                0
            ),
            -(errno::EINVAL) as i64
        );
        assert_eq!(
            mmap(
                &mut kernel,
                &mut process,
                0,
                PAGE_SIZE,
                PROT_READ,
                MAP_PRIVATE | MAP_ANONYMOUS | 0x4000_0000,
                -1,
                0
            ),
            -(errno::EINVAL) as i64
        );
        // Shared mappings are unsupported.
        assert_eq!(
            mmap(
                &mut kernel,
                &mut process,
                0,
                PAGE_SIZE,
                PROT_READ,
                MAP_SHARED | MAP_ANONYMOUS,
                -1,
                0
            ),
            -(errno::ENOTSUP) as i64
        );
        // The null page cannot be mapped.
        assert_eq!(
            mmap(
                &mut kernel,
                &mut process,
                0,
                PAGE_SIZE,
                PROT_READ,
                MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED,
                -1,
                0
            ),
            -(errno::EPERM) as i64
        );
        // The address-space limit rejects oversized requests.
        assert_eq!(
            mmap(
                &mut kernel,
                &mut process,
                0,
                MAX_GUEST_ADDR,
                PROT_READ,
                anonymous,
                -1,
                0
            ),
            -(errno::ENOMEM) as i64
        );
    }

    #[test]
    fn fixed_mapping_replaces_the_range() {
        let (_temp, mut kernel, mut process) = setup("mmap-fixed");
        let at = 0x1000_0000u64;
        let flags = MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED;
        assert_eq!(
            mmap(
                &mut kernel,
                &mut process,
                at,
                PAGE_SIZE,
                PROT_READ,
                flags,
                -1,
                0
            ),
            at as i64
        );
        assert!(process.memory.is_mapped(at));
        // A second fixed mapping over the same page succeeds by replacing it.
        assert_eq!(
            mmap(
                &mut kernel,
                &mut process,
                at,
                PAGE_SIZE * 2,
                PROT_READ | PROT_WRITE,
                flags,
                -1,
                0
            ),
            at as i64
        );
        // MAP_FIXED_NOREPLACE refuses an occupied range.
        assert_eq!(
            mmap(
                &mut kernel,
                &mut process,
                at,
                PAGE_SIZE,
                PROT_READ,
                MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED_NOREPLACE,
                -1,
                0
            ),
            -(errno::EEXIST) as i64
        );
    }

    #[test]
    fn file_backed_mapping_is_read_only() {
        let (temp, mut kernel, mut process) = setup("mmap-file");
        std::fs::write(temp.path().join("root").join("data"), b"file contents").unwrap();
        write_path(&mut process, 0x1000, "/data");
        let fd = call(
            &mut kernel,
            &mut process,
            super::super::nr::OPENAT,
            [AT_FDCWD as u64, 0x1000, O_RDONLY as u64, 0, 0, 0],
        );
        assert!(fd >= 3);

        let addr = mmap(
            &mut kernel,
            &mut process,
            0,
            PAGE_SIZE,
            PROT_READ,
            MAP_PRIVATE,
            fd as i32,
            0,
        );
        assert!(addr > 0, "mmap failed: {addr}");
        let addr = addr as u64;
        let mut buf = [0u8; 13];
        process.memory.read(addr, &mut buf).unwrap();
        assert_eq!(&buf, b"file contents");
        // The guest cannot write through a read-only mapping.
        assert!(process.memory.write(addr, b"x").is_err());

        // Writable file mappings are refused.
        assert_eq!(
            mmap(
                &mut kernel,
                &mut process,
                0,
                PAGE_SIZE,
                PROT_READ | PROT_WRITE,
                MAP_PRIVATE,
                fd as i32,
                0
            ),
            -(errno::EACCES) as i64
        );
        // A misaligned file offset is invalid.
        assert_eq!(
            mmap(
                &mut kernel,
                &mut process,
                0,
                PAGE_SIZE,
                PROT_READ,
                MAP_PRIVATE,
                fd as i32,
                1
            ),
            -(errno::EINVAL) as i64
        );
        // A non-file descriptor is refused.
        assert_eq!(
            mmap(
                &mut kernel,
                &mut process,
                0,
                PAGE_SIZE,
                PROT_READ,
                MAP_PRIVATE,
                0,
                0
            ),
            -(errno::EBADF) as i64
        );
    }

    #[test]
    fn mprotect_and_msync_validate_ranges() {
        let (_temp, mut kernel, mut process) = setup("mprotect");
        let addr = mmap(
            &mut kernel,
            &mut process,
            0,
            PAGE_SIZE,
            PROT_READ | PROT_WRITE,
            MAP_PRIVATE | MAP_ANONYMOUS,
            -1,
            0,
        ) as u64;
        assert!(addr > 0);

        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                super::super::nr::MPROTECT,
                [addr, PAGE_SIZE, PROT_READ as u64, 0, 0, 0]
            ),
            0
        );
        assert!(process.memory.write(addr, b"x").is_err());
        // W+X is rejected.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                super::super::nr::MPROTECT,
                [addr, PAGE_SIZE, (PROT_WRITE | PROT_EXEC) as u64, 0, 0, 0]
            ),
            -(errno::EACCES) as i64
        );
        // Protecting an unmapped range is ENOMEM.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                super::super::nr::MPROTECT,
                [0x3000_0000, PAGE_SIZE, PROT_READ as u64, 0, 0, 0]
            ),
            -(errno::ENOMEM) as i64
        );
        // msync on a mapped range is a successful no-op.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                super::super::nr::MSYNC,
                [addr, PAGE_SIZE, MS_SYNC as u64, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                super::super::nr::MSYNC,
                [0x3000_0000, PAGE_SIZE, MS_SYNC as u64, 0, 0, 0]
            ),
            -(errno::ENOMEM) as i64
        );
        // Undefined flag combinations are invalid.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                super::super::nr::MSYNC,
                [addr, PAGE_SIZE, (MS_SYNC | MS_ASYNC) as u64, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
    }

    #[test]
    fn madvise_dontneed_discards_and_hints_are_noops() {
        let (_temp, mut kernel, mut process) = setup("madvise");
        let addr = mmap(
            &mut kernel,
            &mut process,
            0,
            PAGE_SIZE,
            PROT_READ | PROT_WRITE,
            MAP_PRIVATE | MAP_ANONYMOUS,
            -1,
            0,
        ) as u64;
        process.memory.write(addr, b"data").unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                super::super::nr::MADVISE,
                [addr, PAGE_SIZE, MADV_DONTNEED as u64, 0, 0, 0]
            ),
            0
        );
        let mut buf = [1u8; 4];
        process.memory.read(addr, &mut buf).unwrap();
        assert_eq!(buf, [0; 4]);
        // Permissions survive DONTNEED.
        process.memory.write(addr, b"x").unwrap();

        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                super::super::nr::MADVISE,
                [addr, PAGE_SIZE, MADV_WILLNEED as u64, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                super::super::nr::MADVISE,
                [addr, PAGE_SIZE, 99, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
        // Zero length is invalid.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                super::super::nr::MADVISE,
                [addr, 0, MADV_NORMAL as u64, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
    }
}
